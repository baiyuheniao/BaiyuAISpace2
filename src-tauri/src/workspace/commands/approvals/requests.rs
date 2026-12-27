// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ?????? / ?? Agent???????????

use super::*;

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
