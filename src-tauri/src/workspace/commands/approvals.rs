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

/// 标记一条待处理事项已解决，并广播 `workspace://pending-resolved` 事件让
/// 前端移除对应卡片——不管它是被用户点的、被主 Agent 用工具处理的、还是
/// 超时/取消自动收场的。没有这个事件，凡是"不经前端的手"解决的事项，卡片
/// 都会在界面上一直挂着，用户再点一次就报"不存在或已被处理"。
pub(crate) async fn mark_pending_event_resolved(app_handle: &AppHandle, id: &str) {
    {
        let db_state = app_handle.state::<DbState>();
        let db = db_state.0.lock().await;
        match db::open_conn(&db.path) {
            Ok(conn) => {
                if let Err(e) = db::resolve_pending_event(&conn, id) {
                    log::error!("[workspace] 标记待处理事项已解决失败: {}", e);
                }
            }
            Err(e) => log::error!("[workspace] 打开数据库连接失败（标记待处理事项）: {}", e),
        }
    }
    let _ = app_handle.emit("workspace://pending-resolved", serde_json::json!({ "id": id }));
}

pub(crate) async fn record_pending_event(
    app_handle: &AppHandle,
    workspace_id: &str,
    agent_id: &str,
    agent_name: &str,
    kind: &str,
    payload: serde_json::Value,
    id: &str,
) {
    let event = WorkspacePendingEvent {
        id: id.to_string(),
        workspace_id: workspace_id.to_string(),
        agent_id: agent_id.to_string(),
        agent_name: agent_name.to_string(),
        kind: kind.to_string(),
        payload,
        created_at: Utc::now().timestamp_millis(),
        resolved_at: None,
    };
    let db_state = app_handle.state::<DbState>();
    let db = db_state.0.lock().await;
    match db::open_conn(&db.path) {
        Ok(conn) => {
            if let Err(e) = db::insert_pending_event(&conn, &event) {
                log::error!("[workspace] 持久化待处理事项失败: {}", e);
            }
        }
        Err(e) => log::error!("[workspace] 打开数据库连接失败（持久化待处理事项）: {}", e),
    }
}

// ---------------------------------------------------------------------------
// 两条创建路径和 Agent 循环共用的内部辅助函数
// ---------------------------------------------------------------------------

/// 注册一条待处理的提议，通知前端，然后阻塞等待（只阻塞这一次工具调用的
/// 处理流程，不影响应用其他部分），直到用户通过 `workspace_resolve_proposal`
/// 批准/拒绝、10 分钟无响应超时、或者工作组/Agent 在此期间被删除
/// （`cancel` 触发）。如果不跟 `cancel` 做 race，这个等待原本会一直占着这个
/// 任务，最长撑满整整 10 分钟超时，删除之后还在往一个已经不存在的工作组
/// 里写日志。
pub(crate) async fn propose_agent_creation(
    app_handle: &AppHandle,
    pending: &PendingProposals,
    workspace_id: &str,
    proposing_agent: &WorkspaceAgent,
    draft: CreateAgentRequest,
    cancel: &CancellationToken,
) -> serde_json::Value {
    let proposal_id = Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();
    {
        let mut map = pending.0.lock().unwrap();
        map.insert(proposal_id.clone(), tx);
    }

    let _ = app_handle.emit(
        "workspace://agent-proposal",
        serde_json::json!({
            "proposalId": proposal_id,
            "workspaceId": workspace_id,
            "proposedByAgentId": proposing_agent.id,
            "proposedByAgentName": proposing_agent.name,
            "draft": draft,
            "createdAt": Utc::now().timestamp_millis(),
        }),
    );

    record_pending_event(
        app_handle,
        workspace_id,
        &proposing_agent.id,
        &proposing_agent.name,
        "proposal",
        serde_json::json!({ "draft": draft, "proposalId": proposal_id }),
        &proposal_id,
    )
    .await;

    insert_workspace_log(
        app_handle,
        workspace_id,
        Some(proposing_agent.id.clone()),
        "agent_proposal",
        format!(
            "{} 提议创建新 Agent「{}」（{} / {}），等待用户确认",
            proposing_agent.name, draft.name, draft.provider, draft.model
        ),
    )
    .await;

    let outcome = tokio::select! {
        _ = cancel.cancelled() => {
            pending.0.lock().unwrap().remove(&proposal_id);
            None
        }
        result = tokio::time::timeout(Duration::from_secs(PROPOSAL_TIMEOUT_SECS), rx) => Some(result),
    };

    let response = match outcome {
        None => {
            mark_pending_event_resolved(app_handle, &proposal_id).await;
            return serde_json::json!({ "status": "cancelled", "message": "工作组已被删除" });
        }
        Some(Ok(Ok(ProposalDecision::Approved(final_request)))) => {
            let agent_handles = app_handle.state::<WorkspaceState>().0.clone();
            match spawn_agent_internal(app_handle, agent_handles, *final_request).await {
                Ok(agent) => serde_json::json!({ "status": "approved", "agentId": agent.id, "name": agent.name }),
                Err(e) => serde_json::json!({ "status": "error", "message": e.to_string() }),
            }
        }
        Some(Ok(Ok(ProposalDecision::Rejected))) => serde_json::json!({ "status": "rejected_by_user" }),
        Some(Ok(Err(_))) => serde_json::json!({ "status": "rejected_by_user" }),
        Some(Err(_)) => {
            pending.0.lock().unwrap().remove(&proposal_id);
            serde_json::json!({ "status": "timed_out", "message": "用户在 10 分钟内没有响应，提议已取消" })
        }
    };
    mark_pending_event_resolved(app_handle, &proposal_id).await;
    response
}

