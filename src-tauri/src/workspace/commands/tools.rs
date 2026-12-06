// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

/// 始终可用的 Workspace 工具集。`workspace_create_agent`/
/// `workspace_approve_sleep`/`workspace_reject_sleep` 只有主 Agent 能用；
/// `workspace_sleep` 只有子 Agent 能用（主 Agent 是负责监督全局的那个，让
/// 它去休眠没有意义）；`workspace_message`/`workspace_agent_list`/
/// `workspace_asks` 所有人都能用。
pub(crate) fn workspace_tool_defs(workspace: &Workspace, agent: &WorkspaceAgent) -> Vec<MCPTool> {
    let mut tools = vec![
        MCPTool {
            server_id: "workspace".to_string(),
            server_name: "workspace".to_string(),
            name: "workspace_message".to_string(),
            description: "向工作组内的其他 Agent 或用户发送一条消息。to_agent_id 填具体 Agent 的 id（推荐，用 workspace_agent_list 获取），也可以直接填它的名字；或填 \"all\" 广播给所有人。"
                .to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "to_agent_id": { "type": "string", "description": "目标 Agent 的 id 或名字，或 \"all\" 广播给所有人" },
                    "content": { "type": "string", "description": "消息内容" }
                },
                "required": ["to_agent_id", "content"]
            }),
        },
        MCPTool {
            server_id: "workspace".to_string(),
            server_name: "workspace".to_string(),
            name: "workspace_agent_list".to_string(),
            description: "查看当前工作组内已有哪些 Agent，包括它们的角色、provider/model 和当前状态。".to_string(),
            input_schema: serde_json::json!({ "type": "object", "properties": {} }),
        },
        MCPTool {
            server_id: "workspace".to_string(),
            server_name: "workspace".to_string(),
            name: "workspace_asks".to_string(),
            description: "向用户提一个问题并等待回答（用户会在前端看到弹出的提问卡片）。如果用户在限定时间内没有回答，会收到一个表示\"未回答\"的结果。"
                .to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": { "question": { "type": "string", "description": "要问用户的问题" } },
                "required": ["question"]
            }),
        },
    ];

    tools.push(MCPTool {
        server_id: "workspace".to_string(),
        server_name: "workspace".to_string(),
        name: "workspace_scratchpad".to_string(),
        description: "读写你的私人自由文本备忘。这是跨越「唤醒」持续保留的私有存储之一（普通对话历史只保留\
            最近几十条消息，工具调用的中间结果醒来就丢）——用它记录已查到的资料、当前想法、下一步打算做什么。\
            如果是可勾选完成的具体待办事项，优先用 workspace_task_list 而不是这里。\
            action 为 replace 时整体覆盖，append 时追加一行，clear 清空；省略 content 直接读出当前内容。"
            .to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["read", "replace", "append", "clear"], "description": "read 只读取；replace 整体覆盖；append 追加一行；clear 清空" },
                "content": { "type": "string", "description": "replace/append 时要写入的内容" }
            },
            "required": ["action"]
        }),
    });
    tools.push(MCPTool {
        server_id: "workspace".to_string(),
        server_name: "workspace".to_string(),
        name: "workspace_task_list".to_string(),
        description: "管理你的结构化任务清单，跨「唤醒」持续保留。add 新增一条待办；complete 把某条标记完成；\
            reopen 取消完成标记；remove 删除一条；list 列出全部（含已完成）。清单内容也会自动拼进你的系统提示词，\
            不用每次都手动 list 来提醒自己。"
            .to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["add", "complete", "reopen", "remove", "list"], "description": "要执行的操作" },
                "content": { "type": "string", "description": "action=add 时新任务的内容" },
                "task_id": { "type": "string", "description": "action=complete/reopen/remove 时目标任务的 id" }
            },
            "required": ["action"]
        }),
    });
    tools.push(MCPTool {
        server_id: "workspace".to_string(),
        server_name: "workspace".to_string(),
        name: "workspace_log".to_string(),
        description: "向工作组的共享活动日志写入一条记录（所有 Agent 和用户都能在活动时间线里看到）。".to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": { "content": { "type": "string", "description": "要写入日志的内容" } },
            "required": ["content"]
        }),
    });
    tools.push(MCPTool {
        server_id: "workspace".to_string(),
        server_name: "workspace".to_string(),
        name: "workspace_schedule".to_string(),
        description: "管理定时任务：到点后会给指定 Agent 发一条消息把它唤醒。create 创建（需要用户在界面上批准，\
            只能创建时间类任务：once 单次 / interval 间隔 / daily 每天 / weekly 每周；interval 最短 5 分钟）；\
            list 列出本工作组的定时任务；delete / toggle 只能操作由 Agent 创建的任务。\
            时间一律用用户本地时间。创建前先想清楚触发时要对方做什么，message 要写成对方单独看也能执行的完整指令。"
            .to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["create", "list", "delete", "toggle"], "description": "要执行的操作" },
                "name": { "type": "string", "description": "create：任务名称" },
                "message": { "type": "string", "description": "create：触发时发给目标 Agent 的消息" },
                "kind": { "type": "string", "enum": ["once", "interval", "daily", "weekly"], "description": "create：任务类型" },
                "once_at": { "type": "string", "description": "kind=once：触发时间，本地时间，格式 YYYY-MM-DD HH:MM，必须在未来" },
                "interval_minutes": { "type": "integer", "description": "kind=interval：间隔分钟数（≥5）" },
                "at_time": { "type": "string", "description": "kind=daily/weekly：本地时间，格式 HH:MM" },
                "weekday": { "type": "integer", "description": "kind=weekly：0=周一 … 6=周日" },
                "target_agent_id": { "type": "string", "description": "create：触发时发给谁，Agent 的 id 或名字，\"all\" 表示所有人；省略则发给你自己" },
                "schedule_id": { "type": "string", "description": "delete/toggle：目标任务的 id（用 list 获取）" }
            },
            "required": ["action"]
        }),
    });
    tools.push(MCPTool {
        server_id: "workspace".to_string(),
        server_name: "workspace".to_string(),
        name: "workspace_meeting".to_string(),
        description: "发起一次工作组会议（每个工作组同时只能有一场）。组内其他 Agent 会被邀请参会，\
            大家轮流发言；轮到某位与会者发言时，它会一次性收到此前错过的全部发言。你是本场会议的\
            主持人：想散会时，在签到（workspace_meeting_checkin）时把 end_meeting 设为 true。"
            .to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "topic": { "type": "string", "description": "会议议题" },
                "content": { "type": "string", "description": "你的开场发言" },
                "max_speeches": { "type": "integer", "description": "发言总数上限（可选，默认 30，最大 200），达到后主持人须总结散会" }
            },
            "required": ["topic", "content"]
        }),
    });
    tools.push(MCPTool {
        server_id: "workspace".to_string(),
        server_name: "workspace".to_string(),
        name: "workspace_meeting_checkin".to_string(),
        description: "会议签到/发言工具。收到会议邀请后立即调用它签到（content 留空）；签到后工具会\
            挂起等待，轮到你发言或会议结束时才返回结果（附上你错过的全部发言）。每次收到本工具的结果，\
            都按结果里的 instruction 再次调用：轮到你发言时把发言写进 content。\
            主持人可以在任意一次签到时把 end_meeting 设为 true 结束会议。"
            .to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "meeting_id": { "type": "string", "description": "会议 id（会议邀请里给出）" },
                "content": { "type": "string", "description": "轮到你发言时的发言内容；未轮到时留空" },
                "end_meeting": { "type": "boolean", "description": "仅主持人有效：结束会议" }
            },
            "required": ["meeting_id"]
        }),
    });

    if agent.role == AgentRole::Main {
        tools.push(MCPTool {
            server_id: "workspace".to_string(),
            server_name: "workspace".to_string(),
            name: "workspace_create_agent".to_string(),
            description: "提议创建一个新的子 Agent 来协助完成任务。这个提议会先展示给用户确认，用户同意后才会真正创建，不会自动生效。"
                .to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "新 Agent 的名字" },
                    "provider": { "type": "string", "description": "openai / anthropic / google 等" },
                    "model": { "type": "string", "description": "模型名称" },
                    "system_prompt": { "type": "string", "description": "这个新 Agent 的职责说明/系统提示词" },
                    "max_tool_rounds": { "type": "integer", "description": "该 Agent 单次唤醒最多可执行的工具调用轮数，不填默认 20；需要大量抓取/查询的任务可适当调高" }
                },
                "required": ["name", "provider", "model", "system_prompt"]
            }),
        });
        for (name, verb) in [("workspace_approve_sleep", "批准"), ("workspace_reject_sleep", "拒绝")] {
            tools.push(MCPTool {
                server_id: "workspace".to_string(),
                server_name: "workspace".to_string(),
                name: name.to_string(),
                description: format!(
                    "{}一个子 Agent 的休眠申请。request_id 填该子 Agent 申请休眠时系统消息里给出的请求 id。",
                    verb
                ),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": { "request_id": { "type": "string", "description": "休眠请求的 id" } },
                    "required": ["request_id"]
                }),
            });
        }
        for (name, verb) in [("workspace_approve_more_rounds", "批准"), ("workspace_reject_more_rounds", "拒绝")] {
            tools.push(MCPTool {
                server_id: "workspace".to_string(),
                server_name: "workspace".to_string(),
                name: name.to_string(),
                description: format!(
                    "{}一个子 Agent 追加工具调用轮数的申请。request_id 填该子 Agent 申请时系统消息里给出的请求 id。\
                     批准前评估它的理由是否充分、追加量是否合理（会产生额外的 API 消耗）。",
                    verb
                ),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": { "request_id": { "type": "string", "description": "轮数申请的 id" } },
                    "required": ["request_id"]
                }),
            });
        }
    } else {
        tools.push(MCPTool {
            server_id: "workspace".to_string(),
            server_name: "workspace".to_string(),
            name: "workspace_request_more_rounds".to_string(),
            description: "当本次唤醒的工具调用轮数配额不足以完成当前任务时，向主 Agent 申请追加轮数。\
                需说明理由；获批后追加的轮数只对本次唤醒有效。不要滥用——申请会打断你的工作等待审批，\
                且可能被拒绝。"
                .to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "rounds": { "type": "integer", "description": "申请追加的工具调用轮数（1-50）" },
                    "reason": { "type": "string", "description": "为什么需要追加，以及大概要用来做什么" }
                },
                "required": ["rounds", "reason"]
            }),
        });
        tools.push(MCPTool {
            server_id: "workspace".to_string(),
            server_name: "workspace".to_string(),
            name: "workspace_sleep".to_string(),
            description: "在当前任务阶段没有更多事情可做时，申请进入休眠状态（默认需要主 Agent 批准，用户也可以直接代为批准/拒绝）。\
                之后如果有新消息发给你，会自动把你叫醒。"
                .to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": { "reason": { "type": "string", "description": "申请休眠的原因，比如已完成的工作内容" } }
            }),
        });
    }

    let mut rules = Vec::new();
    if agent.file_access_mode != "none" {
        if let Some(root) = &workspace.working_directory {
            rules.push(FileAccessRule { root: PathBuf::from(root), write: agent.role == AgentRole::Main && agent.file_access_mode == "write" });
        }
        if let Some(private) = &agent.private_working_directory {
            rules.push(FileAccessRule { root: PathBuf::from(private), write: true });
        }
    }
    tools.extend(file_tools::tool_defs(&rules));
    tools
}

