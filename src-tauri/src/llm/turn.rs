// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

/// 执行一轮工具调用（可能是自主的 Skill 调用，也可能是真正的 MCP 工具调用），
/// 按 `tool_calls` 原来的顺序返回它们各自的结果。
pub(crate) fn truncate_text(value: &str, limit: usize) -> (String, bool) {
    if value.chars().count() <= limit { return (value.to_string(), false); }
    (format!("{}…[已截断]", value.chars().take(limit).collect::<String>()), true)
}

pub(crate) fn find_text_field(value: &serde_json::Value, keys: &[&str]) -> Option<String> {
    let object = value.as_object()?;
    keys.iter().find_map(|key| object.get(*key).and_then(|v| v.as_str()).map(str::to_string))
}

pub(crate) fn is_web_tool(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.contains("search") || name.contains("web") || name.contains("browser") || name.contains("fetch")
}

/// 供模型继续推理的确定性压缩结果。小结果保持原样；大结果限制字符串、数组和嵌套，
/// 并附带明确标记，避免模型误以为它看到了完整原始资料。
pub(crate) fn compact_tool_result(value: &serde_json::Value, tool_name: &str) -> serde_json::Value {
    let original = value.to_string();
    if original.len() <= TOOL_RESULT_CHAR_BUDGET && !is_web_tool(tool_name) { return value.clone(); }

    fn compact(value: &serde_json::Value, depth: usize) -> serde_json::Value {
        if depth >= 4 { return serde_json::json!("[嵌套内容已省略]"); }
        match value {
            serde_json::Value::String(s) => {
                if s.len() > 12_000 || s.starts_with("data:") || s.len() > 512 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '-' | '_')) {
                    serde_json::json!(truncate_text(s, 4_000).0)
                } else { value.clone() }
            }
            serde_json::Value::Array(items) => serde_json::Value::Array(items.iter().take(12).map(|item| compact(item, depth + 1)).collect()),
            serde_json::Value::Object(map) => {
                let mut result = serde_json::Map::new();
                for (key, item) in map.iter().take(24) {
                    if matches!(key.as_str(), "html" | "rawHtml" | "base64" | "binary" | "data") && item.is_string() { continue; }
                    result.insert(key.clone(), compact(item, depth + 1));
                }
                serde_json::Value::Object(result)
            }
            _ => value.clone(),
        }
    }

    let mut compacted = compact(value, 0);
    if is_web_tool(tool_name) {
        // 搜索结果是一个数组，不能只在顶层找标题/URL，否则会把对模型最有用的
        // 定位信息压成“网页结果”。抓取则保留 URL 与有限正文节选。
        if tool_name.to_ascii_lowercase().contains("search") {
            let results: Vec<_> = value.get("results").and_then(|v| v.as_array()).into_iter().flatten().take(10)
                .map(|item| serde_json::json!({
                    "title": find_text_field(item, &["title", "name"]).unwrap_or_else(|| "未命名结果".to_string()),
                    "url": find_text_field(item, &["url", "link", "href"]).unwrap_or_default(),
                    "snippet": find_text_field(item, &["snippet", "description", "content"]).map(|s| truncate_text(&s, 500).0).unwrap_or_default(),
                }))
                .collect();
            compacted = serde_json::json!({ "query": value.get("query").cloned().unwrap_or_default(), "results": results, "truncated": true });
        } else {
            let title = find_text_field(value, &["title", "name"]).unwrap_or_else(|| "网页结果".to_string());
            let url = find_text_field(value, &["url", "link", "href"]).unwrap_or_default();
            let excerpt = find_text_field(value, &["snippet", "description", "content", "text", "body"])
                .map(|s| truncate_text(&s, 2_000).0).unwrap_or_default();
            compacted = serde_json::json!({ "title": title, "url": url, "excerpt": excerpt, "truncated": true });
        }
    }
    let before = original.len();
    let (serialized, truncated) = truncate_text(&compacted.to_string(), TOOL_RESULT_CHAR_BUDGET);
    let mut output = serde_json::from_str(&serialized).unwrap_or_else(|_| serde_json::json!({ "content": serialized }));
    if truncated || before > output.to_string().len() {
        if let Some(object) = output.as_object_mut() { object.insert("_truncated".to_string(), serde_json::json!(true)); }
    }
    output
}

