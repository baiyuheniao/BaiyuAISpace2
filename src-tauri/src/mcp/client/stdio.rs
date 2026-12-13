// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! stdio ? MCP ???????????????????

use super::*;

pub(crate) async fn call_mcp_tools_stdio(server: &MCPServer) -> Result<Vec<MCPTool>, MCPError> {
    log::info!("Calling MCP tools/list via stdio for server: {}", server.id);

    let request = ToolCallRequest {
        jsonrpc: "2.0".to_string(),
        method: "tools/list".to_string(),
        params: ToolCallParams {
            name: String::new(),
            arguments: serde_json::json!({}),
        },
        id: Uuid::new_v4().to_string(),
    };

    let request_json = serde_json::to_string(&request).map_err(MCPError::JsonError)?;

    validate_mcp_command(&server.command, &server.args)?;

    let mut cmd = Command::new(resolve_windows_command(&server.command));
    cmd.args(&server.args)
        .stdout(Stdio::piped())
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .envs(&server.env);
    crate::util::hide_console_window(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            MCPError::LaunchError(friendly_missing_runtime_message(&server.command))
        } else {
            MCPError::LaunchError(e.to_string())
        }
    })?;

    // 在后台任务里读 stderr，防止管道被写满而阻塞
    let stderr = child.stderr.take().ok_or_else(|| MCPError::CommunicationError("Failed to open stderr".to_string()))?;
    tokio::spawn(async move {
        let mut lines = tokio::io::BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            log::debug!("[MCP stderr] {}", line);
        }
    });

    let mut stdin = child.stdin.take().ok_or_else(|| MCPError::CommunicationError("Failed to open stdin".to_string()))?;
    let stdout = child.stdout.take().ok_or_else(|| MCPError::CommunicationError("Failed to open stdout".to_string()))?;
    let mut lines = tokio::io::BufReader::new(stdout).lines();

    perform_mcp_handshake(&mut stdin, &mut lines).await?;

    stdin
        .write_all((request_json + "\n").as_bytes())
        .await
        .map_err(|e| { log::error!("MCP 写入 stdin 失败（详情：{}）", e); MCPError::CommunicationError("向 MCP 服务器发送请求失败".to_string()) })?;

    let response_line = tokio::time::timeout(MCP_STDIO_TIMEOUT, lines.next_line())
        .await
        .map_err(|_| MCPError::CommunicationError("Tool list timeout".to_string()))?
        .map_err(|e| { log::error!("MCP 读取响应失败（详情：{}）", e); MCPError::CommunicationError("读取 MCP 服务器响应失败，请确认服务器是否正常运行".to_string()) })?
        .ok_or_else(|| MCPError::CommunicationError("No response from MCP server".to_string()))?;

    let response: JsonRpcResponse = serde_json::from_str(&response_line).map_err(MCPError::JsonError)?;

    // 确保子进程被终止
    let _ = child.kill().await;
    let _ = child.wait().await;

    if let Some(error) = response.error {
        return Err(MCPError::CommunicationError(format!("MCP error ({}): {}", error.code, error.message)));
    }

    let result = response
        .result
        .ok_or_else(|| MCPError::CommunicationError("tools/list response missing result".to_string()))?;

    parse_mcp_tools_from_result(&result, server)
}

/// 通过 Stdio 调用 MCP 工具（JSON-RPC 通过 stdin/stdout 传输）
#[allow(dead_code)]
pub(crate) async fn call_mcp_tool_stdio(
    server: &MCPServer,
    tool_name: &str,
    input: serde_json::Value,
) -> Result<serde_json::Value, MCPError> {
    log::info!("Calling MCP tool via stdio: {}", tool_name);

    // 构建 JSON-RPC 请求
    let request = ToolCallRequest {
        jsonrpc: "2.0".to_string(),
        method: "tools/call".to_string(),
        params: ToolCallParams {
            name: tool_name.to_string(),
            arguments: input,
        },
        id: Uuid::new_v4().to_string(),
    };

    let request_json = serde_json::to_string(&request)
        .map_err(|e| MCPError::JsonError(e))?;

    log::debug!("MCP Request: {}", request_json);

    validate_mcp_command(&server.command, &server.args)?;

    // 启动服务器进程
    let mut cmd = Command::new(resolve_windows_command(&server.command));
    cmd.args(&server.args)
        .stdout(Stdio::piped())
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .envs(&server.env);
    crate::util::hide_console_window(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            MCPError::LaunchError(friendly_missing_runtime_message(&server.command))
        } else {
            MCPError::LaunchError(e.to_string())
        }
    })?;

    // 在后台任务里读 stderr，防止管道被写满而阻塞
    let stderr = child.stderr.take().ok_or_else(|| {
        MCPError::CommunicationError("Failed to open stderr".to_string())
    })?;
    tokio::spawn(async move {
        let mut lines = tokio::io::BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            log::debug!("[MCP stderr] {}", line);
        }
    });

    let mut stdin = child.stdin.take().ok_or_else(|| {
        MCPError::CommunicationError("Failed to open stdin".to_string())
    })?;

    // 带超时地从 stdout 读取响应
    let stdout = child.stdout.take().ok_or_else(|| {
        MCPError::CommunicationError("Failed to open stdout".to_string())
    })?;

    let mut lines = tokio::io::BufReader::new(stdout).lines();

    perform_mcp_handshake(&mut stdin, &mut lines).await?;

    // 把请求写入 stdin
    stdin
        .write_all((request_json + "\n").as_bytes())
        .await
        .map_err(|e| { log::error!("MCP 写入 stdin 失败（详情：{}）", e); MCPError::CommunicationError("向 MCP 服务器发送请求失败".to_string()) })?;

    // 读取第一行（应该就是 JSON 响应）
    let response_line = tokio::time::timeout(MCP_TOOL_CALL_TIMEOUT, lines.next_line())
        .await
        .map_err(|_| MCPError::CommunicationError("Tool execution timeout".to_string()))?
        .map_err(|e| { log::error!("MCP 读取响应失败（详情：{}）", e); MCPError::CommunicationError("读取 MCP 服务器响应失败，请确认服务器是否正常运行".to_string()) })?
        .ok_or_else(|| MCPError::CommunicationError("No response from MCP server".to_string()))?;

    log::debug!("MCP Response: {}", response_line);

    // 解析 JSON-RPC 响应
    let response: JsonRpcResponse = serde_json::from_str(&response_line)
        .map_err(|e| MCPError::JsonError(e))?;

    // 确保子进程被终止
    let _ = child.kill().await;
    let _ = child.wait().await;

    if let Some(error) = response.error {
        return Err(MCPError::CommunicationError(format!(
            "MCP error ({}): {}",
            error.code, error.message
        )));
    }

    Ok(response
        .result
        .unwrap_or(serde_json::json!({"status": "success"})))
}
