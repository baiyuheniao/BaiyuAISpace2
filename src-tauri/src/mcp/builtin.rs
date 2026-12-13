// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

pub(crate) const TERMINAL_COMMAND_TIMEOUT: Duration = Duration::from_secs(120);
pub(crate) const TERMINAL_OUTPUT_LIMIT: usize = 64 * 1024;

#[derive(Clone, Default)]
pub struct BuiltinToolContext {
    pub app_handle: Option<AppHandle>,
    pub session_id: Option<String>,
    pub working_directory: Option<String>,
    pub terminal_shell: String,
}

pub(crate) static BUILTIN_FETCH_ALLOW_LOCAL_NETWORK: AtomicBool = AtomicBool::new(false);

#[tauri::command]
pub fn set_builtin_fetch_allow_local_network(enabled: bool) {
    BUILTIN_FETCH_ALLOW_LOCAL_NETWORK.store(enabled, Ordering::Relaxed);
}

pub(crate) fn is_local_or_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

pub(crate) async fn is_local_or_private_fetch_target(url: &str) -> Result<bool, MCPError> {
    let parsed = reqwest::Url::parse(url)
        .map_err(|_| MCPError::InvalidConfig("网页地址无效".to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(MCPError::InvalidConfig("网页抓取仅支持 HTTP 或 HTTPS 地址".to_string()));
    }
    let host = parsed.host_str().ok_or_else(|| MCPError::InvalidConfig("网页地址缺少主机名".to_string()))?.to_string();
    if host.eq_ignore_ascii_case("localhost") || host.ends_with(".localhost") {
        return Ok(true);
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(is_local_or_private_ip(ip));
    }
    let port = parsed.port_or_known_default().unwrap_or(80);
    let resolved = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|_| MCPError::CommunicationError("无法解析网页地址的主机名".to_string()))?;
    let resolves_to_private_address = resolved
        .into_iter()
        .any(|address| is_local_or_private_ip(address.ip()));
    Ok(resolves_to_private_address)
}

/// 处理演示/测试用工具调用（供开发/测试使用）
pub(crate) async fn handle_demo_tool_call(
    tool_name: &str,
    input: serde_json::Value,
    request_id: &str,
) -> Result<serde_json::Value, MCPError> {
    log::info!("Executing demo tool: {}", tool_name);

    let response = match tool_name {
        "demo_echo" => {
            // 原样回显输入内容
            serde_json::json!({
                "success": true,
                "tool_name": tool_name,
                "echo": input,
                "timestamp": chrono::Local::now().to_rfc3339()
            })
        }
        "demo_calculator" => {
            // 简单的计算器演示
            if let Some(obj) = input.as_object() {
                let a = obj.get("a").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let b = obj.get("b").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let op = obj
                    .get("operation")
                    .and_then(|v| v.as_str())
                    .unwrap_or("add");

                let result = match op {
                    "add" => a + b,
                    "subtract" => a - b,
                    "multiply" => a * b,
                    "divide" if b != 0.0 => a / b,
                    _ => 0.0,
                };

                serde_json::json!({
                    "success": true,
                    "tool_name": tool_name,
                    "operation": op,
                    "operands": {"a": a, "b": b},
                    "result": result,
                    "timestamp": chrono::Local::now().to_rfc3339()
                })
            } else {
                serde_json::json!({
                    "success": false,
                    "error": "Invalid input format for calculator"
                })
            }
        }
        "test_connection" => {
            // 测试连通性
            serde_json::json!({
                "success": true,
                "tool_name": tool_name,
                "status": "MCP service is responsive",
                "request_id": request_id,
                "timestamp": chrono::Local::now().to_rfc3339()
            })
        }
        _ => {
            serde_json::json!({
                "success": false,
                "error": format!("Unknown demo tool: {}", tool_name)
            })
        }
    };

    Ok(response)
}