/// 仅用于界面，绝不影响模型上下文。网页工具显示黑白卡片所需的元数据，不透传正文。
pub(crate) fn tool_display_result(value: &serde_json::Value, tool_name: &str) -> serde_json::Value {
    if is_web_tool(tool_name) {
        let search_results = value.get("results").and_then(|v| v.as_array());
        let first_result = search_results.and_then(|results| results.first());
        let title = first_result.and_then(|item| find_text_field(item, &["title", "name"]))
            .or_else(|| find_text_field(value, &["title", "name"]))
            .unwrap_or_else(|| "网页结果".to_string());
        let url = first_result.and_then(|item| find_text_field(item, &["url", "link", "href"]))
            .or_else(|| find_text_field(value, &["url", "link", "href"]))
            .unwrap_or_default();
        let count = search_results.map(|v| v.len());
        return serde_json::json!({ "display_type": if tool_name.to_ascii_lowercase().contains("search") { "web_search" } else { "web_fetch" }, "title": title, "url": url, "result_count": count, "truncated": true });
    }
    let (preview, truncated) = truncate_text(&value.to_string(), 1_500);
    serde_json::json!({ "display_type": "preview", "preview": preview, "truncated": truncated })
}

pub(crate) fn enforce_round_tool_budget(rounds: &mut [ToolRound]) {
    let mut used = 0usize;
    let mut seen = std::collections::HashMap::new();
    // 倒序优先保留最近工具结果；较早结果退化为可追溯元信息。
    for round in rounds.iter_mut().rev() {
        for (call, result) in round.calls.iter().zip(round.results.iter_mut()).rev() {
            // 只合并完全相同的只读调用结果，保留每次调用 ID 和最近一份正文。
            if ["search","read","list","fetch"].iter().any(|word|call.function.name.contains(word)) {
                let key=(call.function.name.clone(),call.function.arguments.clone(),result.to_string());
                if let Some(latest_id)=seen.get(&key) {
                    *result=serde_json::json!({"status":"completed","duplicate_of":latest_id,"note":"结果与该次调用完全相同，请参考其正文"});
                } else { seen.insert(key,call.id.clone()); }
            }
            let size = result.to_string().len();
            if used + size <= TOOL_ROUND_TOKEN_BUDGET * 4 {
                used += size;
                continue;
            }
            let title = find_text_field(result, &["title", "name"]).unwrap_or_default();
            let url = find_text_field(result, &["url", "link", "href"]).unwrap_or_default();
            *result = serde_json::json!({
                "tool": call.function.name,
                "status": "completed",
                "title": title,
                "url": url,
                "_truncated": true,
                "note": "较早工具结果因本轮上下文预算已省略；如有必要请缩小查询范围后重新调用工具。"
            });
            used += result.to_string().len();
        }
    }
}

