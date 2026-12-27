// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Agent 生命周期相关的工具：列表、创建、休眠申请与审批、追加轮数申请与审批

use super::*;

pub(super) async fn tool_workspace_agent_list(app_handle: &AppHandle, workspace: &Workspace, agent: &WorkspaceAgent) -> serde_json::Value {
    let db_state = app_handle.state::<DbState>();
    let agents = {
        let db = db_state.0.lock().await;
        match db::open_conn(&db.path) {
            Ok(conn) => db::list_agents(&conn, &workspace.id).unwrap_or_default(),
            Err(_) => vec![],
        }
    };
    let summary: Vec<_> = agents
        .iter()
        .map(|a| {
            serde_json::json!({
                "id": a.id, "name": a.name, "role": a.role.as_str(),
                "provider": a.provider, "model": a.model, "status": a.status.as_str(),
                "is_self": a.id == agent.id,
            })
        })
        .collect();
    serde_json::json!(summary)
}

pub(super) async fn tool_workspace_create_agent(app_handle: &AppHandle, workspace: &Workspace, agent: &WorkspaceAgent, call: &PendingToolCall, cancel: &CancellationToken) -> serde_json::Value {
    if agent.role != AgentRole::Main {
        return serde_json::json!({ "error": "只有主 Agent 才能提议创建新的子 Agent" });
    }

    let current_count = {
        let db_state = app_handle.state::<DbState>();
        let db = db_state.0.lock().await;
        db::open_conn(&db.path)
            .ok()
            .and_then(|conn| db::count_agents(&conn, &workspace.id).ok())
            .unwrap_or(0)
    };
    if current_count >= workspace.max_agents as i64 {
        return serde_json::json!({
            "error": format!("工作组 Agent 数量已达上限 ({})，不能再创建新的 Agent", workspace.max_agents)
        });
    }

    let draft = CreateAgentRequest {
        workspace_id: workspace.id.clone(),
        name: call.arguments.get("name").and_then(|v| v.as_str()).unwrap_or("新 Agent").to_string(),
        role: AgentRole::Sub,
        provider: call.arguments.get("provider").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        model: call.arguments.get("model").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        base_url: String::new(),
        api_config_id: String::new(),
        system_prompt: call.arguments.get("system_prompt").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        mcp_server_ids: vec![],
        knowledge_base_ids: vec![],
        active_skill_ids: vec![],
        rag_top_k: default_rag_top_k(),
        rag_retrieval_mode: default_rag_retrieval_mode(),
        rag_reranker_config_id: None,
        rag_reranker_base_url: None,
        rag_reranker_model: None,
        rag_rerank_top_n: None,
        require_tool_approval: default_require_tool_approval(),
        enable_thinking: false,
        include_thinking_history: false,
        max_tool_rounds: call
            .arguments
            .get("max_tool_rounds")
            .and_then(|v| v.as_i64())
            .map(|v| (v as i32).max(1))
            .unwrap_or_else(default_max_tool_rounds),
        history_limit: default_history_limit(),
        max_tokens: None,
        tool_whitelist: vec![],
        file_access_mode: None,
        isolation_mode: None,
    };

    let pending = app_handle.state::<PendingProposals>();
    propose_agent_creation(app_handle, &pending, &workspace.id, agent, draft, cancel).await
}

pub(super) async fn tool_workspace_sleep(app_handle: &AppHandle, workspace: &Workspace, agent: &WorkspaceAgent, call: &PendingToolCall, cancel: &CancellationToken) -> serde_json::Value {
    if agent.role == AgentRole::Main {
        return serde_json::json!({ "error": "主 Agent 不能申请休眠" });
    }
    let reason = call.arguments.get("reason").and_then(|v| v.as_str()).unwrap_or("未说明").to_string();

    set_agent_status(app_handle, &agent.id, AgentStatus::WaitingApproval).await;
    let approved = request_sleep_approval(app_handle, &workspace.id, agent, &reason, cancel).await;
    if approved {
        set_agent_status(app_handle, &agent.id, AgentStatus::Sleeping).await;
        maybe_trigger_main_agent_review(app_handle, &workspace.id).await;
        serde_json::json!({ "status": "approved" })
    } else {
        set_agent_status(app_handle, &agent.id, AgentStatus::Running).await;
        serde_json::json!({ "status": "rejected", "message": "休眠申请被拒绝，请继续当前任务" })
    }
}

