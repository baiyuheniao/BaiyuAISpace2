// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 一次唤醒结束后的善后：工具摘要落 scratchpad、状态复位

use super::*;

/// 跨唤醒工作记忆：把本次唤醒的工具调用摘要自动落入 scratchpad——不再指望
/// 模型自觉调用 workspace_scratchpad 记备忘。追加块限 1500 字符，scratchpad
/// 总量超 6000 字符时从最旧的开头裁剪，防止无限膨胀。
pub(super) async fn flush_tool_notes_to_scratchpad(
    app_handle: &AppHandle,
    agent: &WorkspaceAgent,
    agent_id: &str,
    wake_tool_notes: &[String],
) {
let mut block = format!(
    "\n【{} 唤醒的工具调用记录（系统自动记录）】\n{}",
    chrono::Local::now().format("%m-%d %H:%M"),
    wake_tool_notes.join("\n")
);
if block.chars().count() > 1500 {
    block = block.chars().take(1500).collect();
}
let db_state = app_handle.state::<DbState>();
let db = db_state.0.lock().await;
if let Ok(conn) = db::open_conn(&db.path) {
    let current = db::get_scratchpad(&conn, agent_id).unwrap_or_default();
    let mut merged = format!("{}{}", current, block);
    let total = merged.chars().count();
    if total > 6000 {
        merged = merged.chars().skip(total - 6000).collect();
    }
    if let Err(e) = db::set_scratchpad(&conn, agent_id, &merged) {
        log::warn!("[workspace] Agent「{}」自动写入 scratchpad 失败: {}", agent.name, e);
    } else {
        log::debug!(
            "[workspace] Agent「{}」本次唤醒的 {} 条工具记录已自动写入 scratchpad",
            agent.name,
            wake_tool_notes.len()
        );
    }
}
}

/// 唤醒收尾的状态复位：Sleeping / Meeting / Paused 这三种状态是别人（用户或
/// 会议协调器）设的，不能被这次唤醒的收尾覆盖成 Idle。
pub(super) async fn restore_idle_status_unless_blocked(app_handle: &AppHandle, agent_id: &str) {
let blocking = matches!(
    load_agent(app_handle, agent_id).await,
    Ok(Some(WorkspaceAgent {
        status: AgentStatus::Sleeping | AgentStatus::Meeting | AgentStatus::Paused,
        ..
    }))
);
if !blocking {
    set_agent_status(app_handle, agent_id, AgentStatus::Idle).await;
}
}