pub(crate) async fn execute_tool_calls(
    app_handle: &AppHandle,
    state: tauri::State<'_, DbState>,
    session_id: &str,
    message_id: &str,
    tool_calls: &[ToolCall],
    mcp_tools: &[MCPTool],
    all_skills: &[Skill],
    file_rules: &[FileAccessRule],
    working_directory: Option<&str>,
    terminal_shell: &str,
) -> Vec<serde_json::Value> {
    let mut tool_results = Vec::with_capacity(tool_calls.len());
    for tool_call in tool_calls {
        let _ = app_handle.emit("tool-call-status", ToolCallEvent {
            session_id: session_id.to_string(),
            message_id: message_id.to_string(),
            call_id: tool_call.id.clone(),
            tool_name: tool_call.function.name.clone(),
            arguments: tool_call.function.arguments.clone(),
            status: "calling".to_string(),
            result: None,
        });

        let result = if let Some(skill_id) = tool_call.function.name.strip_prefix("skill__") {
            // 模型自主调用的 Skill：这里的"工具结果"其实是该 skill 自己的
            // instructions/资源内容，而不是一次真正的 MCP 调用。
            if let Some(skill) = all_skills.iter().find(|s| s.id == skill_id) {
                log::info!("Model invoked skill: {}", skill.name);
                let content = build_skill_context(std::slice::from_ref(skill), app_handle).await;
                serde_json::json!({ "skill": skill.name, "content": content })
            } else {
                log::warn!("Skill not found for autonomous call: {}", skill_id);
                serde_json::json!({ "error": format!("skill '{}' not found", skill_id) })
            }
        } else if tool_call.function.name.starts_with("memory_") && mcp_tools.iter().any(|t|t.name==tool_call.function.name) {
            let context = crate::memory::Context::chat(session_id,working_directory);
            crate::memory::execute(app_handle,&context,&tool_call.function.name,&serde_json::from_str(&tool_call.function.arguments).unwrap_or(serde_json::Value::Null)).await
        } else if tool_call.function.name.starts_with("baiyu_file_") {
            file_tools::execute(file_rules, &tool_call.function.name, &serde_json::from_str(&tool_call.function.arguments).unwrap_or(serde_json::Value::Null))
        } else if let Some(tool) = mcp_tools.iter().find(|t| t.name == tool_call.function.name) {
            log::info!("Executing MCP tool: {}", tool.name);
            match call_mcp_tool_with_context(
                state.clone(),
                Some(tool.server_id.clone()),
                tool.name.clone(),
                serde_json::from_str(&tool_call.function.arguments).unwrap_or(serde_json::Value::Null),
                BuiltinToolContext {
                    app_handle: Some(app_handle.clone()),
                    session_id: Some(session_id.to_string()),
                    working_directory: working_directory.map(str::to_string),
                    terminal_shell: terminal_shell.to_string(),
                },
            ).await {
                Ok(result) => {
                    log::info!("Tool execution result: tool={} original_bytes={}", tool.name, result.to_string().len());
                    result
                }
                Err(e) => {
                    log::error!("Tool execution failed: {}", e);
                    serde_json::json!({ "error": e.to_string() })
                }
            }
        } else {
            log::warn!("MCP tool not found: {}", tool_call.function.name);
            serde_json::json!({ "error": format!("tool '{}' not found", tool_call.function.name) })
        };

        let is_error = result.get("error").is_some();
        let original_size = result.to_string().len();
        let display_result = tool_display_result(&result, &tool_call.function.name);
        let compact_result = compact_tool_result(&result, &tool_call.function.name);
        log::info!("Tool result compacted: tool={} original_bytes={} kept_bytes={} truncated={}", tool_call.function.name, original_size, compact_result.to_string().len(), original_size > compact_result.to_string().len());
        let _ = app_handle.emit("tool-call-status", ToolCallEvent {
            session_id: session_id.to_string(),
            message_id: message_id.to_string(),
            call_id: tool_call.id.clone(),
            tool_name: tool_call.function.name.clone(),
            arguments: tool_call.function.arguments.clone(),
            status: if is_error { "error".to_string() } else { "done".to_string() },
            result: Some(display_result.to_string()),
        });

        tool_results.push(compact_result);
    }
    tool_results
}

/// 一轮已经执行完的工具调用：模型随调用一起说的话、它发起的调用、以及各调用
/// （已压缩过的）结果。
#[derive(Debug)]
pub(crate) struct ToolRound {
    pub text: String,
    pub calls: Vec<ToolCall>,
    pub results: Vec<serde_json::Value>,
}