pub(super) async fn tool_resolve_sleep_request(app_handle: &AppHandle, agent: &WorkspaceAgent, call: &PendingToolCall) -> serde_json::Value {
    if agent.role != AgentRole::Main {
        return serde_json::json!({ "error": "只有主 Agent 才能审批休眠申请" });
    }
    let request_id = match call.arguments.get("request_id").and_then(|v| v.as_str()) {
        Some(id) => id.to_string(),
        None => return serde_json::json!({ "error": "缺少 request_id" }),
    };
    let approved = call.name == "workspace_approve_sleep";
    let pending = app_handle.state::<PendingSleepRequests>();
    let sender = pending.0.lock().unwrap().remove(&request_id);
    match sender {
        Some(tx) => {
            let _ = tx.send(approved);
            mark_pending_event_resolved(app_handle, &request_id).await;
            serde_json::json!({ "status": "ok" })
        }
        None => serde_json::json!({ "error": format!("休眠请求 {} 不存在或已被处理/超时", request_id) }),
    }
}

pub(super) async fn tool_workspace_request_more_rounds(app_handle: &AppHandle, workspace: &Workspace, agent: &WorkspaceAgent, call: &PendingToolCall, cancel: &CancellationToken) -> serde_json::Value {
    if agent.role == AgentRole::Main {
        return serde_json::json!({
            "error": "主 Agent 的工具轮上限由用户在 Agent 配置里调整，不走申请流程"
        });
    }
    let rounds = call.arguments.get("rounds").and_then(|v| v.as_i64()).unwrap_or(0);
    if rounds < 1 {
        return serde_json::json!({ "error": "rounds 必须是正整数" });
    }
    // 单次申请封顶，防止一句话要走天文数字的配额
    let rounds = rounds.min(50) as u32;
    let reason = call.arguments.get("reason").and_then(|v| v.as_str()).unwrap_or("未说明").to_string();

    set_agent_status(app_handle, &agent.id, AgentStatus::WaitingApproval).await;
    let approved =
        request_more_rounds_approval(app_handle, &workspace.id, agent, rounds, &reason, cancel).await;
    set_agent_status(app_handle, &agent.id, AgentStatus::Running).await;
    if approved {
        // `extra_rounds` 字段是唤醒循环识别"扩容已获批"的信号，
        // 它会据此当场提高本次唤醒的剩余配额
        serde_json::json!({
            "status": "approved",
            "extra_rounds": rounds,
            "message": format!("已获批为本次唤醒追加 {} 轮工具调用", rounds)
        })
    } else {
        serde_json::json!({
            "status": "rejected",
            "message": "申请被拒绝或无人处理，请基于已有信息尽快给出最终回复"
        })
    }
}

pub(super) async fn tool_resolve_rounds_request(app_handle: &AppHandle, agent: &WorkspaceAgent, call: &PendingToolCall) -> serde_json::Value {
    if agent.role != AgentRole::Main {
        return serde_json::json!({ "error": "只有主 Agent 才能审批轮数申请" });
    }
    let request_id = match call.arguments.get("request_id").and_then(|v| v.as_str()) {
        Some(id) => id.to_string(),
        None => return serde_json::json!({ "error": "缺少 request_id" }),
    };
    let approved = call.name == "workspace_approve_more_rounds";
    let pending = app_handle.state::<PendingRoundsRequests>();
    let sender = pending.0.lock().unwrap().remove(&request_id);
    match sender {
        Some(tx) => {
            let _ = tx.send(approved);
            mark_pending_event_resolved(app_handle, &request_id).await;
            serde_json::json!({ "status": "ok" })
        }
        None => serde_json::json!({ "error": format!("轮数申请 {} 不存在或已被处理/超时", request_id) }),
    }
}
