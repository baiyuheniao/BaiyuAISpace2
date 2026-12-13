// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

pub(crate) const USER_INTERACTION_TIMEOUT: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
pub struct PendingChatQuestions(pub std::sync::Arc<Mutex<HashMap<String, oneshot::Sender<String>>>>);

#[derive(Default)]
pub struct PendingChatToolApprovals(pub std::sync::Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>);

#[tauri::command]
pub async fn resolve_chat_question(question_id: String, answer: String, pending: State<'_, PendingChatQuestions>) -> Result<(), String> {
    let Some(sender) = pending.0.lock().await.remove(&question_id) else { return Err("该问题已过期或已被处理".to_string()); };
    sender.send(answer.trim().chars().take(4_000).collect()).map_err(|_| "问题已取消".to_string())
}

#[tauri::command]
pub async fn resolve_chat_tool_approval(approval_id: String, approved: bool, pending: State<'_, PendingChatToolApprovals>) -> Result<(), String> {
    let Some(sender) = pending.0.lock().await.remove(&approval_id) else { return Err("该终端确认已过期或已被处理".to_string()); };
    sender.send(approved).map_err(|_| "终端调用已取消".to_string())
}