/// 首轮流结束后的收尾：如果模型要求调用工具，就执行它们，把结果交给模型继续
/// ——续写请求同样是流式的，模型在两次工具调用之间说的话会实时显示出来——
/// 直到模型给出最终回答，最后发出终止的 `done: true` 数据块。
///
/// 这个函数同时被"明确的本轮结束信号"（OpenAI 的 `[DONE]`、Anthropic 的
/// `message_stop`）和"流直接关闭、没有任何结束信号"（Google 就是这样）两种
/// 情况共用——它们在 `read_turn_stream` 里已经被统一成一个 `StreamedTurn`。
pub(crate) async fn finalize_turn(
    app_handle: &AppHandle,
    state: tauri::State<'_, DbState>,
    request: &SendMessageRequest,
    message_id: &str,
    effective_messages: &[ChatMessage],
    mcp_tools: &[MCPTool],
    all_skills: &[Skill],
    autonomous_skills: &[Skill],
    first_turn: StreamedTurn,
    max_tokens: Option<u32>,
    file_rules: &[FileAccessRule],
    api_key: &str,
    cancel_token: &CancellationToken,
) -> Result<(), LLMError> {
    // 模型在同一轮里确实可能合理地需要不止一次工具调用（比如先"列出允许访问的
    // 目录"，再"列出该目录下的文件"）。循环处理，每次续写请求都把模型自己的
    // 工具重新带上，直到它返回纯文本，或者达到轮次上限为止——没有这个上限的话，
    // 一个行为异常的模型可能会无限循环下去。
    let max_tool_rounds = request.max_tool_rounds
        .map(|value| value.clamp(1, MAX_TOOL_ROUNDS as u32) as usize)
        .unwrap_or(DEFAULT_MAX_TOOL_ROUNDS);
    let url = build_url(&request.provider, &request.base_url, &request.model, true);

    let mut usage_total: Option<TokenUsage> = None;
    let mut turn_thinking_blocks = first_turn.thinking_blocks.clone();
    let mut turn = first_turn;
    let mut rounds: Vec<ToolRound> = Vec::new();
    let mut emitted_text = !turn.text.trim().is_empty();
    report_usage(app_handle, request, message_id, &mut usage_total, turn.usage.take());

    while !turn.tool_calls.is_empty() {
        if cancel_token.is_cancelled() {
            emit_stream_chunk(app_handle, request, message_id, String::new(), false, true);
            return Ok(());
        }

        // 已经执行满 `max_tool_rounds` 轮、模型却还想继续调用工具：不再执行，
        // 改发一次禁用工具的续写，要求它基于已有结果收尾。
        let force_final = rounds.len() >= max_tool_rounds;
        if force_final {
            log::warn!("Tool-call round limit ({}) reached; requesting a final answer without tools", max_tool_rounds);
        } else {
            let tool_calls = std::mem::take(&mut turn.tool_calls);
            let results = execute_tool_calls(
                app_handle,
                state.clone(),
                &request.session_id,
                message_id,
                &tool_calls,
                mcp_tools,
                all_skills,
                file_rules,
                request.working_directory.as_deref(),
                &request.terminal_shell,
            )
            .await;
            rounds.push(ToolRound { text: std::mem::take(&mut turn.text), calls: tool_calls, results });
            enforce_round_tool_budget(&mut rounds);
        }

        let mut body = build_continuation_body_with_thinking(
            &request.provider,
            &request.model,
            effective_messages,
            &rounds,
            mcp_tools,
            autonomous_skills,
            &turn_thinking_blocks,
            max_tokens,
            request.enable_thinking,
            force_final,
            request.include_thinking_history,
        );
        apply_prompt_cache_key(&mut body, &request.provider, &request.session_id);
        apply_reasoning_effort(
            &mut body,
            &request.provider,
            &request.model,
            request.enable_thinking,
            request.thinking_effort.as_deref(),
        );
        match stream_turn(app_handle, request, message_id, &url, &body, api_key, cancel_token, emitted_text).await {
            Ok(StreamedTurnEnd::Finished(next)) => {
                turn_thinking_blocks = next.thinking_blocks.clone();
                turn = next;
            }
            Ok(StreamedTurnEnd::Cancelled) => {
                emit_stream_chunk(app_handle, request, message_id, String::new(), false, true);
                return Ok(());
            }
            Err(err) => {
                log::error!("Failed to continue reasoning after tool calls: {}", err);
                return Err(LLMError::ApiError(if force_final {
                    format!("达到工具调用上限后的强制收尾失败: {}", err)
                } else {
                    format!("工具调用后的续写失败: {}", err)
                }));
            }
        }
        emitted_text |= !turn.text.trim().is_empty();
        report_usage(app_handle, request, message_id, &mut usage_total, turn.usage.take());

        if turn.tool_calls.is_empty() {
            // 最终回答。既没有正文、也没有思考，说明模型什么都没给出来。
            if turn.text.trim().is_empty() && !turn.saw_thinking {
                // 被安全策略拦截或直接截断到空时，把真实原因告诉用户，
                // 而不是笼统一句"没有返回内容"。
                if let Some(reason) = turn.stop_reason.as_deref() {
                    if stop_reason_is_incomplete(Some(reason)) {
                        return Err(LLMError::ApiError(stop_reason_notice(reason)));
                    }
                }
                return Err(LLMError::ApiError("LLM did not return content".to_string()));
            }
        } else if force_final {
            return Err(LLMError::ApiError("达到工具调用上限后，模型仍试图调用工具，无法生成最终回答".to_string()));
        }
    }

    log::info!("[LLM] stream_message 完成: session={}", request.session_id);
    emit_stream_done(app_handle, request, message_id, turn.stop_reason.take());
    Ok(())
}

