// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

/// `stream_message` 在每一次聊天轮次都会调用 `get_all_mcp_tools`（即使 MCP 总开关
/// 关闭也要调，因为手动激活的 Skill 仍然可以绑定某个服务器）——没有缓存的话，
/// 意味着每次发送 LLM 请求前都要对全部已启用服务器重新跑一遍 `tools/list`。
/// 对 stdio 类型服务器来说，这是每条消息都要新起一个子进程（比如 `npx ...`）再
/// 销毁，如果服务器启动慢或者短暂不可达，耗时可以从几百毫秒一路涨到
/// `MCP_STDIO_TIMEOUT`/`MCP_HTTP_TIMEOUT` 设的上限——直接拖慢 TTFT（首字节时间）。
/// 因此对成功的查询结果做短 TTL 缓存；失败的结果绝不缓存，这样出问题的服务器
/// 会持续暴露出来，而不是被悄悄掩盖掉。
pub(crate) static MCP_TOOLS_CACHE: Lazy<Mutex<HashMap<String, (Vec<MCPTool>, Instant)>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

pub(crate) const MCP_TOOLS_CACHE_TTL: Duration = Duration::from_secs(300);

pub(crate) const ALLOWED_MCP_COMMANDS: &[&str] = &[
    "npx", "npm", "node", "python", "python3", "pip", "uvx", "uv",
    "bun", "deno", "go", "cargo", "ruby", "perl", "php",
];

/// 把裸运行时（如 npx/python）"program not found" 这种启动失败，翻译成真正
/// 能告诉用户该装什么的提示，而不是原始的操作系统 `NotFound` 文本 —— stdio 类型
/// 的 MCP 服务器本质上就是"用这些参数运行这个运行时"，所以运行时缺失是迄今为止
/// 最常见的启动失败原因，对非开发者用户来说也是最难自己看懂的一种。
pub(crate) fn friendly_missing_runtime_message(command: &str) -> String {
    let cmd_name = Path::new(command)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(command);
    match cmd_name {
        "npx" | "npm" | "node" => "需要先安装 Node.js（https://nodejs.org/），安装后重启软件再试".to_string(),
        "uvx" | "uv" => "需要先安装 uv（https://docs.astral.sh/uv/），安装后重启软件再试".to_string(),
        "python" | "python3" | "pip" => "需要先安装 Python（https://www.python.org/downloads/），安装后重启软件再试".to_string(),
        "bun" => "需要先安装 Bun（https://bun.sh/），安装后重启软件再试".to_string(),
        "deno" => "需要先安装 Deno（https://deno.com/），安装后重启软件再试".to_string(),
        "go" => "需要先安装 Go（https://go.dev/dl/），安装后重启软件再试".to_string(),
        "cargo" => "需要先安装 Rust（https://rustup.rs/），安装后重启软件再试".to_string(),
        "ruby" => "需要先安装 Ruby（https://www.ruby-lang.org/），安装后重启软件再试".to_string(),
        _ => format!("系统未找到命令 \"{}\"，请确认已安装并加入系统 PATH", cmd_name),
    }
}

pub(crate) fn validate_mcp_command(command: &str, args: &[String]) -> Result<(), MCPError> {
    let cmd_path = Path::new(command);
    let cmd_name = cmd_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(command);

    if !ALLOWED_MCP_COMMANDS.contains(&cmd_name) {
        return Err(MCPError::LaunchError(format!(
            "Command '{}' is not allowed. Allowed commands: {:?}",
            cmd_name, ALLOWED_MCP_COMMANDS
        )));
    }

    let dangerous_patterns = ["--eval", "-e", "&&", "||", "|", ">", ">>", "<", "`", "$(", ";"];
    for arg in args {
        for pattern in dangerous_patterns {
            if arg.contains(pattern) {
                return Err(MCPError::LaunchError(format!(
                    "Argument '{}' contains dangerous pattern '{}'",
                    arg, pattern
                )));
            }
        }
    }

    Ok(())
}

