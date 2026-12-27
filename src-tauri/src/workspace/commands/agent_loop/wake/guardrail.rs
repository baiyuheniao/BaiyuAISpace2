// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 唤醒频率护栏：滑动窗口内唤醒次数超阈值就自动暂停

use super::*;

/// 唤醒频率护栏：滑动窗口内唤醒次数超阈值就自动暂停，防止 Agent 间来回
/// 搭话失控、无节制消耗 API 调用。这一次触发阈值的唤醒本身也不处理。
///
/// 返回 true 表示本次唤醒已被拦下（已暂停并安排了冷却后的自动恢复），
/// 调用方直接结束即可。
pub(super) async fn enforce_wake_rate_guardrail(
    app_handle: &AppHandle,
    workspace_id: &str,
    agent: &WorkspaceAgent,
    agent_id: &str,
) -> bool {
    let rate_state = app_handle.state::<WakeRateState>();
    let now = Utc::now().timestamp_millis();
    let window_start = now - WAKE_RATE_WINDOW_SECS * 1000;
    let exceeded = {
        let mut map = rate_state.0.lock().unwrap();
        let entry = map.entry(agent_id.to_string()).or_default();
        entry.retain(|&t| t >= window_start);
        entry.push_back(now);
        entry.len() > MAX_WAKES_PER_WINDOW
    };
    if exceeded {
        // 连续触发计数：中间只要有一次唤醒没撞阈值（见下方 else 分支），
        // 这个计数就会被清零——"连续"指的是一次冷却恢复后立刻又撞线，
        // 而不是历史上累计撞过几次。
        let (consecutive_trips, token) = {
            let pause_state = app_handle.state::<AutoPauseState>();
            let mut map = pause_state.0.lock().unwrap();
            let entry = map.entry(agent_id.to_string()).or_default();
            entry.consecutive_trips += 1;
            entry.token += 1;
            (entry.consecutive_trips, entry.token)
        };
        let escalated = consecutive_trips >= WAKE_RATE_ESCALATION_THRESHOLD;
        let cooldown_secs = if escalated { WAKE_RATE_ESCALATED_COOLDOWN_SECS } else { WAKE_RATE_COOLDOWN_SECS };

        log::warn!(
            "[workspace] Agent「{}」{} 秒内被唤醒超过 {} 次，自动暂停以防失控（连续第 {} 次触发，冷却 {} 秒{}）",
            agent.name, WAKE_RATE_WINDOW_SECS, MAX_WAKES_PER_WINDOW, consecutive_trips, cooldown_secs,
            if escalated { "，已升级" } else { "" }
        );
        set_agent_status(app_handle, agent_id, AgentStatus::Paused).await;
        insert_workspace_log(
            app_handle,
            workspace_id,
            Some(agent_id.to_string()),
            "auto_paused",
            format!(
                "「{}」{} 秒内被唤醒超过 {} 次，已自动暂停（防止无节制消耗 API 调用），{} 分钟后自动恢复{}",
                agent.name, WAKE_RATE_WINDOW_SECS, MAX_WAKES_PER_WINDOW, cooldown_secs / 60,
                if escalated { "（连续多次触发，已升级为长冷却，已通知主 Agent）" } else { "" }
            ),
        )
        .await;
        if escalated {
            notify_main_agent_of_guardrail_escalation(app_handle, workspace_id, agent_id, consecutive_trips).await;
        }

        let app_handle = app_handle.clone();
        let workspace_id = workspace_id.to_string();
        let agent_id = agent_id.to_string();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(cooldown_secs as u64)).await;
            auto_resume_after_cooldown(&app_handle, &workspace_id, &agent_id, token).await;
        });
        return true;
    } else {
        // 正常唤醒（没撞阈值）：连续触发的记录清零，下次再撞线重新从 1 计起。
        let pause_state = app_handle.state::<AutoPauseState>();
        if let Some(entry) = pause_state.0.lock().unwrap().get_mut(agent_id) {
            entry.consecutive_trips = 0;
        };
    }
    false
}