/// 注册一条待处理的休眠请求，告知主 Agent（同时唤醒它），然后阻塞等待，
/// 直到主 Agent 调用 `workspace_approve_sleep`/`workspace_reject_sleep`、
/// 用户通过 `workspace_resolve_sleep_request` 越权处理、10 分钟无响应超时
/// （保持清醒是比悄无声息地让 Agent 沉默下去更安全的默认行为），或者
/// `cancel` 因工作组/Agent 被删除而触发。
pub(crate) async fn request_sleep_approval(
    app_handle: &AppHandle,
    workspace_id: &str,
    agent: &WorkspaceAgent,
    reason: &str,
    cancel: &CancellationToken,
) -> bool {
    let request_id = Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();
    {
        let pending = app_handle.state::<PendingSleepRequests>();
        pending.0.lock().unwrap().insert(request_id.clone(), tx);
    }

    let _ = app_handle.emit(
        "workspace://sleep-request",
        serde_json::json!({
            "requestId": request_id, "workspaceId": workspace_id,
            "agentId": agent.id, "agentName": agent.name, "reason": reason,
            "createdAt": Utc::now().timestamp_millis(),
        }),
    );

    record_pending_event(
        app_handle,
        workspace_id,
        &agent.id,
        &agent.name,
        "sleep",
        serde_json::json!({ "reason": reason, "requestId": request_id }),
        &request_id,
    )
    .await;

    if let Some(main_id) = find_main_agent_id(app_handle, workspace_id).await {
        send_workspace_message(
            app_handle,
            workspace_id,
            "system",
            &main_id,
            &format!(
                "Agent「{}」请求进入休眠状态（request_id={}），原因：{}。如果同意，调用 workspace_approve_sleep \
                 工具并填入这个 request_id；如果不同意，调用 workspace_reject_sleep。",
                agent.name, request_id, reason
            ),
        )
        .await;
    }
    insert_workspace_log(app_handle, workspace_id, Some(agent.id.clone()), "sleep_request", format!("{} 申请休眠：{}", agent.name, reason))
        .await;

    let outcome = tokio::select! {
        _ = cancel.cancelled() => {
            app_handle.state::<PendingSleepRequests>().0.lock().unwrap().remove(&request_id);
            None
        }
        result = tokio::time::timeout(Duration::from_secs(PROPOSAL_TIMEOUT_SECS), rx) => Some(result),
    };

    let approved = match outcome {
        None => {
            mark_pending_event_resolved(app_handle, &request_id).await;
            return false;
        }
        Some(Ok(Ok(approved))) => approved,
        Some(Ok(Err(_))) => false,
        Some(Err(_)) => {
            app_handle.state::<PendingSleepRequests>().0.lock().unwrap().remove(&request_id);
            false
        }
    };
    mark_pending_event_resolved(app_handle, &request_id).await;
    approved
}

