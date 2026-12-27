// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 定时任务工具：创建 / 列表 / 删除 / 开关 / 试运行

use super::*;

pub(super) async fn tool_workspace_schedule(app_handle: &AppHandle, workspace: &Workspace, agent: &WorkspaceAgent, call: &PendingToolCall, cancel: &CancellationToken) -> serde_json::Value {
    use crate::scheduler::{agent_tool, db as sched_db};
    let action = call.arguments.get("action").and_then(|v| v.as_str()).unwrap_or("list");
    let db_state = app_handle.state::<DbState>();
    let changed = |what: &str| {
        let _ = app_handle.emit("scheduler://changed", serde_json::json!({ "workspaceId": workspace.id, "action": what }));
    };
    match action {
        "create" => {
            let agents: Vec<(String, String)> = {
                let db = db_state.0.lock().await;
                match db::open_conn(&db.path) {
                    Ok(conn) => db::list_agents(&conn, &workspace.id)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|a| (a.id, a.name))
                        .collect(),
                    Err(e) => return serde_json::json!({ "error": format!("打开数据库连接失败: {}", e) }),
                }
            };
            let request = match agent_tool::build_create_request(
                &call.arguments, &workspace.id, &agent.id, &agents, Utc::now().timestamp_millis(),
            ) {
                Ok(r) => r,
                Err(e) => return serde_json::json!({ "error": e }),
            };
            let existing = {
                let db = db_state.0.lock().await;
                rusqlite::Connection::open(&db.path)
                    .map_err(|e| e.to_string())
                    .and_then(|conn| sched_db::count_agent_schedules(&conn, &workspace.id).map_err(|e| e.to_string()))
            };
            match existing {
                Ok(n) if n >= agent_tool::MAX_AGENT_SCHEDULES_PER_WORKSPACE => {
                    return serde_json::json!({
                        "error": format!("本工作组里 Agent 创建的定时任务已达上限 {} 个，请先 delete 不用的", agent_tool::MAX_AGENT_SCHEDULES_PER_WORKSPACE)
                    })
                }
                Ok(_) => {}
                Err(e) => return serde_json::json!({ "error": format!("读取定时任务失败: {}", e) }),
            }

            let target_label = match &request.target_agent_id {
                None => "工作组内所有 Agent".to_string(),
                Some(id) => agents.iter().find(|(aid, _)| aid == id).map(|(_, n)| n.clone()).unwrap_or_else(|| id.clone()),
            };
            let summary = agent_tool::approval_summary(&request, &target_label);

            set_agent_status(app_handle, &agent.id, AgentStatus::WaitingApproval).await;
            let approved = request_tool_approval(app_handle, &workspace.id, agent, "workspace_schedule", &summary, cancel).await;
            set_agent_status(app_handle, &agent.id, AgentStatus::Running).await;
            if !approved {
                return serde_json::json!({ "status": "rejected", "message": "用户没有批准创建这个定时任务" });
            }

            if let Err(e) = agent_tool::ensure_still_in_future(&request, Utc::now().timestamp_millis()) {
                return serde_json::json!({ "error": e });
            }
            let created_by = Some(agent_tool::created_by_agent(&agent.id, &agent.name));
            match crate::scheduler::commands::create_schedule_record(
                request, created_by, Some(agent_tool::MAX_AGENT_SCHEDULES_PER_WORKSPACE), &db_state,
            ).await {
                Ok(schedule) => {
                    insert_workspace_log(
                        app_handle, &workspace.id, Some(agent.id.clone()), "schedule_created",
                        format!("{} 创建了定时任务「{}」（{}）", agent.name, schedule.name, summary["触发时间"].as_str().unwrap_or("")),
                    ).await;
                    changed("create");
                    serde_json::json!({ "status": "created", "schedule": agent_tool::schedule_summary(&schedule) })
                }
                Err(e) => serde_json::json!({ "error": e }),
            }
        }
        "list" => {
            let db = db_state.0.lock().await;
            match rusqlite::Connection::open(&db.path)
                .map_err(|e| e.to_string())
                .and_then(|conn| sched_db::list_schedules(&conn, Some(&workspace.id)).map_err(|e| e.to_string()))
            {
                Ok(list) => serde_json::json!(list.iter().map(agent_tool::schedule_summary).collect::<Vec<_>>()),
                Err(e) => serde_json::json!({ "error": format!("读取定时任务失败: {}", e) }),
            }
        }
        "delete" | "toggle" => {
            let Some(id) = call.arguments.get("schedule_id").and_then(|v| v.as_str()) else {
                return serde_json::json!({ "error": "缺少 schedule_id" });
            };
            let db = db_state.0.lock().await;
            let conn = match rusqlite::Connection::open(&db.path) {
                Ok(c) => c,
                Err(e) => return serde_json::json!({ "error": format!("打开数据库连接失败: {}", e) }),
            };
            let target = match sched_db::get_schedule(&conn, id) {
                Ok(Some(s)) if s.workspace_id.as_deref() == Some(workspace.id.as_str()) => s,
                Ok(_) => return serde_json::json!({ "error": "找不到这个定时任务" }),
                Err(e) => return serde_json::json!({ "error": format!("读取定时任务失败: {}", e) }),
            };
            if !agent_tool::is_agent_created(target.created_by.as_deref()) {
                return serde_json::json!({ "error": "这个任务是用户自己创建的，Agent 不能修改或删除" });
            }
            if action == "delete" {
                if let Err(e) = sched_db::delete_schedule(&conn, id) {
                    return serde_json::json!({ "error": format!("删除失败: {}", e) });
                }
                drop(conn);
                drop(db);
                changed("delete");
                serde_json::json!({ "status": "deleted" })
            } else {
                match sched_db::toggle_schedule(&conn, id) {
                    Ok(Some(s)) => {
                        drop(conn);
                        drop(db);
                        changed("toggle");
                        serde_json::json!({ "status": "ok", "enabled": s.enabled })
                    }
                    Ok(None) => serde_json::json!({ "error": "找不到这个定时任务" }),
                    Err(e) => serde_json::json!({ "error": format!("切换失败: {}", e) }),
                }
            }
        }
        other => serde_json::json!({ "error": format!("未知 action: {}", other) }),
    }
}