/// 应用本体直接内置的工具定义（网页搜索、抓取网页）-- 这些工具通过 `reqwest`
/// 在进程内直接运行，不是外部的 stdio/HTTP MCP 服务器，所以不需要 `MCPServer`
/// 数据库行，也不受用户机器上安装了什么的影响。`server_id: "builtin"` 就是
/// `execute_tool_calls`（llm.rs）和 `call_mcp_tool` 用来识别它们的标记。
pub(crate) fn builtin_tool_defs() -> Vec<MCPTool> {
    vec![
        MCPTool {
            server_id: "builtin".to_string(),
            server_name: "内置工具".to_string(),
            name: "builtin__web_search".to_string(),
            description: "通过 DuckDuckGo 搜索网页，返回标题/链接/摘要列表，用于获取实时信息。内置能力，无需安装任何依赖。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "搜索关键词" },
                    "max_results": { "type": "integer", "description": "返回结果条数，默认 5，最多 10" }
                },
                "required": ["query"]
            }),
        },
        MCPTool {
            server_id: "builtin".to_string(),
            server_name: "内置工具".to_string(),
            name: "builtin__fetch_url".to_string(),
            description: "抓取指定网页并提取正文文本。内置能力，无需安装任何依赖。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "要抓取的网页 URL" }
                },
                "required": ["url"]
            }),
        },
        builtin_tool("builtin__run_terminal", "终端执行", "在当前聊天已设置的工作目录中执行一条终端命令。每次执行前都必须获得用户确认；不能指定其他工作目录。", serde_json::json!({"command":{"type":"string","description":"要执行的单条命令"}}), vec!["command"]),
        builtin_tool("builtin__ask_user", "向用户提问", "向用户提一个需要继续任务的问题，并等待其回答。可提供不超过五个备选项。", serde_json::json!({"question":{"type":"string","description":"要向用户提出的问题"},"options":{"type":"array","items":{"type":"string"},"description":"可选的简短备选项，最多五个"}}), vec!["question"]),
    ]
}

pub(crate) fn builtin_tool(name: &str, _title: &str, description: &str, properties: serde_json::Value, required: Vec<&str>) -> MCPTool {
    MCPTool { server_id: "builtin".to_string(), server_name: "内置工具".to_string(), name: name.to_string(), description: description.to_string(), input_schema: serde_json::json!({"type":"object", "properties":properties, "required":required}) }
}

pub(crate) const BUILTIN_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

pub(crate) const BUILTIN_FETCH_TEXT_LIMIT: usize = 15_000;

/// 直接执行某个内置工具 -- 不起子进程，不走外部 MCP 传输协议，
/// 就是进程内一次普通的 HTTP 调用。
pub(crate) async fn execute_builtin_tool(tool_name: &str, input: serde_json::Value, context: BuiltinToolContext) -> Result<serde_json::Value, MCPError> {
    match tool_name {
        "builtin__web_search" => builtin_web_search(input).await,
        "builtin__fetch_url" => builtin_fetch_url(input).await,
        "builtin__run_terminal" => builtin_run_terminal(input, context).await,
        "builtin__ask_user" => builtin_ask_user(input, context).await,
        _ => Err(MCPError::CommunicationError(format!("Unknown builtin tool: {}", tool_name))),
    }
}

pub(crate) fn chat_context(context: &BuiltinToolContext) -> Result<(AppHandle, String), MCPError> {
    Ok((context.app_handle.clone().ok_or_else(|| MCPError::InvalidConfig("该工具只能在聊天回复中调用".to_string()))?, context.session_id.clone().ok_or_else(|| MCPError::InvalidConfig("缺少聊天会话上下文".to_string()))?))
}

pub(crate) async fn builtin_ask_user(input: serde_json::Value, context: BuiltinToolContext) -> Result<serde_json::Value, MCPError> {
    let question = input.get("question").and_then(|v| v.as_str()).unwrap_or("").trim();
    if question.is_empty() { return Err(MCPError::InvalidConfig("提问内容不能为空".to_string())); }
    let options = input.get("options").and_then(|v| v.as_array()).map(|items| items.iter().filter_map(|value| value.as_str()).map(str::trim).filter(|value| !value.is_empty()).take(5).map(str::to_string).collect::<Vec<_>>()).unwrap_or_default();
    let (app_handle, session_id) = chat_context(&context)?;
    let question_id = Uuid::new_v4().to_string(); let (sender, receiver) = oneshot::channel();
    app_handle.state::<PendingChatQuestions>().0.lock().await.insert(question_id.clone(), sender);
    let _ = app_handle.emit("chat://question", serde_json::json!({"questionId":question_id,"sessionId":session_id,"question":question,"options":options}));
    match tokio::time::timeout(USER_INTERACTION_TIMEOUT, receiver).await {
        Ok(Ok(answer)) if !answer.trim().is_empty() => Ok(serde_json::json!({"answer":answer})),
        Ok(Ok(_)) => Ok(serde_json::json!({"answer":"（用户未填写回答）"})),
        Ok(Err(_)) => Ok(serde_json::json!({"answer":"（用户没有回答）"})),
        Err(_) => { app_handle.state::<PendingChatQuestions>().0.lock().await.remove(&question_id); Ok(serde_json::json!({"answer":"（用户在十分钟内没有回答）"})) }
    }
}