/// 在 Windows 上把裸命令名（比如 "npx"）解析成一个可直接 spawn 的路径。
///
/// `std::process::Command::new` 是直接调用 `CreateProcessW`，*不会*像 shell
/// 那样做基于 PATHEXT 的扩展名搜索 —— 所以那些以 `.cmd`/`.bat` shim 形式安装的
/// 命令（npm 在 Windows 上安装 `npx`/`npm` 本身就是这种方式，不同于 `node`、
/// `cargo` 这类单文件 `.exe` 工具）即使明明在 PATH 里，也会因为 spawn 不到而
/// 报"program not found"。已直接验证过：`Command::new("npx")` 在 Windows 上
/// 会报 `NotFound`，而 `Command::new("node")` 则能正常工作。这里改为在 PATH 中
/// 搜索第一个匹配扩展名的文件，直接 spawn 那个具体文件。这个解析只用在真正
/// spawn 的那一刻 -- `validate_mcp_command` 仍然是拿原始的裸命令名去比对白名单。
#[cfg(target_os = "windows")]
pub(crate) fn resolve_windows_command(command: &str) -> String {
    let path = Path::new(command);
    // 已经带扩展名，或者本身就是带分隔符的路径：原样返回。
    if path.extension().is_some() || command.contains(['/', '\\']) {
        return command.to_string();
    }

    let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
    let dirs = std::env::var("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&dirs) {
        for ext in pathext.split(';') {
            let candidate = dir.join(format!("{command}{ext}"));
            if candidate.is_file() {
                return candidate.to_string_lossy().to_string();
            }
        }
    }
    command.to_string()
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn resolve_windows_command(command: &str) -> String {
    command.to_string()
}

/// MCP 协议规定任何请求之前必须先完成 initialize 握手，否则服务器有权拒绝。
/// 之前这里的 stdio 调用（tools/list 和 tools/call）都是进程一启动就直接发
/// 业务请求，完全跳过了握手——用自己写的 DingTalk.py 这类不校验顺序的服务器
/// 测试时看不出问题，但换成基于官方 MCP SDK 严格实现的服务器（比如 Python 版
/// mcp-server-git）就会直接收到 "-32602 Invalid request parameters"。
/// 这里补上握手：发 initialize、读它的响应、再发 notifications/initialized
/// 通知（无需等待响应），之后调用方才能发真正的业务请求。
pub(crate) async fn perform_mcp_handshake(
    stdin: &mut tokio::process::ChildStdin,
    lines: &mut tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
) -> Result<(), MCPError> {
    let init_request = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "BaiyuAISpace2", "version": env!("CARGO_PKG_VERSION") }
        },
        "id": Uuid::new_v4().to_string()
    });
    stdin
        .write_all((init_request.to_string() + "\n").as_bytes())
        .await
        .map_err(|e| { log::error!("MCP initialize 握手写入失败（详情：{}）", e); MCPError::CommunicationError("向 MCP 服务器发送握手请求失败".to_string()) })?;

    let init_response_line = tokio::time::timeout(MCP_STDIO_TIMEOUT, lines.next_line())
        .await
        .map_err(|_| MCPError::CommunicationError("MCP initialize handshake timeout".to_string()))?
        .map_err(|e| { log::error!("MCP 握手响应读取失败（详情：{}）", e); MCPError::CommunicationError("读取 MCP 服务器握手响应失败".to_string()) })?
        .ok_or_else(|| MCPError::CommunicationError("No initialize response from MCP server".to_string()))?;

    let init_response: JsonRpcResponse = serde_json::from_str(&init_response_line).map_err(MCPError::JsonError)?;
    if let Some(error) = init_response.error {
        return Err(MCPError::CommunicationError(format!(
            "MCP initialize error ({}): {}",
            error.code, error.message
        )));
    }

    // notifications/initialized 是单向通知，没有 id 字段，服务器不会回复
    let initialized_notification = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    });
    stdin
        .write_all((initialized_notification.to_string() + "\n").as_bytes())
        .await
        .map_err(|e| { log::error!("MCP initialized 通知写入失败（详情：{}）", e); MCPError::CommunicationError("向 MCP 服务器发送握手确认失败".to_string()) })?;

    Ok(())
}

pub(crate) fn parse_mcp_tools_from_result(result: &serde_json::Value, server: &MCPServer) -> Result<Vec<MCPTool>, MCPError> {
    // MCP 协议的 tools/list 响应形如 {"result":{"tools":[...]}}} —— 工具数组在
    // result.tools 字段下面，result 本身是一个对象而不是数组。之前直接对 result
    // 调用 as_array() 必定返回 None，导致每一个符合协议规范的服务器（包括全部
    // 推荐预设）解析 tools/list 时都会失败，这正是"测试连接"全部失败的根因。
    let array = result
        .get("tools")
        .and_then(|v| v.as_array())
        .ok_or_else(|| MCPError::CommunicationError("tools/list response missing tools array".to_string()))?;

    let mut tools = Vec::new();
    for item in array {
        let name = item["name"]
            .as_str()
            .ok_or_else(|| MCPError::CommunicationError("missing tool name".to_string()))?;
        let description = item["description"].as_str().unwrap_or("No description").to_string();
        // MCP 协议字段名是 camelCase 的 inputSchema，不是 input_schema
        let input_schema = item["inputSchema"].clone();

        tools.push(MCPTool {
            server_id: server.id.clone(),
            server_name: server.name.clone(),
            name: name.to_string(),
            description,
            input_schema,
        });
    }
    log::info!("Parsed {} tools from MCP server '{}'", tools.len(), server.name);
    Ok(tools)
}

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
    crate::commands::local_model::hide_console_window(&mut cmd);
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

