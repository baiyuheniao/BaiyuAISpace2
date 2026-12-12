// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

/// 创建或更新 MCP 服务器配置
#[tauri::command]
pub async fn create_mcp_server(
    state: tauri::State<'_, DbState>,
    server: MCPServer,
) -> Result<MCPServer, MCPError> {
    // 校验配置
    match server.server_type {
        MCPServerType::Stdio => {
            if server.command.is_empty() {
                return Err(MCPError::InvalidConfig(
                    "stdio server requires command".to_string(),
                ));
            }
        }
        MCPServerType::SSE | MCPServerType::HTTP => {
            if server.url.is_none() || server.url.as_ref().unwrap().is_empty() {
                return Err(MCPError::InvalidConfig(
                    "HTTP/SSE 类型的服务器必须填写 URL".to_string(),
                ));
            }
        }
    }

    // 未提供 ID 时自动生成
    let mut config = server;
    if config.id.is_empty() {
        config.id = Uuid::new_v4().to_string();
    }
    config.created_at = chrono::Utc::now().timestamp_millis();
    config.updated_at = chrono::Utc::now().timestamp_millis();

    // 保存到数据库
    let db = state.0.lock().await;
    db.save_mcp_server(&config)
        .map_err(|e| { log::error!("保存 MCP 服务器配置失败（详情：{}）", e); MCPError::CommunicationError("保存 MCP 服务器配置失败，请重试".to_string()) })?;
    drop(db);

    // 服务器的 command/args/url 刚刚可能发生了变化 -- 清掉对应的工具列表缓存，
    // 让下一次查询重新发现，而不是继续返回过期数据。
    MCP_TOOLS_CACHE.lock().await.remove(&config.id);

    log::info!(
        "MCP server configured: {} (type: {}) [ID: {}]",
        config.name,
        match config.server_type {
            MCPServerType::Stdio => "stdio",
            MCPServerType::SSE => "sse",
            MCPServerType::HTTP => "http",
        },
        config.id
    );

    Ok(config)
}

/// 获取 MCP 服务器列表
#[tauri::command]
pub async fn list_mcp_servers(state: tauri::State<'_, DbState>) -> Result<Vec<MCPServer>, MCPError> {
    let db = state.0.lock().await;
    let servers = db
        .get_mcp_servers()
        .map_err(|e| MCPError::CommunicationError(e.to_string()))?;
    log::info!("Retrieved {} MCP servers", servers.len());
    Ok(servers)
}

/// 删除 MCP 服务器配置
#[tauri::command]
pub async fn delete_mcp_server(
    state: tauri::State<'_, DbState>,
    server_id: String
) -> Result<(), MCPError> {
    let db = state.0.lock().await;
    db.delete_mcp_server(&server_id)
        .map_err(|e| MCPError::CommunicationError(e.to_string()))?;
    drop(db);
    MCP_TOOLS_CACHE.lock().await.remove(&server_id);
    log::info!("MCP server deleted: {}", server_id);
    Ok(())
}

/// 获取某个 MCP 服务器可用的工具（发起一次 tools/list 调用）
#[tauri::command]
pub async fn get_mcp_tools(
    state: tauri::State<'_, DbState>,
    server_id: String
) -> Result<Vec<MCPTool>, MCPError> {
    log::info!("Fetching tools from MCP server: {}", server_id);

    // 从数据库加载服务器配置
    let db = state.0.lock().await;
    let servers = db
        .get_mcp_servers()
        .map_err(|e| MCPError::CommunicationError(e.to_string()))?;
    let server = servers.into_iter().find(|s| s.id == server_id)
        .ok_or_else(|| MCPError::ServerNotFound(server_id.clone()))?;

    let tools = match server.server_type {
        MCPServerType::Stdio => call_mcp_tools_stdio(&server).await?,
        MCPServerType::HTTP | MCPServerType::SSE => call_mcp_tools_http(&server).await?,
    };

    Ok(tools)
}

/// 测试 MCP 服务器连接
#[tauri::command]
pub async fn test_mcp_connection(
    server_type: String,
    command: Option<String>,
    args: Option<Vec<String>>,
    url: Option<String>,
) -> Result<MCPConnectionTestResult, MCPError> {
    match server_type.as_str() {
        "stdio" => {
            if let Some(cmd) = command {
                let executable = cmd.trim();
                if executable.is_empty() {
                    return Err(MCPError::InvalidConfig("stdio requires a non-empty command".to_string()));
                }
                let args = args.unwrap_or_default();

                // 校验是否在命令白名单内，以及是否包含危险模式
                validate_mcp_command(executable, &args)?;

                // stdio 类型的 MCP 服务器是一个长期运行、不会自己退出的进程，
                // 所以像 `.output()` 那样等它终止会永远卡住。这里改为像
                // `call_mcp_tools_stdio` 一样，发一次真实的 tools/list
                // JSON-RPC 请求来探测。
                //
                // `command`/`args` 这里特意保留为两个独立字段 -- 与
                // `call_mcp_tools_stdio` 启动真实已保存服务器的方式完全一致
                // （`Command::new(&server.command).args(&server.args)`，不经过
                // shell 解析）-- 这样这里测试通过，就意味着真正启动时行为一致。
                let probe_server = MCPServer {
                    id: String::new(),
                    name: String::new(),
                    description: String::new(),
                    server_type: MCPServerType::Stdio,
                    command: executable.to_string(),
                    args,
                    env: HashMap::new(),
                    port: None,
                    url: None,
                    api_key: None,
                    enabled: true,
                    created_at: 0,
                    updated_at: 0,
                };

                match call_mcp_tools_stdio(&probe_server).await {
                    Ok(tools) => {
                        log::info!("MCP test connection succeeded for '{} {}': {} tools", executable, probe_server.args.join(" "), tools.len());
                        Ok(MCPConnectionTestResult { success: true, error: None })
                    }
                    Err(e) => {
                        log::warn!("MCP test connection failed for '{} {}': {}", executable, probe_server.args.join(" "), e);
                        Ok(MCPConnectionTestResult { success: false, error: Some(e.to_string()) })
                    }
                }
            } else {
                Err(MCPError::InvalidConfig("stdio requires command".to_string()))
            }
        }
        "sse" | "http" => {
            if let Some(url) = url {
                // 尝试向服务器发起 HTTP 请求
                match reqwest::Client::new().get(&url).send().await {
                    Ok(resp) => {
                        log::info!("MCP test connection to '{}' returned status {}", url, resp.status());
                        let status = resp.status();
                        if status.is_success() {
                            Ok(MCPConnectionTestResult { success: true, error: None })
                        } else {
                            Ok(MCPConnectionTestResult { success: false, error: Some(format!("HTTP {}", status)) })
                        }
                    }
                    Err(e) => {
                        log::warn!("MCP test connection failed for '{}': {}", url, e);
                        Ok(MCPConnectionTestResult { success: false, error: Some(e.to_string()) })
                    }
                }
            } else {
                Err(MCPError::InvalidConfig("HTTP/SSE requires URL".to_string()))
            }
        }
        _ => Err(MCPError::InvalidConfig("Invalid server type".to_string())),
    }
}
