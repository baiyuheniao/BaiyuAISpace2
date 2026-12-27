// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 与用户/其他 Agent 打交道的工具：发消息、提问、便签、任务清单、写日志

use super::*;

pub(super) async fn tool_workspace_message(app_handle: &AppHandle, workspace: &Workspace, agent: &WorkspaceAgent, call: &PendingToolCall, round_thinking: &TurnThinking) -> serde_json::Value {
    let raw_to = call.arguments.get("to_agent_id").and_then(|v| v.as_str()).unwrap_or("all").to_string();
    let content = call.arguments.get("content").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if content.trim().is_empty() {
        return serde_json::json!({ "error": "content 不能为空" });
    }
    // 模型经常记不住创建时拿到的 UUID，只记得自己给 Agent 起的名字，
    // 于是拿名字当 id 传进来——如果不在这里兜底解析，消息会带着一个
    // 谁都不认的 to_agent_id 静默落库：唤醒查不到 handle、历史回放也
    // 按真实 id 过滤不出这条消息，目标 Agent 永远收不到，模型却拿到
    // 一个 "sent" 的假成功，会一直误以为对方在处理。
    let to_agent_id = if raw_to == "all" {
        raw_to
    } else {
        let members = list_agents_for_workspace(app_handle, &workspace.id).await;
        if members.iter().any(|a| a.id == raw_to) {
            raw_to
        } else if let Some(matched) = members.iter().find(|a| a.name == raw_to) {
            matched.id.clone()
        } else {
            return serde_json::json!({
                "error": format!(
                    "找不到 id 或名字为「{}」的 Agent，请先调用 workspace_agent_list 确认目标 Agent 的真实 id",
                    raw_to
                )
            });
        }
    };
    if to_agent_id == agent.id {
        return serde_json::json!({ "error": "不能给自己发消息，请使用 workspace_agent_list 查看其他 Agent 的 id" });
    }
    send_workspace_message_with_thinking(app_handle, &workspace.id, &agent.id, &to_agent_id, &content, round_thinking).await;
    serde_json::json!({ "status": "sent", "to": to_agent_id })
}

pub(super) async fn tool_workspace_asks(app_handle: &AppHandle, workspace: &Workspace, agent: &WorkspaceAgent, call: &PendingToolCall, cancel: &CancellationToken) -> serde_json::Value {
    let question = call.arguments.get("question").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if question.trim().is_empty() {
        return serde_json::json!({ "error": "question 不能为空" });
    }
    set_agent_status(app_handle, &agent.id, AgentStatus::WaitingAnswer).await;
    let answer = request_user_answer(app_handle, &workspace.id, agent, &question, cancel).await;
    set_agent_status(app_handle, &agent.id, AgentStatus::Running).await;
    serde_json::json!({ "answer": answer })
}

pub(super) async fn tool_workspace_scratchpad(app_handle: &AppHandle, agent: &WorkspaceAgent, call: &PendingToolCall) -> serde_json::Value {
    let action = call.arguments.get("action").and_then(|v| v.as_str()).unwrap_or("read");
    let db_state = app_handle.state::<DbState>();
    let new_content = match action {
        "clear" => Some(String::new()),
        "replace" => Some(call.arguments.get("content").and_then(|v| v.as_str()).unwrap_or("").to_string()),
        "append" => {
            let line = call.arguments.get("content").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if line.is_empty() {
                return serde_json::json!({ "error": "append 需要非空 content" });
            }
            let current = agent.scratchpad.clone();
            Some(if current.is_empty() { line } else { format!("{}\n{}", current, line) })
        }
        "read" => None,
        other => return serde_json::json!({ "error": format!("未知 action: {}", other) }),
    };
    if let Some(content) = &new_content {
        let db = db_state.0.lock().await;
        match db::open_conn(&db.path) {
            Ok(conn) => {
                if let Err(e) = db::set_scratchpad(&conn, &agent.id, content) {
                    return serde_json::json!({ "error": format!("写入失败: {}", e) });
                }
            }
            Err(e) => return serde_json::json!({ "error": format!("打开数据库连接失败: {}", e) }),
        }
    }
    let current = match &new_content {
        Some(c) => c.clone(),
        None => {
            // 读操作现查一次库，而不是用调用这个工具时已经在内存里的
            // agent 快照——万一同一次唤醒里工具轮之间有过其他写入
            // （目前不会，但语义上"读"就该读最新值）。
            let db = db_state.0.lock().await;
            match db::open_conn(&db.path) {
                Ok(conn) => db::get_scratchpad(&conn, &agent.id).unwrap_or_else(|_| agent.scratchpad.clone()),
                Err(_) => agent.scratchpad.clone(),
            }
        }
    };
    serde_json::json!({ "scratchpad": current })
}