/// 注册一条"追加工具轮数"申请并阻塞等待裁决（主 Agent 的审批工具 / 用户
/// 越权 / 超时或取消视为拒绝），流程与 `request_sleep_approval` 同款。
pub(crate) async fn request_more_rounds_approval(
    app_handle: &AppHandle,
    workspace_id: &str,
    agent: &WorkspaceAgent,
    rounds: u32,
    reason: &str,
    cancel: &CancellationToken,
) -> bool {
    let request_id = Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();
    {
        let pending = app_handle.state::<PendingRoundsRequests>();
        pending.0.lock().unwrap().insert(request_id.clone(), tx);
    }

    let _ = app_handle.emit(
        "workspace://rounds-request",
        serde_json::json!({
            "requestId": request_id, "workspaceId": workspace_id,
            "agentId": agent.id, "agentName": agent.name,
            "rounds": rounds, "reason": reason,
            "createdAt": Utc::now().timestamp_millis(),
        }),
    );

    record_pending_event(
        app_handle,
        workspace_id,
        &agent.id,
        &agent.name,
        "more_rounds",
        serde_json::json!({ "rounds": rounds, "reason": reason, "requestId": request_id }),
        &request_id,
    )
    .await;

    if let Some(main_id) = find_main_agent_id(app_handle, workspace_id).await {
        send_workspace_message(
            app_handle,
            workspace_id,
            "system",
            &main_id,
            &format!(
                "Agent「{}」申请为本次唤醒追加 {} 轮工具调用（request_id={}），理由：{}。如果同意，\
                 调用 workspace_approve_more_rounds 工具并填入这个 request_id；如果不同意，调用 \
                 workspace_reject_more_rounds。",
                agent.name, rounds, request_id, reason
            ),
        )
        .await;
    }
    insert_workspace_log(
        app_handle,
        workspace_id,
        Some(agent.id.clone()),
        "rounds_request",
        format!("{} 申请追加 {} 轮工具调用：{}", agent.name, rounds, reason),
    )
    .await;

    let outcome = tokio::select! {
        _ = cancel.cancelled() => {
            app_handle.state::<PendingRoundsRequests>().0.lock().unwrap().remove(&request_id);
            None
        }
        result = tokio::time::timeout(Duration::from_secs(PROPOSAL_TIMEOUT_SECS), rx) => Some(result),
    };

    let approved = match outcome {
        None => {
            mark_pending_event_resolved(app_handle, &request_id).await;
            return false;
        }
        Some(Ok(Ok(approved))) => approved,
        Some(Ok(Err(_))) => false,
        Some(Err(_)) => {
            app_handle.state::<PendingRoundsRequests>().0.lock().unwrap().remove(&request_id);
            false
        }
    };
    mark_pending_event_resolved(app_handle, &request_id).await;
    approved
}

/// 注册一条待处理的问题，通知前端弹出答题卡片，然后阻塞等待，直到用户
/// 通过 `workspace_resolve_question` 回答、10 分钟无响应超时、或者
/// `cancel` 因工作组/Agent 被删除而触发。
pub(crate) async fn request_user_answer(
    app_handle: &AppHandle,
    workspace_id: &str,
    agent: &WorkspaceAgent,
    question: &str,
    cancel: &CancellationToken,
) -> String {
    let question_id = Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();
    {
        let pending = app_handle.state::<PendingQuestions>();
        pending.0.lock().unwrap().insert(question_id.clone(), tx);
    }

    let _ = app_handle.emit(
        "workspace://question",
        serde_json::json!({
            "questionId": question_id, "workspaceId": workspace_id,
            "agentId": agent.id, "agentName": agent.name, "question": question,
            "createdAt": Utc::now().timestamp_millis(),
        }),
    );
    record_pending_event(
        app_handle,
        workspace_id,
        &agent.id,
        &agent.name,
        "question",
        serde_json::json!({ "question": question, "questionId": question_id }),
        &question_id,
    )
    .await;
    insert_workspace_log(app_handle, workspace_id, Some(agent.id.clone()), "question", format!("{} 提问：{}", agent.name, question)).await;

    let outcome = tokio::select! {
        _ = cancel.cancelled() => {
            app_handle.state::<PendingQuestions>().0.lock().unwrap().remove(&question_id);
            None
        }
        result = tokio::time::timeout(Duration::from_secs(PROPOSAL_TIMEOUT_SECS), rx) => Some(result),
    };

    let answer = match outcome {
        None => {
            mark_pending_event_resolved(app_handle, &question_id).await;
            return "（工作组已被删除）".to_string();
        }
        Some(Ok(Ok(answer))) => {
            // 把回答落库成一条静默消息（不触发唤醒——回答已经通过工具结果送进
            // 当前这次唤醒了）：时间线上问答俱全，Agent 之后的唤醒按消息表重建
            // 历史时，用户说过的话也不会凭空消失。
            let brief: String = question.chars().take(40).collect();
            let ellipsis = if question.chars().count() > 40 { "…" } else { "" };
            send_workspace_message_silent(
                app_handle,
                workspace_id,
                "user",
                &agent.id,
                &format!("（回答提问「{}{}」）{}", brief, ellipsis, answer),
            )
            .await;
            answer
        }
        Some(Ok(Err(_))) => "（用户没有回答）".to_string(),
        Some(Err(_)) => {
            app_handle.state::<PendingQuestions>().0.lock().unwrap().remove(&question_id);
            insert_workspace_log(
                app_handle,
                workspace_id,
                Some(agent.id.clone()),
                "question",
                format!("{} 的提问超时未获回答", agent.name),
            )
            .await;
            "（用户在限定时间内没有回答）".to_string()
        }
    };
    mark_pending_event_resolved(app_handle, &question_id).await;
    answer
}