/// 执行模型发起的一次工具调用，始终返回一个 JSON 值（出错时变成
/// `{"error": ...}` 而不是往外传播异常），因为这个结果会直接原样喂回给
/// 模型，作为这次工具调用的输出。
pub(crate) async fn dispatch_tool_call(
    app_handle: &AppHandle,
    workspace: &Workspace,
    agent: &WorkspaceAgent,
    call: &PendingToolCall,
    cancel: &CancellationToken,
    // 产出这次工具调用的那一轮推理的思考：Agent 用 workspace_message 工具发的
    // 消息要带上它，否则这条消息在历史里就没有思考可回传
    round_thinking: &TurnThinking,
) -> serde_json::Value {
    if call.name.starts_with("memory_") {
        return crate::memory::execute(app_handle,&crate::memory::Context::agent(&workspace.id,&agent.id),&call.name,&call.arguments).await;
    }
    if call.name.starts_with("baiyu_file_") {
        let mut rules = Vec::new();
        if agent.file_access_mode != "none" {
            if let Some(root) = &workspace.working_directory {
                rules.push(FileAccessRule { root: PathBuf::from(root), write: agent.role == AgentRole::Main && agent.file_access_mode == "write" });
            }
            if let Some(private) = &agent.private_working_directory { rules.push(FileAccessRule { root: PathBuf::from(private), write: true }); }
        }
        let result = file_tools::execute(&rules, &call.name, &call.arguments);
        let content = if result.get("error").is_some() {
            format!("{} 文件操作失败：{}", agent.name, result.get("error").and_then(|v| v.as_str()).unwrap_or("未知错误"))
        } else {
            let target = result.get("path").or_else(|| result.get("to")).or_else(|| result.get("original"))
                .and_then(|v| v.as_str()).unwrap_or("授权目录中的文件");
            let action = match call.name.as_str() {
                "baiyu_file_read" => "读取了",
                "baiyu_file_write" | "baiyu_file_edit" => "修改了",
                "baiyu_file_move" => "移动了",
                "baiyu_file_delete" => "移入回收目录：",
                "baiyu_file_create_directory" => "创建了目录：",
                "baiyu_file_search" => "搜索了",
                _ => "查看了",
            };
            format!("{} {} {}", agent.name, action, target)
        };
        insert_workspace_log(app_handle, &workspace.id, Some(agent.id.clone()), "file_operation", content).await;
        return result;
    }
    match call.name.as_str() {
        "workspace_message" => {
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
        "workspace_agent_list" => {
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
        "workspace_create_agent" => {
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
        "workspace_sleep" => {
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
        "workspace_approve_sleep" | "workspace_reject_sleep" => {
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
        "workspace_request_more_rounds" => {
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
        "workspace_approve_more_rounds" | "workspace_reject_more_rounds" => {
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
        "workspace_asks" => {
            let question = call.arguments.get("question").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if question.trim().is_empty() {
                return serde_json::json!({ "error": "question 不能为空" });
            }
            set_agent_status(app_handle, &agent.id, AgentStatus::WaitingAnswer).await;
            let answer = request_user_answer(app_handle, &workspace.id, agent, &question, cancel).await;
            set_agent_status(app_handle, &agent.id, AgentStatus::Running).await;
            serde_json::json!({ "answer": answer })
        }
        "workspace_scratchpad" => {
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
        "workspace_task_list" => {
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
        "workspace_log" => {
            let content = call.arguments.get("content").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if content.trim().is_empty() {
                return serde_json::json!({ "error": "content 不能为空" });
            }
            insert_workspace_log(app_handle, &workspace.id, Some(agent.id.clone()), "agent_note", content).await;
            serde_json::json!({ "status": "logged" })
        }
        "workspace_schedule" => {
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
        "workspace_meeting" => {
            let topic = call.arguments.get("topic").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if topic.is_empty() {
                return serde_json::json!({ "error": "topic 不能为空" });
            }
            let opening = call.arguments.get("content").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if opening.is_empty() {
                return serde_json::json!({ "error": "content（开场发言）不能为空" });
            }
            let max_speeches = call
                .arguments
                .get("max_speeches")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32)
                .unwrap_or(meeting::DEFAULT_MAX_SPEECHES)
                .clamp(1, meeting::MAX_MAX_SPEECHES);

            let all_agents = list_agents_for_workspace(app_handle, &workspace.id).await;
            // 暂停中的 Agent 不拉进会议 -- 暂停是用户明确要求它别再干活，会议邀请
            // 不应该把它绕过去。
            let others: Vec<_> = all_agents.iter().filter(|a| a.id != agent.id && a.status != AgentStatus::Paused).collect();
            if others.is_empty() {
                return serde_json::json!({ "error": "工作组内没有其他可参会的 Agent（可能都已暂停），无法召开会议" });
            }

            let meeting_id = Uuid::new_v4().to_string();
            let (tx, event_rx) = mpsc::channel::<MeetingCheckIn>(64);
            {
                let meetings = app_handle.state::<MeetingsState>();
                let mut map = meetings.0.lock().unwrap();
                if map.contains_key(&workspace.id) {
                    return serde_json::json!({ "error": "本工作组已有一场会议正在进行，请等它结束后再发起" });
                }
                map.insert(workspace.id.clone(), MeetingHandle { meeting_id: meeting_id.clone(), tx: tx.clone() });
            }

            // 发言顺序：主持人在前，其余按创建顺序（list_agents 已按 created_at 排序）。
            let participants: Vec<(String, String)> = std::iter::once((agent.id.clone(), agent.name.clone()))
                .chain(others.iter().map(|a| (a.id.clone(), a.name.clone())))
                .collect();
            let order_display = participants.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>().join(" → ");
            // 记住入场前正在休眠的与会者：散会时它们会收到专门的指示——会上
            // 派了新活就先干完、没派就重新申请休眠。刻意不做"自动还原休眠"：
            // Sleeping 是需要主 Agent 批准的完工声明，系统代填会把会上刚派的
            // 新活揣着睡死。
            let sleeping_before: std::collections::HashSet<String> = others
                .iter()
                .filter(|a| a.status == AgentStatus::Sleeping)
                .map(|a| a.id.clone())
                .collect();

            for (id, _) in &participants {
                set_agent_status(app_handle, id, AgentStatus::Meeting).await;
            }
            insert_workspace_log(
                app_handle,
                &workspace.id,
                Some(agent.id.clone()),
                "meeting",
                format!(
                    "会议开始，议题：「{}」，主持人：{}，发言顺序：{}，发言上限 {} 条",
                    topic, agent.name, order_display, max_speeches
                ),
            )
            .await;

            for a in &others {
                send_workspace_message(
                    app_handle,
                    &workspace.id,
                    "system",
                    &a.id,
                    &format!(
                        "【会议邀请】「{}」发起了会议，议题：「{}」。请立即调用 workspace_meeting_checkin \
                         工具签到参会：meeting_id 填 \"{}\"，content 留空。签到后工具会挂起等待，轮到你\
                         发言或会议结束时才会返回结果（结果里会附上你错过的全部发言）；返回后按结果里的 \
                         instruction 继续。",
                        agent.name, topic, meeting_id
                    ),
                )
                .await;
            }

            let cfg = MeetingConfig {
                meeting_id: meeting_id.clone(),
                workspace_id: workspace.id.clone(),
                topic,
                initiator_id: agent.id.clone(),
                participants,
                max_speeches,
                sleeping_before,
            };
            let coordinator_app = app_handle.clone();
            tauri::async_runtime::spawn(async move {
                meeting::run_coordinator(coordinator_app, cfg, event_rx).await;
            });

            // 主持人自己的首次签到，开场发言随之入场。
            let (reply_tx, reply_rx) = oneshot::channel();
            if tx
                .send(MeetingCheckIn { agent_id: agent.id.clone(), content: Some(opening), end_meeting: false, reply: reply_tx })
                .await
                .is_err()
            {
                return serde_json::json!({ "error": "会议协调器启动失败" });
            }
            tokio::select! {
                _ = cancel.cancelled() => serde_json::json!({ "error": "工作组已被删除" }),
                result = reply_rx => match result {
                    Ok(v) => v,
                    Err(_) => serde_json::json!({ "error": "会议已终止" }),
                },
            }
        }
        "workspace_meeting_checkin" => {
            let meeting_id = match call.arguments.get("meeting_id").and_then(|v| v.as_str()).map(str::trim) {
                Some(id) if !id.is_empty() => id.to_string(),
                _ => return serde_json::json!({ "error": "缺少 meeting_id" }),
            };
            let tx = {
                let meetings = app_handle.state::<MeetingsState>();
                let map = meetings.0.lock().unwrap();
                match map.get(&workspace.id) {
                    Some(h) if h.meeting_id == meeting_id => h.tx.clone(),
                    Some(_) => return serde_json::json!({ "error": "meeting_id 不匹配，这场会议可能已经结束" }),
                    None => return serde_json::json!({ "error": "当前没有正在进行的会议" }),
                }
            };
            let content = call
                .arguments
                .get("content")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let end_meeting = call.arguments.get("end_meeting").and_then(|v| v.as_bool()).unwrap_or(false);
            let (reply_tx, reply_rx) = oneshot::channel();
            if tx
                .send(MeetingCheckIn { agent_id: agent.id.clone(), content, end_meeting, reply: reply_tx })
                .await
                .is_err()
            {
                return serde_json::json!({ "error": "会议已结束" });
            }
            tokio::select! {
                _ = cancel.cancelled() => serde_json::json!({ "error": "工作组已被删除" }),
                result = reply_rx => match result {
                    Ok(v) => v,
                    Err(_) => serde_json::json!({ "error": "会议已终止" }),
                },
            }
        }
        _ => {
            // 权限校验：只允许调用这个 Agent 的 mcp_server_ids 白名单里的服务器
            // 暴露出来的工具，外加 server_id "builtin" 的内置工具（网络搜索/
            // 网页抓取）——它不占用 mcp_server_ids 名额，因为不是外部服务器，
            // 设计上和聊天页一样开箱即用，不需要显式授权。以前这里直接传
            // server_id=None，call_mcp_tool 会在全部已启用服务器里搜同名工具
            // 再执行——只要提示注入诱导模型说出一个未授权服务器的工具名就能
            // 绕过 Agent 的工具授权范围，所以非内置工具仍必须命中白名单。
            let db_state = app_handle.state::<DbState>();
            let owning_tool = match get_all_mcp_tools(db_state.clone()).await {
                Ok(all_tools) => all_tools
                    .into_iter()
                    .find(|t| t.name == call.name && (t.server_id == "builtin" || agent.mcp_server_ids.contains(&t.server_id))),
                Err(e) => {
                    return serde_json::json!({ "error": format!("获取 MCP 工具列表失败: {}", e) });
                }
            };
            let Some(tool) = owning_tool else {
                return serde_json::json!({ "error": format!("工具 {} 不存在，或不在该 Agent 被授权使用的 MCP 服务器范围内", call.name) });
            };
            // 无人值守缺口的另一半：权限旁路堵死了不代表安全。但给每一次工具
            // 调用都要求批准会把"自主运行"变成"事事都要盯着"，反而没人真的
            // 会去审批——只挑名字/描述命中危险关键词（删除、写入、执行命令等）
            // 的工具走审批，其余照常自动放行；用户也可以直接关掉这个开关，
            // 全部自动放行（自担风险）。
            // 白名单内的工具对该 Agent 永久放行（审批卡片上勾选"记住选择"
            // 后写入，编辑表单可撤销），不再反复弹审批
            if agent.require_tool_approval
                && is_dangerous_tool(&tool.name, &tool.description)
                && !agent.tool_whitelist.contains(&call.name)
            {
                let approved = request_tool_approval(app_handle, &workspace.id, agent, &call.name, &call.arguments, cancel).await;
                if !approved {
                    return serde_json::json!({ "error": format!("用户未批准执行工具 {}", call.name) });
                }
            }
            match call_mcp_tool(db_state, Some(tool.server_id), call.name.clone(), call.arguments.clone()).await {
                Ok(v) => v,
                Err(e) => serde_json::json!({ "error": e.to_string() }),
            }
        }
    }
}