pub(super) async fn tool_workspace_task_list(app_handle: &AppHandle, agent: &WorkspaceAgent, call: &PendingToolCall) -> serde_json::Value {
    let action = call.arguments.get("action").and_then(|v| v.as_str()).unwrap_or("list");
    let db_state = app_handle.state::<DbState>();
    let db = db_state.0.lock().await;
    let conn = match db::open_conn(&db.path) {
        Ok(c) => c,
        Err(e) => return serde_json::json!({ "error": format!("打开数据库连接失败: {}", e) }),
    };
    match action {
        "add" => {
            let content = call.arguments.get("content").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if content.is_empty() {
                return serde_json::json!({ "error": "add 需要非空 content" });
            }
            let now = Utc::now().timestamp_millis();
            let task = WorkspaceAgentTask { id: Uuid::new_v4().to_string(), agent_id: agent.id.clone(), content, done: false, created_at: now, updated_at: now };
            if let Err(e) = db::insert_task(&conn, &task) {
                return serde_json::json!({ "error": format!("新增任务失败: {}", e) });
            }
            // 告诉前端这个 Agent 的任务清单变了——否则用户面板上看到的
            // 一直是旧清单，只能靠手动刷新按钮兜底。
            let _ = app_handle.emit("workspace://tasks-updated", serde_json::json!({ "agentId": agent.id }));
            serde_json::json!({ "status": "added", "taskId": task.id })
        }
        "complete" | "reopen" => {
            let Some(task_id) = call.arguments.get("task_id").and_then(|v| v.as_str()) else {
                return serde_json::json!({ "error": "缺少 task_id" });
            };
            if let Err(e) = db::set_task_done(&conn, task_id, action == "complete") {
                return serde_json::json!({ "error": e.to_string() });
            }
            let _ = app_handle.emit("workspace://tasks-updated", serde_json::json!({ "agentId": agent.id }));
            serde_json::json!({ "status": "ok" })
        }
        "remove" => {
            let Some(task_id) = call.arguments.get("task_id").and_then(|v| v.as_str()) else {
                return serde_json::json!({ "error": "缺少 task_id" });
            };
            if let Err(e) = db::delete_task(&conn, task_id) {
                return serde_json::json!({ "error": format!("删除任务失败: {}", e) });
            }
            let _ = app_handle.emit("workspace://tasks-updated", serde_json::json!({ "agentId": agent.id }));
            serde_json::json!({ "status": "removed" })
        }
        "list" => match db::list_tasks(&conn, &agent.id) {
            Ok(tasks) => serde_json::json!(tasks),
            Err(e) => serde_json::json!({ "error": format!("读取任务清单失败: {}", e) }),
        },
        other => serde_json::json!({ "error": format!("未知 action: {}", other) }),
    }
}

pub(super) async fn tool_workspace_log(app_handle: &AppHandle, workspace: &Workspace, agent: &WorkspaceAgent, call: &PendingToolCall) -> serde_json::Value {
    let content = call.arguments.get("content").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if content.trim().is_empty() {
        return serde_json::json!({ "error": "content 不能为空" });
    }
    insert_workspace_log(app_handle, &workspace.id, Some(agent.id.clone()), "agent_note", content).await;
    serde_json::json!({ "status": "logged" })
}