pub(crate) async fn call_mcp_tools_http(server: &MCPServer) -> Result<Vec<MCPTool>, MCPError> {
    log::info!("Calling MCP tools/list via HTTP for server: {}", server.id);

    let url = server.url.as_ref().ok_or_else(|| MCPError::InvalidConfig("HTTP/SSE server requires URL".to_string()))?;

    let request = ToolCallRequest {
        jsonrpc: "2.0".to_string(),
        method: "tools/list".to_string(),
        params: ToolCallParams {
            name: String::new(),
            arguments: serde_json::json!({}),
        },
        id: Uuid::new_v4().to_string(),
    };

    let client = reqwest::Client::new();
    let mut req_builder = client.post(url).json(&request);
    if let Some(api_key) = &server.api_key {
        req_builder = req_builder.header("Authorization", format!("Bearer {}", api_key));
    }

    let response = tokio::time::timeout(
        MCP_HTTP_TIMEOUT,
        req_builder
            .header("Content-Type", "application/json")
            .send(),
    )
    .await
    .map_err(|_| MCPError::CommunicationError("HTTP request timeout".to_string()))?
    .map_err(MCPError::ReqwestError)?;

    if !response.status().is_success() {
        return Err(MCPError::CommunicationError(format!("HTTP error: {}", response.status())));
    }

    let resp_json = response
        .json::<JsonRpcResponse>()
        .await
        .map_err(|e| { log::error!("MCP 解析 HTTP 响应失败（详情：{}）", e); MCPError::CommunicationError("解析 MCP 服务器返回的数据失败，请确认服务器版本是否兼容".to_string()) })?;

    if let Some(error) = resp_json.error {
        return Err(MCPError::CommunicationError(format!("MCP error ({}): {}", error.code, error.message)));
    }

    let result = resp_json
        .result
        .ok_or_else(|| MCPError::CommunicationError("tools/list response missing result".to_string()))?;

    parse_mcp_tools_from_result(&result, server)
}

/// 获取所有已启用 MCP 服务器的全部可用工具
#[tauri::command]
pub async fn get_all_mcp_tools(state: tauri::State<'_, DbState>) -> Result<Vec<MCPTool>, MCPError> {
    log::info!("Fetching all available MCP tools");

    // 用作用域限定，确保下面并发拉取之前先释放数据库锁。
    let enabled_servers: Vec<_> = {
        let db = state.0.lock().await;
        let servers = db
            .get_mcp_servers()
            .map_err(|e| MCPError::CommunicationError(e.to_string()))?;
        servers.into_iter().filter(|s| s.enabled).collect()
    };

    // 并发拉取所有服务器，而不是一个个串行处理 -- 串行循环意味着 N 个服务器
    // 各自的最坏延迟会依次叠加，服务器一多耗时就会迅速累积。
    let fetches = enabled_servers.into_iter().map(|server| async move {
        if let Some((tools, cached_at)) = MCP_TOOLS_CACHE.lock().await.get(&server.id) {
            if cached_at.elapsed() < MCP_TOOLS_CACHE_TTL {
                return (server.id, Ok(tools.clone()));
            }
        }

        let result = match server.server_type {
            MCPServerType::Stdio => call_mcp_tools_stdio(&server).await,
            MCPServerType::HTTP | MCPServerType::SSE => call_mcp_tools_http(&server).await,
        };

        if let Ok(ref tools) = result {
            MCP_TOOLS_CACHE
                .lock()
                .await
                .insert(server.id.clone(), (tools.clone(), Instant::now()));
        }

        (server.id, result)
    });

    let mut all_tools = Vec::new();
    for (server_id, result) in futures::future::join_all(fetches).await {
        match result {
            Ok(tools) => all_tools.extend(tools),
            Err(e) => log::warn!("Failed to get tools from server {}: {}", server_id, e),
        }
    }

    // 内置工具（网页搜索、抓取网页）是随应用本体一起打包的 -- 不需要任何外部
    // 运行时/进程 -- 所以无论用户配置或安装了什么，这些工具永远可用。
    all_tools.extend(builtin_tool_defs());

    log::info!("Total MCP tools available: {}", all_tools.len());
    Ok(all_tools)
}

/// 调用一个 MCP 工具，完整支持 JSON-RPC 2.0
#[tauri::command]
pub async fn call_mcp_tool(
    state: tauri::State<'_, DbState>,
    server_id: Option<String>,
    tool_name: String,
    input: serde_json::Value,
) -> Result<serde_json::Value, MCPError> {
    call_mcp_tool_with_context(state, server_id, tool_name, input, BuiltinToolContext::default()).await
}