/// 把这一轮回报的 token 用量并入整条回复的累计值，并把累计值发给前端——一条
/// 带工具调用的回复会发起多次模型请求，用户关心的是整条回复实际消耗的总量。
pub(crate) fn report_usage(
    app_handle: &AppHandle,
    request: &SendMessageRequest,
    message_id: &str,
    total: &mut Option<TokenUsage>,
    usage: Option<TokenUsage>,
) {
    if usage.is_none() {
        return;
    }
    add_usage(total, usage);
    if let Some(sum) = total.clone() {
        let _ = app_handle.emit("token-usage", TokenUsageEvent {
            session_id: request.session_id.clone(),
            message_id: message_id.to_string(),
            usage: sum,
        });
    }
}

/// 模型想要执行的一次工具调用，已经完整解析好、可以直接派发。和上面私有的、
/// 仅用于流式场景的 `ToolCall`/`ToolFunction` 不同：这是 `run_turn`
/// （Workspace Agent 循环）使用的多轮、非流式版本，其中 `arguments` 已经是
/// 解析好的 JSON 值，而不是还需要拼接的字符串片段。
#[derive(Debug, Clone)]
pub struct PendingToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

/// 一次 `run_turn` 往返的结果。
#[derive(Debug)]
pub enum TurnOutcome {
    Text(String),
    ToolCalls(Vec<PendingToolCall>),
}

/// 一次往返里模型产出的思考内容。两半各有用途，不能互相替代：
///
/// - `text`：reasoning 文本（OpenAI 系的 reasoning_content、Anthropic 思考块拼起来的文本）。
///   落库、供“历史思考回传”里的文本形式使用；不当作回复内容展示给用户。
/// - `blocks`：Anthropic 思考块原文（含 signature）。只能原样回传，不能从文本重拼。
/// - `raw_blocks`：Anthropic 这一轮返回的完整 content 块（thinking + tool_use，按原顺序）。
///   工具轮内部回放时直接用它：思考块要求“完整且未修改”，原样放回比重新拼一遍安全得多
///   （交错思考时“思考块、tool_use、思考块、tool_use”的顺序也才保得住）。
#[derive(Debug, Clone, Default)]
pub struct TurnThinking {
    pub text: Option<String>,
    pub blocks: Vec<serde_json::Value>,
    pub raw_blocks: Option<Vec<serde_json::Value>>,
}

impl TurnThinking {
    pub fn is_empty(&self) -> bool {
        self.text.is_none() && self.blocks.is_empty()
    }
}

/// `run_turn` 的完整返回：结果本身 + 这次往返的思考内容。
#[derive(Debug)]
pub struct TurnResult {
    pub outcome: TurnOutcome,
    pub thinking: TurnThinking,
    /// 本轮结束原因原文（`finish_reason` / `stop_reason` / `finishReason`）。
    /// Workspace Agent 用 `stop_reason_is_incomplete` 判断回复是否被截断。
    pub stop_reason: Option<String>,
}

/// 从 Anthropic 的 content 块数组里拆出思考内容：思考块只取 thinking/redacted_thinking
/// （原样保留，含签名），文本则是把它们拼起来的结果（用于入库和界面）。
pub(crate) fn thinking_from_anthropic_blocks(blocks: &[serde_json::Value]) -> TurnThinking {
    let thinking_blocks: Vec<serde_json::Value> = blocks
        .iter()
        .filter(|b| {
            matches!(
                b.get("type").and_then(|t| t.as_str()),
                Some("thinking") | Some("redacted_thinking")
            )
        })
        .cloned()
        .collect();
    let text: String = thinking_blocks
        .iter()
        .filter_map(|b| b.get("thinking").and_then(|t| t.as_str()))
        .collect::<Vec<_>>()
        .join("\n\n");
    TurnThinking {
        text: if text.trim().is_empty() { None } else { Some(text) },
        blocks: thinking_blocks,
        raw_blocks: Some(blocks.to_vec()),
    }
}