pub(crate) async fn builtin_run_terminal(input: serde_json::Value, context: BuiltinToolContext) -> Result<serde_json::Value, MCPError> {
    let command = input.get("command").and_then(|v| v.as_str()).unwrap_or("").trim();
    if command.is_empty() || command.len() > 16_000 { return Err(MCPError::InvalidConfig("终端命令不能为空或过长".to_string())); }
    let (app_handle, session_id) = chat_context(&context)?;
    let directory = context.working_directory.as_deref().ok_or_else(|| MCPError::InvalidConfig("请先在聊天页设置工作目录".to_string()))?;
    let working_directory = std::fs::canonicalize(directory).map_err(|_| MCPError::InvalidConfig("当前工作目录不可用".to_string()))?;
    if !working_directory.is_dir() { return Err(MCPError::InvalidConfig("当前工作目录不是文件夹".to_string())); }
    let shell = TerminalShell::parse(&context.terminal_shell)?; let approval_id = Uuid::new_v4().to_string(); let (sender, receiver) = oneshot::channel();
    app_handle.state::<PendingChatToolApprovals>().0.lock().await.insert(approval_id.clone(), sender);
    let _ = app_handle.emit("chat://terminal-approval", serde_json::json!({"approvalId":approval_id,"sessionId":session_id,"shell":shell.label(),"workingDirectory":working_directory,"command":command}));
    let approved = match tokio::time::timeout(USER_INTERACTION_TIMEOUT, receiver).await { Ok(Ok(value)) => value, _ => { app_handle.state::<PendingChatToolApprovals>().0.lock().await.remove(&approval_id); false } };
    if !approved { return Ok(serde_json::json!({"cancelled":true,"message":"用户未允许执行终端命令"})); }
    let mut process = shell.command(command); process.current_dir(&working_directory).stdin(Stdio::null());
    let output = tokio::time::timeout(TERMINAL_COMMAND_TIMEOUT, process.output()).await.map_err(|_| MCPError::CommunicationError("终端命令执行超时（120 秒）".to_string()))?.map_err(|e| MCPError::LaunchError(format!("无法启动终端：{}", e)))?;
    Ok(serde_json::json!({"shell":shell.label(),"working_directory":working_directory,"exit_code":output.status.code(),"success":output.status.success(),"stdout":truncate_terminal_output(&output.stdout),"stderr":truncate_terminal_output(&output.stderr)}))
}

pub(crate) enum TerminalShell { PowerShell, Cmd, GitBash }

impl TerminalShell {
    fn parse(raw: &str) -> Result<Self, MCPError> { match raw { "" | "powershell" => Ok(Self::PowerShell), "cmd" => Ok(Self::Cmd), "git-bash" => Ok(Self::GitBash), _ => Err(MCPError::InvalidConfig("未知的终端类型".to_string())) } }
    fn label(&self) -> &'static str { match self { Self::PowerShell => "PowerShell", Self::Cmd => "CMD", Self::GitBash => "Git Bash" } }
    fn command(&self, input: &str) -> Command { match self { Self::PowerShell => { let mut c=Command::new("powershell.exe"); c.args(["-NoProfile","-NonInteractive","-Command",input]); c }, Self::Cmd => { let mut c=Command::new("cmd.exe"); c.args(["/D","/S","/C",input]); c }, Self::GitBash => { let path=PathBuf::from(r"C:\Program Files\Git\bin\bash.exe"); let mut c=Command::new(if path.is_file(){path}else{PathBuf::from("bash.exe")}); c.args(["-lc",input]); c } } }
}

pub(crate) fn truncate_terminal_output(bytes: &[u8]) -> String { let limited=&bytes[..bytes.len().min(TERMINAL_OUTPUT_LIMIT)]; let mut output=String::from_utf8_lossy(limited).to_string(); if bytes.len()>TERMINAL_OUTPUT_LIMIT { output.push_str("\n[输出已截断，最多 64 KiB]"); } output }