/// 注册一条待处理的 MCP 工具调用审批，通知前端，然后阻塞等待，直到用户
/// 批准/拒绝、10 分钟无响应超时、或者 `cancel` 触发。跟休眠审批的默认行为
/// （保持清醒是安全的）不同，这里超时/取消时默认是**拒绝**——一次真实的
/// 工具调用（可能涉及有文件系统/shell 能力的 MCP 服务器）如果没人处理，
/// 绝不能悄悄放行。
pub(crate) async fn request_tool_approval(
    app_handle: &AppHandle,
    workspace_id: &str,
    agent: &WorkspaceAgent,
    tool_name: &str,
    arguments: &serde_json::Value,
    cancel: &CancellationToken,
) -> bool {
    let approval_id = Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();
    {
        let pending = app_handle.state::<PendingToolApprovals>();
        pending.0.lock().unwrap().insert(approval_id.clone(), tx);
    }

    let _ = app_handle.emit(
        "workspace://tool-approval",
        serde_json::json!({
            "approvalId": approval_id, "workspaceId": workspace_id,
            "agentId": agent.id, "agentName": agent.name,
            "toolName": tool_name, "arguments": arguments,
            "createdAt": Utc::now().timestamp_millis(),
        }),
    );
    record_pending_event(
        app_handle,
        workspace_id,
        &agent.id,
        &agent.name,
        "tool_approval",
        serde_json::json!({ "toolName": tool_name, "arguments": arguments, "approvalId": approval_id }),
        &approval_id,
    )
    .await;
    insert_workspace_log(
        app_handle,
        workspace_id,
        Some(agent.id.clone()),
        "tool_approval",
        format!("{} 请求执行工具「{}」，等待用户批准", agent.name, tool_name),
    )
    .await;

    let outcome = tokio::select! {
        _ = cancel.cancelled() => {
            app_handle.state::<PendingToolApprovals>().0.lock().unwrap().remove(&approval_id);
            None
        }
        result = tokio::time::timeout(Duration::from_secs(PROPOSAL_TIMEOUT_SECS), rx) => Some(result),
    };

    let approved = match outcome {
        None => {
            mark_pending_event_resolved(app_handle, &approval_id).await;
            return false;
        }
        Some(Ok(Ok(approved))) => approved,
        Some(Ok(Err(_))) => false,
        Some(Err(_)) => {
            app_handle.state::<PendingToolApprovals>().0.lock().unwrap().remove(&approval_id);
            false
        }
    };
    mark_pending_event_resolved(app_handle, &approval_id).await;
    approved
}

/// "这个 MCP 工具一旦用错真的会造成实质损害"的关键词启发式判断——对工具的
/// 名字和描述做匹配（不区分大小写，子串匹配）。刻意只覆盖破坏性/修改性/
/// 执行类动词，不包括只读的（list/get/search/query/read/fetch 之类）——
/// 那些继续自动放行，不然审批门就会变成一堆没人真的会看、只会无脑点"同意"
/// 的噪音。中英文动词都收录了，因为 MCP 工具描述两种语言都可能出现。
pub(crate) const DANGEROUS_TOOL_KEYWORDS: &[&str] = &[
    "delete", "remove", "drop", "truncate", "wipe", "format", "destroy", "purge",
    "kill", "terminate", "uninstall", "shutdown", "reboot",
    "exec", "execute", "eval", "shell", "command", "spawn", "subprocess", "run_code", "runcode",
    "write", "overwrite", "modify", "move", "rename", "chmod", "chown",
    "删除", "移除", "清空", "格式化", "销毁", "卸载", "关机", "重启",
    "执行命令", "执行代码", "运行命令", "运行代码", "写入", "覆盖", "修改文件", "移动文件", "重命名",
];

pub(crate) fn is_dangerous_tool(name: &str, description: &str) -> bool {
    let haystack = format!("{} {}", name, description).to_lowercase();
    DANGEROUS_TOOL_KEYWORDS.iter().any(|kw| {
        if kw.is_ascii() {
            // 英文关键词要求整词命中："skill" 不该因为包含 "kill" 被拦下，
            // "commands" 也不该被 "command" 误伤。下划线/连字符/空格/中文
            // 字符都算词边界，所以 "kill_process"、"write_file" 照常命中。
            contains_ascii_word(&haystack, kw)
        } else {
            // 中文没有词边界可言，维持子串匹配。
            haystack.contains(kw)
        }
    })
}

pub(crate) fn contains_ascii_word(haystack: &str, word: &str) -> bool {
    let bytes = haystack.as_bytes();
    haystack.match_indices(word).any(|(pos, _)| {
        let before_ok = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric();
        let end = pos + word.len();
        let after_ok = end >= bytes.len() || !bytes[end].is_ascii_alphanumeric();
        before_ok && after_ok
    })
}