pub async fn call_mcp_tool_with_context(
    state: tauri::State<'_, DbState>, server_id: Option<String>, tool_name: String,
    input: serde_json::Value, context: BuiltinToolContext,
) -> Result<serde_json::Value, MCPError> {
    log::info!("MCP tool call requested: server_id={:?}, tool={} input={:?}", server_id, tool_name, input);

    // 优先处理内置的测试/演示工具
    if tool_name.starts_with("demo_") || tool_name.starts_with("test_") {
        let request_id = Uuid::new_v4().to_string();
        return handle_demo_tool_call(&tool_name, input, &request_id).await;
    }

    // 内置的网页搜索/抓取网页在数据库里没有对应的服务器行 --
    // 直接分发处理，而不是尝试（并且失败）去查一个不存在的行。
    if tool_name.starts_with("builtin__") {
        return execute_builtin_tool(&tool_name, input, context).await;
    }

    // 从数据库加载服务器配置
    let servers = {
        let db = state.0.lock().await;
        db.get_mcp_servers()
            .map_err(|e| MCPError::CommunicationError(e.to_string()))?
    };

    let target_server = if let Some(server_id) = server_id {
        servers
            .into_iter()
            .find(|s| s.id == server_id)
            .ok_or_else(|| MCPError::ServerNotFound(server_id.clone()))?
    } else {
        // 优先方案：找出提供了所请求工具的那个已启用服务器
        let mut found = None;
        for server in servers.into_iter().filter(|s| s.enabled) {
            match get_mcp_tools(state.clone(), server.id.clone()).await {
                Ok(tools) => {
                    if tools.iter().any(|t| t.name == tool_name) {
                        found = Some(server);
                        break;
                    }
                }
                Err(err) => {
                    log::warn!("Failed to list tools for server {}: {}", server.id, err);
                }
            }
        }
        found.ok_or_else(|| MCPError::ServerNotFound(tool_name.clone()))?
    };

    let result = match target_server.server_type {
        MCPServerType::Stdio => call_mcp_tool_stdio(&target_server, &tool_name, input).await,
        MCPServerType::HTTP | MCPServerType::SSE => call_mcp_tool_http(&target_server, &tool_name, input).await,
    };

    match result {
        Ok(v) => Ok(v),
        Err(err) => Err(MCPError::CommunicationError(format!("工具 \"{}\" 调用失败：{}", tool_name, err))),
    }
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
    crate::commands::local_model::hide_console_window(&mut cmd);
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

/// 通过 HTTP/SSE 调用 MCP 工具
#[allow(dead_code)]
pub(crate) async fn call_mcp_tool_http(
    server: &MCPServer,
    tool_name: &str,
    input: serde_json::Value,
) -> Result<serde_json::Value, MCPError> {
    log::info!("Calling MCP tool via HTTP: {}", tool_name);

    let url = server.url.as_ref().ok_or_else(|| {
        MCPError::InvalidConfig("HTTP server requires URL".to_string())
    })?;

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

    // 创建 HTTP 客户端
    let client = reqwest::Client::new();
    let mut req_builder = client.post(url);

    // 如果提供了 API 密钥，加上认证头
    if let Some(api_key) = &server.api_key {
        req_builder = req_builder.header("Authorization", format!("Bearer {}", api_key));
    }

    // 带超时地发送请求
    let response = tokio::time::timeout(
        MCP_HTTP_TIMEOUT,
        req_builder
            .header("Content-Type", "application/json")
            .json(&request)
            .send(),
    )
    .await
    .map_err(|_| MCPError::CommunicationError("HTTP request timeout".to_string()))?
    .map_err(|e| MCPError::CommunicationError(format!("HTTP request failed: {}", e)))?;

    if !response.status().is_success() {
        return Err(MCPError::CommunicationError(format!(
            "HTTP error: {}",
            response.status()
        )));
    }

    // 解析 JSON-RPC 响应
    let resp_json = response
        .json::<JsonRpcResponse>()
        .await
        .map_err(|e| { log::error!("MCP 解析 HTTP 响应失败（详情：{}）", e); MCPError::CommunicationError("解析 MCP 服务器返回的数据失败，请确认服务器版本是否兼容".to_string()) })?;

    if let Some(error) = resp_json.error {
        return Err(MCPError::CommunicationError(format!(
            "MCP error ({}): {}",
            error.code, error.message
        )));
    }

    Ok(resp_json
        .result
        .unwrap_or(serde_json::json!({"status": "success"})))
}