pub(crate) async fn builtin_web_search(input: serde_json::Value) -> Result<serde_json::Value, MCPError> {
    let query = input
        .get("query")
        .and_then(|v| v.as_str())
        .ok_or_else(|| MCPError::InvalidConfig("web_search requires a 'query' string".to_string()))?;
    let max_results = input
        .get("max_results")
        .and_then(|v| v.as_u64())
        .map(|n| n.clamp(1, 10) as usize)
        .unwrap_or(5);

    let url = format!("https://html.duckduckgo.com/html/?q={}", urlencoding::encode(query));

    let client = reqwest::Client::new();
    let response = tokio::time::timeout(
        MCP_HTTP_TIMEOUT,
        client.get(&url).header("User-Agent", BUILTIN_USER_AGENT).send(),
    )
    .await
    .map_err(|_| MCPError::CommunicationError("搜索请求超时".to_string()))?
    .map_err(|e| MCPError::CommunicationError(format!("搜索请求失败: {}", e)))?;

    if !response.status().is_success() {
        return Err(MCPError::CommunicationError(format!("搜索请求失败: HTTP {}", response.status())));
    }

    let html = response
        .text()
        .await
        .map_err(|e| MCPError::CommunicationError(format!("读取搜索结果失败: {}", e)))?;

    let document = scraper::Html::parse_document(&html);
    let result_selector = scraper::Selector::parse(".result__body").unwrap();
    let title_selector = scraper::Selector::parse(".result__title a").unwrap();
    let snippet_selector = scraper::Selector::parse(".result__snippet").unwrap();

    let mut results = Vec::new();
    for result_el in document.select(&result_selector) {
        if results.len() >= max_results {
            break;
        }
        let Some(title_el) = result_el.select(&title_selector).next() else { continue };
        let title: String = title_el.text().collect::<String>().trim().to_string();
        if title.is_empty() {
            continue;
        }
        // DuckDuckGo 的 HTML 搜索结果不是直接链接到目标网址，而是把真实目标 URL
        // 包在一个 `uddg=` 编码的跳转链接里（`//duckduckgo.com/l/?uddg=...`）。
        let raw_href = title_el.value().attr("href").unwrap_or_default();
        let link = raw_href
            .split("uddg=")
            .nth(1)
            .map(|s| s.split('&').next().unwrap_or(s))
            .map(|s| urlencoding::decode(s).map(|c| c.into_owned()).unwrap_or_else(|_| s.to_string()))
            .unwrap_or_else(|| raw_href.to_string());
        let snippet: String = result_el
            .select(&snippet_selector)
            .next()
            .map(|el| el.text().collect::<String>().trim().to_string())
            .unwrap_or_default();

        results.push(serde_json::json!({ "title": title, "url": link, "snippet": snippet }));
    }

    Ok(serde_json::json!({ "query": query, "results": results }))
}

pub(crate) async fn builtin_fetch_url(input: serde_json::Value) -> Result<serde_json::Value, MCPError> {
    let url = input
        .get("url")
        .and_then(|v| v.as_str())
        .ok_or_else(|| MCPError::InvalidConfig("fetch_url requires a 'url' string".to_string()))?;

    if !BUILTIN_FETCH_ALLOW_LOCAL_NETWORK.load(Ordering::Relaxed)
        && is_local_or_private_fetch_target(url).await?
    {
        return Err(MCPError::CommunicationError("已阻止本机或内网网页抓取。若这是你信任的开发服务，请在设置中开启“允许抓取本机与内网地址”后重试。".to_string()));
    }

    // 禁止自动跳转，避免公网 URL 在 30x 后落入本机或内网地址。
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| MCPError::CommunicationError(format!("创建网页抓取客户端失败: {}", e)))?;
    let response = tokio::time::timeout(
        MCP_HTTP_TIMEOUT,
        client.get(url).header("User-Agent", BUILTIN_USER_AGENT).send(),
    )
    .await
    .map_err(|_| MCPError::CommunicationError("网页抓取超时".to_string()))?
    .map_err(|e| MCPError::CommunicationError(format!("网页抓取失败: {}", e)))?;

    if !response.status().is_success() {
        return Err(MCPError::CommunicationError(format!("网页抓取失败: HTTP {}", response.status())));
    }

    let html = response
        .text()
        .await
        .map_err(|e| MCPError::CommunicationError(format!("读取网页内容失败: {}", e)))?;

    let document = scraper::Html::parse_document(&html);
    // 给调用方一个稳定的网页标题：优先 <title>，部分简单页面没有它时回退到首个 h1。
    let title_selector = scraper::Selector::parse("title").unwrap();
    let heading_selector = scraper::Selector::parse("h1").unwrap();
    let title = document
        .select(&title_selector)
        .next()
        .or_else(|| document.select(&heading_selector).next())
        .map(|el| el.text().collect::<String>().trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "网页结果".to_string());
    // 只从块级内容标签里取文本，而不是整个文档 -- 真正的正文内容几乎总是在
    // 这些标签里，而导航栏/脚本/样式/页脚这些界面元素不会用它们，这样就不用
    // 再显式地把它们过滤掉。
    let content_selector = scraper::Selector::parse(
        "h1, h2, h3, h4, h5, h6, p, li, td, th, blockquote, pre, article, dd, dt"
    ).unwrap();

    let mut text = String::new();
    for el in document.select(&content_selector) {
        let line: String = el.text().collect::<String>().trim().to_string();
        if !line.is_empty() {
            text.push_str(&line);
            text.push('\n');
        }
    }

    if text.trim().is_empty() {
        // 兜底方案：如果页面没有用语义化的块级标签，就整个 body 一起取。
        if let Some(body) = document.select(&scraper::Selector::parse("body").unwrap()).next() {
            text = body.text().collect::<Vec<_>>().join(" ");
        }
    }

    let mut text = text.trim().to_string();
    let truncated = text.chars().count() > BUILTIN_FETCH_TEXT_LIMIT;
    if truncated {
        text = text.chars().take(BUILTIN_FETCH_TEXT_LIMIT).collect();
    }

    Ok(serde_json::json!({ "title": title, "url": url, "content": text, "truncated": truncated }))
}
