// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Agent 可用的 Workspace 工具定义（schema）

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
