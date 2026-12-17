// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 停用冷却结束后的自动恢复

use super::*;

/// 唤醒频率护栏自动暂停后，冷却计时器到点时调用：确认这次暂停仍是"最新"
/// 的（`token` 没被更新的自动暂停或用户手动操作超越），且状态仍是 Paused，
/// 才把它恢复成 Idle 并重新唤醒一次（冷却期间积压的消息此时才会被处理）。
pub(crate) async fn auto_resume_after_cooldown(app_handle: &AppHandle, workspace_id: &str, agent_id: &str, token: u64) {
    let still_current = {
        let pause_state = app_handle.state::<AutoPauseState>();
        let map = pause_state.0.lock().unwrap();
        map.get(agent_id).map(|e| e.token) == Some(token)
    };
    if !still_current {
        return;
    }
    let Ok(Some(agent)) = load_agent(app_handle, agent_id).await else {
        return;
    };
    if agent.status != AgentStatus::Paused {
        // 用户已经手动恢复/重新暂停过，不要用这个过时的定时器覆盖当前状态。
        return;
    }
    set_agent_status(app_handle, agent_id, AgentStatus::Idle).await;
    insert_workspace_log(
        app_handle,
        workspace_id,
        Some(agent_id.to_string()),
        "auto_resumed",
        format!("「{}」冷却结束，已自动恢复运行", agent.name),
    )
    .await;
    // 暂停期间到达的消息，其唤醒已经消耗掉了 `Notify` 的 permit（然后在暂停
    // 检查那里被空操作跳过了）——不显式再 notify 一次，积压的消息就会一直
    // 没人回应，直到某条不相关的未来消息碰巧再把循环唤醒。
    let workspace_state = app_handle.state::<WorkspaceState>();
    if let Some(handle) = workspace_state.0.lock().unwrap().get(agent_id) {
        handle.notify.notify_one();
    };
}
