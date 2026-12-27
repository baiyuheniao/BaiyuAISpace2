// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

// ============ 子模块 ============
//
// - defs: Agent 可用的 Workspace 工具定义（schema）
// - interact: 消息 / 提问 / 便签 / 任务 / 日志
// - agents: Agent 列表、创建、休眠与轮数申请
// - schedule: 定时任务
// - meetings: 圆桌会议
// - external: 外部 MCP / 内置工具调用（白名单 + 高风险审批门）

mod agents;
mod defs;
mod external;
mod interact;
mod meetings;
mod schedule;

pub(crate) use defs::workspace_tool_defs;

use agents::*;
use external::*;
use interact::*;
use meetings::*;
use schedule::*;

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
        "workspace_message" => tool_workspace_message(app_handle, workspace, agent, call, round_thinking).await,
        "workspace_agent_list" => tool_workspace_agent_list(app_handle, workspace, agent).await,
        "workspace_create_agent" => tool_workspace_create_agent(app_handle, workspace, agent, call, cancel).await,
        "workspace_sleep" => tool_workspace_sleep(app_handle, workspace, agent, call, cancel).await,
        "workspace_approve_sleep" | "workspace_reject_sleep" => tool_resolve_sleep_request(app_handle, agent, call).await,
        "workspace_request_more_rounds" => tool_workspace_request_more_rounds(app_handle, workspace, agent, call, cancel).await,
        "workspace_approve_more_rounds" | "workspace_reject_more_rounds" => tool_resolve_rounds_request(app_handle, agent, call).await,
        "workspace_asks" => tool_workspace_asks(app_handle, workspace, agent, call, cancel).await,
        "workspace_scratchpad" => tool_workspace_scratchpad(app_handle, agent, call).await,
        "workspace_task_list" => tool_workspace_task_list(app_handle, agent, call).await,
        "workspace_log" => tool_workspace_log(app_handle, workspace, agent, call).await,
        "workspace_schedule" => tool_workspace_schedule(app_handle, workspace, agent, call, cancel).await,
        "workspace_meeting" => tool_workspace_meeting(app_handle, workspace, agent, call, cancel).await,
        "workspace_meeting_checkin" => tool_workspace_meeting_checkin(app_handle, workspace, agent, call, cancel).await,
        _ => tool_external_mcp_call(app_handle, workspace, agent, call, cancel).await,
    }
}