/// 非流式模型调用。`allow_reasoning_fallback` 仅供上下文压缩使用，避免将
/// reasoning 内容意外作为 Agent Team 的普通回复。
pub async fn run_turn(
    provider: &str,
    model: &str,
    api_key: &str,
    base_url: &str,
    system_prompt: Option<&str>,
    native_messages: &[serde_json::Value],
    tools: &[MCPTool],
    max_tokens: Option<u32>,
    enable_thinking: bool,
    allow_reasoning_fallback: bool,
    include_thinking: bool,
) -> Result<TurnResult, LLMError> {
    run_turn_with_cancel(
        provider,
        model,
        api_key,
        base_url,
        system_prompt,
        native_messages,
        tools,
        max_tokens,
        enable_thinking,
        allow_reasoning_fallback,
        include_thinking,
        None,
    )
    .await
}

/// Agent Team 版本的非流式往返。与普通 `run_turn` 共用请求构造和解析，
/// 但允许工作组/Agent 删除时立即中断正在等待响应的 HTTP 请求，而不是继续
/// 占用后台任务直到 600 秒总超时和后续重试全部结束。
pub(crate) async fn run_turn_with_cancel(
    provider: &str,
    model: &str,
    api_key: &str,
    base_url: &str,
    system_prompt: Option<&str>,
    native_messages: &[serde_json::Value],
    tools: &[MCPTool],
    max_tokens: Option<u32>,
    enable_thinking: bool,
    allow_reasoning_fallback: bool,
    include_thinking: bool,
    cancel_token: Option<&CancellationToken>,
) -> Result<TurnResult, LLMError> {
    let url = build_url(provider, base_url, model, false);
    let client = create_http_client(&url)?;
    let body = build_run_turn_body(provider, model, system_prompt, native_messages, tools, max_tokens, enable_thinking, include_thinking);

    let mut headers = build_headers(provider, api_key);
    // 与普通聊天路径一致：思考块回传要带上对应的 Anthropic beta 头
    apply_anthropic_thinking_beta(provider, &mut headers, include_thinking && supports_thinking_passthrough(provider));
    let request_builder = client.post(&url).headers(headers).json(&body);
    let request_flow = async {
        let response = send_with_retry(
            &request_builder,
            DEFAULT_LLM_RETRY_COUNT,
            DEFAULT_LLM_RETRY_INTERVAL_SECS,
            cancel_token,
        )
        .await?;

        let json: serde_json::Value = match cancel_token {
            Some(token) => {
                tokio::select! {
                    biased;
                    _ = token.cancelled() => {
                        return Err(LLMError::StreamError("请求已取消".to_string()));
                    }
                    result = response.json() => result.map_err(LLMError::RequestError)?,
                }
            }
            None => response.json().await.map_err(LLMError::RequestError)?,
        };
        Ok(json)
    };
    let json = with_total_timeout(LLM_REQUEST_TIMEOUT, request_flow).await?;
    // 结束原因：决定这条 Agent 回复是否被截断/拦截（见 stop_reason_is_incomplete）
    let stop_reason = match provider {
        "anthropic" => json.get("stop_reason").and_then(|v| v.as_str()).map(str::to_string),
        "google" => json
            .get("candidates")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
            .and_then(|c| c.get("finishReason"))
            .and_then(|v| v.as_str())
            .map(str::to_string),
        _ => json
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
            .and_then(|c| c.get("finish_reason"))
            .and_then(|v| v.as_str())
            .map(str::to_string),
    };

    match provider {
        "anthropic" => {
            let blocks = json.get("content").and_then(|c| c.as_array()).cloned().unwrap_or_default();
            let calls: Vec<PendingToolCall> = blocks
                .iter()
                .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_use"))
                .map(|b| PendingToolCall {
                    id: b.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string(),
                    name: b.get("name").and_then(|v| v.as_str()).unwrap_or_default().to_string(),
                    arguments: b.get("input").cloned().unwrap_or_else(|| serde_json::json!({})),
                })
                .collect();
            if !calls.is_empty() {
                return Ok(TurnResult {
                    outcome: TurnOutcome::ToolCalls(calls),
                    thinking: thinking_from_anthropic_blocks(&blocks),
                    stop_reason: stop_reason.clone(),
                });
            }
            let text = blocks
                .iter()
                .find(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
                .and_then(|b| b.get("text"))
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_string();
            Ok(TurnResult {
                outcome: TurnOutcome::Text(text),
                thinking: thinking_from_anthropic_blocks(&blocks),
                stop_reason,
            })
        }
        "google" => {
            let parts = json
                .get("candidates")
                .and_then(|c| c.as_array())
                .and_then(|a| a.first())
                .and_then(|cand| cand.get("content"))
                .and_then(|c| c.get("parts"))
                .and_then(|p| p.as_array())
                .cloned()
                .unwrap_or_default();
            let calls: Vec<PendingToolCall> = parts
                .iter()
                .filter_map(|p| p.get("functionCall"))
                .map(|call| PendingToolCall {
                    id: format!("google_call_{}", Uuid::new_v4()),
                    name: call.get("name").and_then(|v| v.as_str()).unwrap_or_default().to_string(),
                    arguments: call.get("args").cloned().unwrap_or_else(|| serde_json::json!({})),
                })
                .collect();
            if !calls.is_empty() {
                return Ok(TurnResult {
                    outcome: TurnOutcome::ToolCalls(calls),
                    thinking: TurnThinking::default(),
                    stop_reason: stop_reason.clone(),
                });
            }
            let text: String = parts.iter().filter_map(|p| p.get("text").and_then(|t| t.as_str())).collect();
            Ok(TurnResult {
                outcome: TurnOutcome::Text(text),
                thinking: TurnThinking::default(),
                stop_reason,
            })
        }
        _ => {
            let message = json
                .get("choices")
                .and_then(|c| c.as_array())
                .and_then(|a| a.first())
                .and_then(|c| c.get("message"))
                .cloned()
                .unwrap_or_default();
            let calls: Vec<PendingToolCall> = message
                .get("tool_calls")
                .and_then(|t| t.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|tc| {
                            let id = tc.get("id").and_then(|v| v.as_str())?.to_string();
                            let name = tc.get("function").and_then(|f| f.get("name")).and_then(|v| v.as_str())?.to_string();
                            let args_str = tc.get("function").and_then(|f| f.get("arguments")).and_then(|v| v.as_str()).unwrap_or("{}");
                            let arguments = serde_json::from_str(args_str).unwrap_or_else(|_| serde_json::json!({}));
                            Some(PendingToolCall { id, name, arguments })
                        })
                        .collect()
                })
                .unwrap_or_default();
            if !calls.is_empty() {
                return Ok(TurnResult {
                    outcome: TurnOutcome::ToolCalls(calls),
                    thinking: openai_reasoning_thinking(&message),
                    stop_reason: stop_reason.clone(),
                });
            }
            let (text, used_reasoning_fallback) = if allow_reasoning_fallback {
                extract_compaction_response_text(&message)
            } else {
                (
                    message.get("content").and_then(|value| value.as_str()).unwrap_or("").to_string(),
                    false,
                )
            };
            // 某些推理模型会把压缩器要求的摘要错误地只放进 reasoning 字段。
            // 本函数仅由 compact_chat_context 调用，故可安全兜底；普通聊天绝不能
            // 复用此逻辑，以免将模型思考过程显示给用户。
            if used_reasoning_fallback {
                log::warn!(
                    "[LLM] 上下文压缩响应正文为空，改用 {} 字符的 reasoning 字段",
                    text.len()
                );
            }
            Ok(TurnResult {
                outcome: TurnOutcome::Text(text),
                thinking: openai_reasoning_thinking(&message),
                stop_reason,
            })
        }
    }
}

/// OpenAI 兼容响应里的思考文本：`reasoning_content`（DeepSeek/Kimi/GLM/Qwen）或
/// `reasoning`（部分本地模型）。只当文本用（落库 + 回传），不当回复内容。
pub(crate) fn openai_reasoning_thinking(message: &serde_json::Value) -> TurnThinking {
    let text = message
        .get("reasoning_content")
        .and_then(|value| value.as_str())
        .or_else(|| message.get("reasoning").and_then(|value| value.as_str()))
        .filter(|value| !value.trim().is_empty())
        .map(|value| value.to_string());
    TurnThinking { text, blocks: Vec::new(), raw_blocks: None }
}
