// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

/// 前端响应 `workspace://agent-proposal` 事件调用此命令：用户查看/编辑完
/// 主 Agent 提议的子 Agent 配置后，点了批准或拒绝。`approved` 为 true 时，
/// `request` 必须是完整的、经用户确认的 `CreateAgentRequest`（包括模型从
/// 未提供过的 `api_config_id`/`base_url`）。
#[tauri::command]
pub async fn workspace_resolve_proposal(
    proposal_id: String,
    approved: bool,
    request: Option<CreateAgentRequest>,
    pending: State<'_, PendingProposals>,
    app_handle: AppHandle,
) -> Result<(), WorkspaceError> {
    let sender = {
        let mut map = pending.0.lock().unwrap();
        map.remove(&proposal_id)
    };
    let Some(sender) = sender else {
        // 发起这条等待的阻塞调用已经不在了（超时收场、被别人抢先处理，或者
        // 应用重启过）。顺手把数据库里的记录也标掉并广播移除，免得它变成一张
        // 永远点不动的僵尸卡片。
        mark_pending_event_resolved(&app_handle, &proposal_id).await;
        return Err(WorkspaceError::NotFound(format!("提议 {} 已过期或已被处理", proposal_id)));
    };

    let decision = if approved {
        match request {
            Some(req) => ProposalDecision::Approved(Box::new(req)),
            None => {
                return Err(WorkspaceError::InvalidConfig(
                    "同意创建时必须提供完整的 Agent 配置".to_string(),
                ))
            }
        }
    } else {
        ProposalDecision::Rejected
    };

    let _ = sender.send(decision);
    mark_pending_event_resolved(&app_handle, &proposal_id).await;
    Ok(())
}

/// 让用户绕过主 Agent，直接批准/拒绝一个子 Agent 待处理的 `workspace_sleep`
/// 请求——对应设计文档里"用户也能直接代为批准/拒绝"这条越权规则。谁先把
/// 这条记录从 map 里摘掉（这里，或者主 Agent 调用 `workspace_approve_sleep`/
/// `workspace_reject_sleep`），谁的决定就真正生效。
#[tauri::command]
pub async fn workspace_resolve_sleep_request(
    request_id: String,
    approved: bool,
    pending: State<'_, PendingSleepRequests>,
    app_handle: AppHandle,
) -> Result<(), WorkspaceError> {
    let sender = {
        let mut map = pending.0.lock().unwrap();
        map.remove(&request_id)
    };
    let Some(sender) = sender else {
        mark_pending_event_resolved(&app_handle, &request_id).await;
        return Err(WorkspaceError::NotFound(format!("休眠请求 {} 已过期或已被处理", request_id)));
    };
    let _ = sender.send(approved);
    mark_pending_event_resolved(&app_handle, &request_id).await;
    Ok(())
}

/// 用户对"追加工具轮数"申请的越权裁决——与休眠申请同款规则：主 Agent 的
/// 审批工具和这里谁先摘走 sender，谁的决定生效。
#[tauri::command]
pub async fn workspace_resolve_rounds_request(
    request_id: String,
    approved: bool,
    pending: State<'_, PendingRoundsRequests>,
    app_handle: AppHandle,
) -> Result<(), WorkspaceError> {
    let sender = {
        let mut map = pending.0.lock().unwrap();
        map.remove(&request_id)
    };
    let Some(sender) = sender else {
        mark_pending_event_resolved(&app_handle, &request_id).await;
        return Err(WorkspaceError::NotFound(format!("轮数申请 {} 已过期或已被处理", request_id)));
    };
    let _ = sender.send(approved);
    mark_pending_event_resolved(&app_handle, &request_id).await;
    Ok(())
}

/// 前端在用户对着 `workspace://question` 事件弹出的卡片输入完答案后调用。
#[tauri::command]
pub async fn workspace_resolve_question(
    question_id: String,
    answer: String,
    pending: State<'_, PendingQuestions>,
    app_handle: AppHandle,
) -> Result<(), WorkspaceError> {
    let sender = {
        let mut map = pending.0.lock().unwrap();
        map.remove(&question_id)
    };
    let Some(sender) = sender else {
        mark_pending_event_resolved(&app_handle, &question_id).await;
        return Err(WorkspaceError::NotFound(format!("问题 {} 已过期或已被处理", question_id)));
    };
    let _ = sender.send(answer);
    mark_pending_event_resolved(&app_handle, &question_id).await;
    Ok(())
}

/// 前端在用户批准/拒绝一张 `workspace://tool-approval` 卡片后调用。
/// `remember` 为 true 且是批准时，把该工具写进这个 Agent 的白名单——之后
/// 同一工具对它不再弹审批（下次唤醒起生效；编辑表单可撤销）。
#[tauri::command]
pub async fn workspace_resolve_tool_approval(
    approval_id: String,
    approved: bool,
    remember: Option<bool>,
    agent_id: Option<String>,
    tool_name: Option<String>,
    pending: State<'_, PendingToolApprovals>,
    db_state: State<'_, DbState>,
    app_handle: AppHandle,
) -> Result<(), WorkspaceError> {
    let sender = {
        let mut map = pending.0.lock().unwrap();
        map.remove(&approval_id)
    };
    let Some(sender) = sender else {
        mark_pending_event_resolved(&app_handle, &approval_id).await;
        return Err(WorkspaceError::NotFound(format!("工具调用审批 {} 已过期或已被处理", approval_id)));
    };

    if approved && remember.unwrap_or(false) {
        if let (Some(agent_id), Some(tool_name)) = (agent_id, tool_name) {
            let db = db_state.0.lock().await;
            match db::open_conn(&db.path).and_then(|conn| db::add_tool_to_whitelist(&conn, &agent_id, &tool_name)) {
                Ok(()) => log::info!("[workspace] 工具 {} 已加入 Agent {} 的审批白名单", tool_name, agent_id),
                Err(e) => log::warn!("[workspace] 写入工具白名单失败: {}", e),
            }
        }
    }

    let _ = sender.send(approved);
    mark_pending_event_resolved(&app_handle, &approval_id).await;
    Ok(())
}

// ============ ??? ============
//
// - requests: ?????? / ?? Agent??????????????????????????
// - danger: ??????????????

mod danger;
mod requests;

pub(crate) use danger::*;
pub(crate) use requests::*;
