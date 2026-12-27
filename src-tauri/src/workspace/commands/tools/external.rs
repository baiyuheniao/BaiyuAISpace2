// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 外部 MCP / 内置工具调用（含白名单校验与高风险审批门）

use super::*;

pub(super) async fn tool_external_mcp_call(app_handle: &AppHandle, workspace: &Workspace, agent: &WorkspaceAgent, call: &PendingToolCall, cancel: &CancellationToken) -> serde_json::Value {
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
