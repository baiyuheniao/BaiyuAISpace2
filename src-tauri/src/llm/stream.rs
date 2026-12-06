// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

/// 目标是否回环地址 (localhost/127.0.0.1/::1) —— 本地部署的模型服务
/// (Ollama/LM Studio 等经由 "local"/"custom"/"openclaw" provider 走到这里)
/// 走这条路径时应绕开系统代理，否则用户为访问境外服务商而开启的全局代理
/// 会把本该直连本机的请求也绕出去一圈，白白拖慢 TTFT。
pub(crate) fn is_loopback_url(url: &str) -> bool {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_string()))
        .map(|host| host == "localhost" || host == "127.0.0.1" || host == "::1" || host.starts_with("127."))
        .unwrap_or(false)
}

pub(crate) fn create_http_client(url: &str) -> reqwest::Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .timeout(LLM_REQUEST_TIMEOUT)
        .connect_timeout(LLM_CONNECT_TIMEOUT);
    if is_loopback_url(url) {
        builder = builder.no_proxy();
    }
    builder.build()
}

/// 流式请求专用：`timeout()` 是含读完整个响应体的总时长，SSE 长回复会被
/// 中途掐断（表现为 "Stream error: error decoding response body"），
/// 因此这里只设读间隔超时，流只要还在吐数据就不会被断开。
pub(crate) fn create_streaming_http_client(url: &str) -> reqwest::Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .read_timeout(LLM_STREAM_READ_TIMEOUT)
        .connect_timeout(LLM_CONNECT_TIMEOUT);
    if is_loopback_url(url) {
        builder = builder.no_proxy();
    }
    builder.build()
}

/// 判断服务商返回的非 2xx 响应是不是"稍后重试大概率会成功"的临时性错误：
/// 429/503/529（Anthropic 的过载码）本身就是明确信号；有些 provider 把过载/
/// 限流塞进 200 以外的状态码但错误文本里带关键字（比如题述的
/// `engine_overloaded_error`），一并按文本兜底识别。
pub(crate) fn is_retryable_status(status: reqwest::StatusCode, body: &str) -> bool {
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.as_u16() == 529 || status.is_server_error() {
        return true;
    }
    let lower = body.to_lowercase();
    lower.contains("overloaded") || lower.contains("rate_limit") || lower.contains("rate limit")
}

pub(crate) fn is_retryable_reqwest_error(e: &reqwest::Error) -> bool {
    e.is_timeout() || e.is_connect()
}

/// 带自动重试地发送一个已经构造好（`.json(body)` 等已调用完）的请求。只
/// 覆盖"请求还没等到响应/服务商直接拒绝"这个阶段——调用方必须保证传入的
/// 是流式请求真正开始读取 SSE 内容之前的那次 `send()`，不能是流已经吐出部分
/// 内容之后的重试，否则会在前端产生重复/错乱的部分回复。
pub(crate) async fn send_with_retry(
    request_builder: &reqwest::RequestBuilder,
    retry_count: u32,
    retry_interval_secs: u32,
    cancel_token: Option<&CancellationToken>,
) -> Result<reqwest::Response, LLMError> {
    let mut attempt = 0u32;
    loop {
        let builder = request_builder.try_clone().ok_or_else(|| {
            LLMError::ApiError("internal error: request body not clonable for retry".to_string())
        })?;
        let send_result = match cancel_token {
            Some(token) => {
                tokio::select! {
                    biased;
                    _ = token.cancelled() => {
                        return Err(LLMError::StreamError("请求已取消".to_string()));
                    }
                    result = builder.send() => result,
                }
            }
            None => builder.send().await,
        };
        match send_result {
            Ok(response) => {
                if response.status().is_success() {
                    return Ok(response);
                }
                let status = response.status();
                let error_text = response.text().await.unwrap_or_else(|_| "unknown".to_string());
                if attempt >= retry_count || !is_retryable_status(status, &error_text) {
                    return Err(LLMError::ApiError(error_text));
                }
                log::warn!(
                    "LLM 请求被服务商拒绝，判定为可重试错误（状态码 {}，第 {}/{} 次重试）：{}",
                    status, attempt + 1, retry_count, error_text
                );
            }
            Err(e) => {
                if attempt >= retry_count || !is_retryable_reqwest_error(&e) {
                    return Err(e.into());
                }
                log::warn!(
                    "LLM 请求发送失败，判定为可重试错误（第 {}/{} 次重试）：{}",
                    attempt + 1, retry_count, e
                );
            }
        }
        attempt += 1;
        let wait = tokio::time::sleep(Duration::from_secs(retry_interval_secs as u64));
        match cancel_token {
            Some(token) => {
                tokio::select! {
                    _ = wait => {}
                    _ = token.cancelled() => {
                        return Err(LLMError::StreamError("请求已取消".to_string()));
                    }
                }
            }
            None => wait.await,
        }
    }
}

/// 给一整段非流式请求流程加总时长预算。`reqwest::Client::timeout` 对每一次
/// 重试分别计时；如果直接把 600 秒客户端复用 4 次，默认 3 次重试会把用户
/// 实际等待放大到约 40 分钟。这里的外层预算覆盖首次请求、重试间隔、所有
/// 重试以及成功响应的 body 读取，确保常量表达的确实是整轮总上限。
pub(crate) async fn with_total_timeout<T, F>(duration: Duration, future: F) -> Result<T, LLMError>
where
    F: std::future::Future<Output = Result<T, LLMError>>,
{
    match tokio::time::timeout(duration, future).await {
        Ok(result) => result,
        Err(_) => Err(LLMError::TotalTimeout(format!("{:?}", duration))),
    }
}

pub(crate) fn parse_sse_line(provider: &str, line: &str) -> Option<StreamContent> {
    if !line.starts_with("data: ") {
        return None;
    }

    let data = &line[6..];
    
    if data == "[DONE]" {
        return Some(StreamContent::Done);
    }

    let json: serde_json::Value = serde_json::from_str(data).ok()?;

    match provider {
        "google" => {
            // Google Gemini 的格式：candidates[0].content.parts[]——每个 part
            // 要么是 {"text": ...}，要么是 {"functionCall": {"name", "args"}}。
            // Gemini 会把函数调用的 `args` 在单个 chunk 里就一次性发完整（不像
            // OpenAI/Anthropic 那样分片增量发送），而且从来不提供 id，所以这里
            // 纯粹为了内部关联而合成一个——它不会被发回给 Google。
            let parts = json
                .get("candidates")
                .and_then(|c| c.as_array())
                .and_then(|arr| arr.first())
                .and_then(|cand| cand.get("content"))
                .and_then(|content| content.get("parts"))
                .and_then(|p| p.as_array())?;

            let mut tool_deltas = Vec::new();
            let mut text_acc = String::new();
            let mut thought_acc = String::new();
            for (i, part) in parts.iter().enumerate() {
                if let Some(call) = part.get("functionCall") {
                    let name = call.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
                    let args = call.get("args").cloned().unwrap_or_else(|| serde_json::json!({}));
                    tool_deltas.push(ToolCallDelta {
                        index: i as u32,
                        id: Some(format!("google_call_{}", Uuid::new_v4())),
                        name: Some(name),
                        arguments_fragment: Some(args.to_string()),
                    });
                } else if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
                    // includeThoughts 打开后，思考摘要是带 `thought: true` 的
                    // part——必须单独当成思考转发，混进正文会污染回答。
                    if part.get("thought").and_then(|v| v.as_bool()).unwrap_or(false) {
                        thought_acc.push_str(text);
                    } else {
                        text_acc.push_str(text);
                    }
                }
            }

            if !tool_deltas.is_empty() {
                Some(StreamContent::ToolCallDeltas(tool_deltas))
            } else if !text_acc.is_empty() {
                Some(StreamContent::Text(text_acc))
            } else if !thought_acc.is_empty() {
                Some(StreamContent::Thinking(thought_acc))
            } else {
                None
            }
        }
        "anthropic" => {
            // Anthropic 的文本是通过 content_block_delta{delta.type=text_delta}
            // 流式发送的；工具调用则是先来一个 content_block_start{content_block.type=tool_use}
            // （携带 id+name，input 为空），后面跟着一个或多个
            // content_block_delta{delta.type=input_json_delta} 事件（携带 input
            // 对象的 `partial_json` 片段，需要按 `index` 拼接，跟 OpenAI 的参数
            // 片段拼接方式一样）。这一轮真正的流结束信号是 `message_stop` 事件，
            // 而不是 `[DONE]` 哨兵值。
            match json.get("type").and_then(|t| t.as_str()) {
                Some("content_block_delta") => {
                    let index = json.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as u32;
                    let delta = json.get("delta")?;
                    match delta.get("type").and_then(|t| t.as_str()) {
                        Some("text_delta") => delta
                            .get("text")
                            .and_then(|t| t.as_str())
                            .map(|s| StreamContent::Text(s.to_string())),
                        // Extended Thinking 的思考增量。除了发给前端展示，调用方
                        // 还会把它拼进对应索引的思考块里，这样收齐的块可以原样
                        // 回传（见 StreamContent::ThinkingBlockStart 的说明）。
                        Some("thinking_delta") => delta
                            .get("thinking")
                            .and_then(|t| t.as_str())
                            .filter(|s| !s.is_empty())
                            .map(|s| StreamContent::Thinking(s.to_string())),
                        // 思考块签名：在块的末尾分片到达（Fable 5 这类模型
                        // thinking 文本恒为空，推理全在 signature 里）。
                        Some("signature_delta") => delta
                            .get("signature")
                            .and_then(|t| t.as_str())
                            .filter(|s| !s.is_empty())
                            .map(|s| StreamContent::ThinkingSignature {
                                index,
                                signature: s.to_string(),
                            }),
                        Some("input_json_delta") => {
                            let fragment = delta
                                .get("partial_json")
                                .and_then(|t| t.as_str())
                                .unwrap_or("")
                                .to_string();
                            Some(StreamContent::ToolCallDeltas(vec![ToolCallDelta {
                                index,
                                id: None,
                                name: None,
                                arguments_fragment: Some(fragment),
                            }]))
                        }
                        _ => None,
                    }
                }
                Some("content_block_start") => {
                    let index = json.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as u32;
                    let block = json.get("content_block")?;
                    match block.get("type").and_then(|t| t.as_str()) {
                        Some("tool_use") => {
                            let id = block.get("id").and_then(|t| t.as_str()).map(|s| s.to_string());
                            let name = block.get("name").and_then(|t| t.as_str()).map(|s| s.to_string());
                            Some(StreamContent::ToolCallDeltas(vec![ToolCallDelta {
                                index,
                                id,
                                name,
                                arguments_fragment: None,
                            }]))
                        }
                        // 思考块开头：thinking 文本可能是空的（推理藏在签名里），
                        // 也要照样建块——丢掉它等于丢掉这一段推理。
                        Some("thinking") | Some("redacted_thinking") => {
                            Some(StreamContent::ThinkingBlockStart {
                                index,
                                block: block.clone(),
                            })
                        }
                        _ => None,
                    }
                }
                // 块结束：thinking 块到这里才算收齐（文本 + signature）。
                Some("content_block_stop") => {
                    let index = json.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as u32;
                    Some(StreamContent::ThinkingBlockStop { index })
                }
                Some("message_stop") => Some(StreamContent::Done),
                _ => None,
            }
        }
        _ => {
            // OpenAI 格式
            if let Some(usage) = parse_openai_usage(&json) {
                return Some(StreamContent::Usage(usage));
            }
            if let Some(choices) = json["choices"].as_array() {
                if let Some(first_choice) = choices.first() {
                    let delta = &first_choice["delta"];

                    // 必须先看 tool_calls、再看 content：Ollama 等实现会在携带
                    // tool_calls 的 chunk 里同时带上 `"content": ""`（OpenAI 官方
                    // 是 null）。如果先按 content 分支处理，空字符串照样命中
                    // as_str()，同一个 chunk 里的 tool_calls 就被整个吞掉——
                    // 表现为模型明明发起了工具调用，前端却毫无反应、收到空回复。
                    if let Some(tool_calls) = delta["tool_calls"].as_array() {
                        // OpenAI 是增量流式发送工具调用的：某个 `index` 的第一个
                        // delta 携带 `id` + `function.name`，之后同一个 `index`
                        // 的后续每个 delta 只携带 `function.arguments` 的一个片段
                        // （id/name 不再出现——不过有些 OpenAI 兼容的 provider，比如
                        // SiliconFlow，发的是 `""` 而不是直接省略/置 null，所以这里
                        // 必须把空字符串归一化成"不存在"，否则会把第一个 delta 里
                        // 积累的真实值覆盖掉）。这里的每个 delta 都只是一次局部更新，
                        // 不是完整的工具调用——调用方必须在整个流里按 `index` 把
                        // 片段拼接起来。
                        let deltas: Vec<_> = tool_calls.iter().filter_map(|call| {
                            let index = call["index"].as_u64()? as u32;
                            let id = call["id"].as_str().filter(|s| !s.is_empty()).map(|s| s.to_string());
                            let name = call["function"]["name"].as_str().filter(|s| !s.is_empty()).map(|s| s.to_string());
                            let arguments_fragment = call["function"]["arguments"].as_str().map(|s| s.to_string());
                            Some(ToolCallDelta { index, id, name, arguments_fragment })
                        }).collect();

                        if !deltas.is_empty() {
                            return Some(StreamContent::ToolCallDeltas(deltas));
                        }
                    }

                    if let Some(content) = delta["content"].as_str() {
                        if !content.is_empty() {
                            return Some(StreamContent::Text(content.to_string()));
                        }
                    }

                    // 思考型模型的思考增量：DeepSeek/SiliconFlow 系用
                    // reasoning_content，Ollama 用 reasoning。这类 chunk 的
                    // content 恒为空串/null——丢弃它们的话，思考占比高的模型
                    // （比如 Ollama 上的 qwen3.5）在用户看来就是等了半分钟
                    // 收到一条空回复。单独作为思考过程转发，不混入正文。
                    if let Some(reasoning) = delta["reasoning_content"]
                        .as_str()
                        .or_else(|| delta["reasoning"].as_str())
                    {
                        if !reasoning.is_empty() {
                            return Some(StreamContent::Thinking(reasoning.to_string()));
                        }
                    }
                }
            }
            None
        }
    }
}

#[derive(Debug)]
pub(crate) enum StreamContent {
    Text(String),
    /// 思考型模型的思考过程增量（reasoning/reasoning_content/thinking_delta）
    Thinking(String),
    /// Anthropic 思考块开始。`block` 是 `content_block_start` 里那一块原文：
    /// `thinking` 块的块头（thinking 文本可能为空、signature 可能为空），
    /// 或者 `redacted_thinking` 块（加密内容已经在 data 里，整块一次到位）。
    ThinkingBlockStart {
        index: u32,
        block: serde_json::Value,
    },
    /// Anthropic 思考块的签名增量（`signature_delta`）。签名是分片到达的，
    /// 必须按顺序拼进对应块的 `signature` 字段，否则回传时会被判为非法块。
    ThinkingSignature { index: u32, signature: String },
    /// Anthropic 思考块结束（`content_block_stop`），此时该块已经收齐，
    /// 可以整块交给前端保存。
    ThinkingBlockStop { index: u32 },
    ToolCallDeltas(Vec<ToolCallDelta>),
    Usage(TokenUsage),
    Done,
}

pub(crate) fn parse_openai_usage(json: &serde_json::Value) -> Option<TokenUsage> {
    let usage = json.get("usage")?;
    Some(TokenUsage {
        prompt_tokens: usage.get("prompt_tokens")?.as_u64()?,
        completion_tokens: usage.get("completion_tokens")?.as_u64()?,
        total_tokens: usage.get("total_tokens")?.as_u64()?,
    })
}

/// 从 SSE 事件里取出 token 用量（Anthropic / Gemini）。
///
/// OpenAI 形状的用量在 `parse_sse_line` 里处理；这两家则不能那么做：
/// Anthropic 的 `message_start` / `message_delta` 只带用量、不带内容，而 Gemini
/// 的 `usageMetadata` 往往和最后一段正文出现在同一帧里——如果让用量解析去
/// 「抢占」这一帧，最后一段正文就丢了。所以单独走一条旁路。
pub(crate) fn parse_usage_event(provider: &str, line: &str) -> Option<TokenUsage> {
    let data = line.strip_prefix("data: ")?;
    if data == "[DONE]" {
        return None;
    }
    let json: serde_json::Value = serde_json::from_str(data).ok()?;
    match provider {
        "anthropic" => match json.get("type").and_then(|t| t.as_str())? {
            // message_start 给出输入侧用量（含缓存读写），message_delta 给出
            // 截至当时的累计输出用量，两者合起来才是这次请求的总量。
            "message_start" => {
                let usage = json.get("message")?.get("usage")?;
                Some(TokenUsage {
                    prompt_tokens: anthropic_input_tokens(usage),
                    completion_tokens: usage
                        .get("output_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0),
                    total_tokens: 0,
                })
            }
            "message_delta" => Some(TokenUsage {
                prompt_tokens: 0,
                completion_tokens: json
                    .get("usage")?
                    .get("output_tokens")
                    .and_then(|v| v.as_u64())?,
                total_tokens: 0,
            }),
            _ => None,
        },
        "google" => {
            let meta = json.get("usageMetadata")?;
            let prompt = meta.get("promptTokenCount").and_then(|v| v.as_u64())?;
            let completion = meta
                .get("candidatesTokenCount")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            Some(TokenUsage {
                prompt_tokens: prompt,
                completion_tokens: completion,
                total_tokens: meta
                    .get("totalTokenCount")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(prompt + completion),
            })
        }
        _ => None,
    }
}

/// 从 SSE 事件里取出本轮停止原因。
///
/// 三家字段名与位置都不同，而且都可能和内容同帧到达，所以和用量一样走旁路：
/// - OpenAI：`choices[].finish_reason`（中间块是 null，只有最后一块有值）
/// - Anthropic：`message_delta.delta.stop_reason`
/// - Gemini：`candidates[].finishReason`
pub(crate) fn parse_stop_reason(provider: &str, line: &str) -> Option<String> {
    let data = line.strip_prefix("data: ")?;
    if data == "[DONE]" {
        return None;
    }
    let json: serde_json::Value = serde_json::from_str(data).ok()?;
    let reason = match provider {
        "anthropic" => {
            if json.get("type").and_then(|t| t.as_str()) != Some("message_delta") {
                return None;
            }
            json.get("delta")?.get("stop_reason")
        }
        "google" => json
            .get("candidates")
            .and_then(|c| c.as_array())?
            .first()?
            .get("finishReason"),
        _ => json
            .get("choices")
            .and_then(|c| c.as_array())?
            .first()?
            .get("finish_reason"),
    }?;
    reason
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// 停止原因是否意味着「这一轮没正常结束」：达到输出上限、上下文超长、被安全
/// 策略拦截，或模型拒答。这些情况下正文即使看起来完整，也不该当作正常收尾。
pub(crate) fn stop_reason_is_incomplete(reason: Option<&str>) -> bool {
    matches!(
        reason.map(|r| r.to_ascii_uppercase()).as_deref(),
        Some(
            "LENGTH"
                | "MAX_TOKENS"
                | "MODEL_CONTEXT_WINDOW_EXCEEDED"
                | "CONTINUATION"
                | "CONTENT_FILTER"
                | "REFUSAL"
                | "SAFETY"
                | "RECITATION"
                | "BLOCKLIST"
                | "PROHIBITED_CONTENT"
                | "SPII"
                | "IMAGE_SAFETY"
                | "IMAGE_PROHIBITED_CONTENT"
                | "IMAGE_RECITATION"
                | "ESCALATION"
                | "PUP_LIMITED_DISABLED"
        )
    )
}

/// 把停止原因友好化显示
pub(crate) fn stop_reason_notice(reason: &str) -> String {
    match reason.to_ascii_uppercase().as_str() {
        "LENGTH" | "MAX_TOKENS" => "已达到模型输出上限，回答被截断".to_string(),
        "MODEL_CONTEXT_WINDOW_EXCEEDED" => "上下文超出模型窗口，回答被截断".to_string(),
        "CONTINUATION" => "本次生成未完成，回答被截断".to_string(),
        "CONTENT_FILTER" | "REFUSAL" => "模型拒绝继续生成这段内容".to_string(),
        "SAFETY" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII" | "RECITATION"
        | "IMAGE_SAFETY" | "IMAGE_PROHIBITED_CONTENT" | "IMAGE_RECITATION" | "ESCALATION"
        | "PUP_LIMITED_DISABLED" => "内容被服务商的安全策略拦截".to_string(),
        other => format!("模型未正常结束（{}）", other),
    }
}

/// Anthropic 的输入 token 总数 = input_tokens + 缓存写入 + 缓存读取（官方对
/// `usage` 的定义，缓存部分单独计费但同属输入）。
pub(crate) fn anthropic_input_tokens(usage: &serde_json::Value) -> u64 {
    [
        "input_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
    ]
    .iter()
    .filter_map(|key| usage.get(*key).and_then(|v| v.as_u64()))
    .sum()
}

/// 合并 Anthropic 分两帧到达的用量：输入相加，输出取累计最大值（message_delta
/// 给的是累计值，不是增量）。`total_tokens` 由两者相加得出。
pub(crate) fn merge_usage(total: &mut Option<TokenUsage>, usage: TokenUsage) {
    match total {
        Some(sum) => {
            sum.prompt_tokens += usage.prompt_tokens;
            sum.completion_tokens = sum.completion_tokens.max(usage.completion_tokens);
            sum.total_tokens = sum.prompt_tokens + sum.completion_tokens;
        }
        None => {
            *total = Some(TokenUsage {
                prompt_tokens: usage.prompt_tokens,
                completion_tokens: usage.completion_tokens,
                total_tokens: usage.prompt_tokens + usage.completion_tokens,
            })
        }
    }
}

/// 流式工具调用的一个片段，以 `index` 为键。`id`/`name` 只出现在某个 index
/// 的第一个片段里；`arguments_fragment` 必须把同一个 index 下的所有片段
/// 依次拼接起来。
#[derive(Debug)]
pub(crate) struct ToolCallDelta {
    pub index: u32,
    pub id: Option<String>,
    pub name: Option<String>,
    pub arguments_fragment: Option<String>,
}

/// 已经完整拼接好、可以直接执行的工具调用。
#[derive(Debug, Clone)]
pub(crate) struct ToolCall {
    pub id: String,
    pub function: ToolFunction,
}

#[derive(Debug, Clone)]
pub(crate) struct ToolFunction {
    pub name: String,
    pub arguments: String,
}

/// 流还在进行中时，用于累积单个工具调用各片段的累加器。`id`/`name` 只会
/// 出现一次；`arguments` 是把这个 index 收到的所有片段按顺序拼接起来构建的。
#[derive(Debug, Default)]
pub(crate) struct PartialToolCall {
    pub id: Option<String>,
    pub name: Option<String>,
    pub arguments: String,
}

/// 一轮流式请求（首轮请求，或工具调用之后的续写请求）读完后的产出。
#[derive(Debug, Default)]
pub(crate) struct StreamedTurn {
    /// 这一轮流出的正文（不含思考过程）。模型常会在发起工具调用的同时先说
    /// 一段话，这段话必须保留：既要显示给用户，也要在下一轮请求里作为它自己
    /// 说过的话带回去。
    pub text: String,
    /// 这一轮模型要求执行的工具调用。为空说明这一轮就是最终回答。
    pub tool_calls: Vec<ToolCall>,
    /// 服务端在流末尾回报的 token 用量（不是每家 provider 都会回报）。
    pub usage: Option<TokenUsage>,
    /// 这一轮是否收到过思考增量。部分思考型模型续写时正文为空、只有思考，
    /// 这种情况不能当成"模型什么都没返回"。
    pub saw_thinking: bool,
    /// Anthropic 已收齐的思考块（原始内容和签名），仅用于工具续写时回传。
    pub thinking_blocks: Vec<serde_json::Value>,
    /// 服务端给出的停止原因原文（OpenAI 的 `finish_reason`、Anthropic 的
    /// `stop_reason`、Gemini 的 `finishReason`）。用来判断这次回复是正常结束
    /// 还是被输出上限/安全策略截断。
    pub stop_reason: Option<String>,
}

#[derive(Debug)]
pub(crate) enum StreamedTurnEnd {
    Finished(StreamedTurn),
    /// 用户在流进行期间点了"停止"。
    Cancelled,
}

/// 流读取过程中需要立刻转发给界面的增量。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TurnDelta {
    Text(String),
    Thinking(String),
    ThinkingBlock(serde_json::Value),
}

/// 把一批工具调用片段并入累加器。
///
/// OpenAI/Anthropic 的片段以 `index` 标识同一个调用，`id`/`name` 只在该 index
/// 的第一个片段出现，`arguments` 要按序拼接。Gemini 则不同：每个 chunk 里的
/// `index` 都是从 0 开始的 part 序号，每个调用的 id/name/args 一次给全，而且
/// 每个调用都带一个全新的 id——同一个 index 上出现不同的 id，就说明是另一个
/// 调用，必须另起一格，否则两个调用的参数会被拼成一段非法 JSON。
pub(crate) fn accumulate_tool_deltas(
    acc: &mut std::collections::BTreeMap<u32, PartialToolCall>,
    deltas: Vec<ToolCallDelta>,
) {
    for delta in deltas {
        let mut index = delta.index;
        if let (Some(new_id), Some(existing)) = (delta.id.as_ref(), acc.get(&index)) {
            if existing.id.as_ref().is_some_and(|old| old != new_id) {
                index = acc.keys().next_back().map_or(0, |max| max + 1);
            }
        }
        let entry = acc.entry(index).or_default();
        if let Some(id) = delta.id {
            entry.id = Some(id);
        }
        if let Some(name) = delta.name {
            entry.name = Some(name);
        }
        if let Some(fragment) = delta.arguments_fragment {
            entry.arguments.push_str(&fragment);
        }
    }
}

/// 把累加器收尾成可以直接执行的工具调用。没有参数的工具，各家 provider 流出
/// 来的 arguments 都是空串，统一规整成 `{}`——空串既不是合法 JSON，原样回传给
/// 部分 provider 还会被拒收。
pub(crate) fn finish_tool_calls(acc: std::collections::BTreeMap<u32, PartialToolCall>) -> Vec<ToolCall> {
    acc.into_values()
        .filter_map(|p| {
            Some(ToolCall {
                id: p.id?,
                function: ToolFunction {
                    name: p.name?,
                    arguments: if p.arguments.trim().is_empty() { "{}".to_string() } else { p.arguments },
                },
            })
        })
        .collect()
}

/// 处理一行完整的 SSE 文本。返回 `true` 表示这一轮已经收到明确的结束信号。
pub(crate) fn apply_sse_line(
    provider: &str,
    line: &str,
    turn: &mut StreamedTurn,
    acc: &mut std::collections::BTreeMap<u32, PartialToolCall>,
    thinking_acc: &mut ThinkingBlockAccumulator,
    on_delta: &mut (dyn FnMut(TurnDelta) + Send),
) -> bool {
    // 用量旁路：Anthropic / Gemini 的用量事件可能在内容帧之外（也可能与最后
    // 一段正文同帧），所以先单独取一次，再照常解析内容。
    if let Some(usage) = parse_usage_event(provider, line) {
        if provider == "anthropic" {
            merge_usage(&mut turn.usage, usage);
        } else {
            turn.usage = Some(usage);
        }
    }
    // 停止原因同样是旁路：OpenAI 的最后一块常带空 delta，Gemini 则和正文同帧。
    if let Some(reason) = parse_stop_reason(provider, line) {
        turn.stop_reason = Some(reason);
    }
    match parse_sse_line(provider, line) {
        Some(StreamContent::Text(text)) => {
            turn.text.push_str(&text);
            on_delta(TurnDelta::Text(text));
            false
        }
        Some(StreamContent::Thinking(text)) => {
            turn.saw_thinking = true;
            thinking_acc.append_text(&text);
            on_delta(TurnDelta::Thinking(text));
            false
        }
        Some(StreamContent::ThinkingBlockStart { index, block }) => {
            thinking_acc.start(index, block);
            false
        }
        Some(StreamContent::ThinkingSignature { index, signature }) => {
            thinking_acc.append_signature(index, &signature);
            false
        }
        Some(StreamContent::ThinkingBlockStop { index }) => {
            if let Some(block) = thinking_acc.finish(index) {
                if acc.is_empty() {
                    turn.thinking_blocks.push(block.clone());
                }
                on_delta(TurnDelta::ThinkingBlock(block));
            }
            false
        }
        Some(StreamContent::ToolCallDeltas(deltas)) => {
            accumulate_tool_deltas(acc, deltas);
            false
        }
        Some(StreamContent::Usage(usage)) => {
            turn.usage = Some(usage);
            false
        }
        Some(StreamContent::Done) => true,
        None => false,
    }
}

/// 读完一个 SSE 响应：正文/思考增量通过 `on_delta` 实时交出，工具调用片段在
/// 内部累加，流结束（收到结束信号，或者像 Google 那样直接关闭连接）后一并返回。
///
/// 按字节缓冲、遇到换行才整行解码：一个多字节字符（比如汉字）可能恰好被拆
/// 在两个网络分片之间，按分片逐个解码会把它变成乱码。
pub(crate) async fn read_turn_stream(
    provider: &str,
    response: reqwest::Response,
    cancel_token: &CancellationToken,
    on_delta: &mut (dyn FnMut(TurnDelta) + Send),
) -> Result<StreamedTurnEnd, LLMError> {
    let mut stream = response.bytes_stream();
    let mut buffer: Vec<u8> = Vec::new();
    let mut turn = StreamedTurn::default();
    let mut acc: std::collections::BTreeMap<u32, PartialToolCall> = std::collections::BTreeMap::new();
    let mut thinking_acc = ThinkingBlockAccumulator::default();

    'read: loop {
        tokio::select! {
            _ = cancel_token.cancelled() => return Ok(StreamedTurnEnd::Cancelled),
            chunk = stream.next() => match chunk {
                Some(Ok(bytes)) => {
                    buffer.extend_from_slice(&bytes);
                    while let Some(pos) = buffer.iter().position(|b| *b == b'\n') {
                        let raw: Vec<u8> = buffer.drain(..=pos).collect();
                        let line = String::from_utf8_lossy(&raw);
                        let line = line.trim();
                        if line.is_empty() {
                            continue;
                        }
                        if apply_sse_line(provider, line, &mut turn, &mut acc, &mut thinking_acc, on_delta) {
                            break 'read;
                        }
                    }
                }
                Some(Err(e)) => return Err(LLMError::StreamError(e.to_string())),
                None => {
                    // 流结束了，但最后一行可能没有换行；Google 也从不发明确的结束信号。
                    let line = String::from_utf8_lossy(&buffer).trim().to_string();
                    if !line.is_empty() {
                        apply_sse_line(provider, &line, &mut turn, &mut acc, &mut thinking_acc, on_delta);
                    }
                    break 'read;
                }
            }
        }
    }

    for block in thinking_acc.take_pending() {
        if acc.is_empty() {
            turn.thinking_blocks.push(block.clone());
        }
        on_delta(TurnDelta::ThinkingBlock(block));
    }
    turn.tool_calls = finish_tool_calls(acc);
    Ok(StreamedTurnEnd::Finished(turn))
}

/// 发出一个流式请求并读完整个响应。流式请求只设读间隔超时、不设总时长
/// （见 `create_streaming_http_client`），所以工具调用之后的续写即使要想很久，
/// 只要还在吐数据就不会被掐断。
///
/// 用户点"停止"时（无论正在等响应头还是正在读流）都返回 `Cancelled`，而不是
/// 报错——这和首轮流被取消时的表现一致。
pub(crate) async fn run_streaming_request(
    provider: &str,
    url: &str,
    body: &serde_json::Value,
    api_key: &str,
    retry_count: u32,
    retry_interval_secs: u32,
    cancel_token: &CancellationToken,
    on_delta: &mut (dyn FnMut(TurnDelta) + Send),
) -> Result<StreamedTurnEnd, LLMError> {
    let client = create_streaming_http_client(url)?;
    let headers = build_headers(provider, api_key);
    let request_builder = client.post(url).headers(headers).json(body);
    let response = match send_with_retry(&request_builder, retry_count, retry_interval_secs, Some(cancel_token)).await {
        Ok(response) => response,
        Err(_) if cancel_token.is_cancelled() => return Ok(StreamedTurnEnd::Cancelled),
        Err(e) => return Err(e),
    };
    read_turn_stream(provider, response, cancel_token, on_delta).await
}

pub(crate) fn emit_stream_chunk(app_handle: &AppHandle, request: &SendMessageRequest, message_id: &str, content: String, is_thinking: bool, done: bool) {
    let _ = app_handle.emit("stream-chunk", StreamChunk {
        session_id: request.session_id.clone(),
        message_id: message_id.to_string(),
        content,
        is_thinking,
        done,
        thinking_block: None,
        stop_reason: None,
    });
}

/// 发出终止块。`stop_reason` 只有在这里才有意义——前端据此提示「回复被截断」
/// 或「被安全策略拦截」，而不是把半截回答当成功。
pub(crate) fn emit_stream_done(
    app_handle: &AppHandle,
    request: &SendMessageRequest,
    message_id: &str,
    stop_reason: Option<String>,
) {
    let _ = app_handle.emit("stream-chunk", StreamChunk {
        session_id: request.session_id.clone(),
        message_id: message_id.to_string(),
        content: String::new(),
        is_thinking: false,
        done: true,
        thinking_block: None,
        stop_reason,
    });
}

/// 带界面事件转发的 `run_streaming_request`：正文/思考增量立刻通过
/// `stream-chunk` 发给前端。`separate_text` 为 true 表示这条回复里前面已经
/// 有过正文（工具调用之前的开场白），本轮的第一段正文前补一个段落分隔，免得
/// 落库后的正文把两轮话直接粘在一起。
pub(crate) async fn stream_turn(
    app_handle: &AppHandle,
    request: &SendMessageRequest,
    message_id: &str,
    url: &str,
    body: &serde_json::Value,
    api_key: &str,
    cancel_token: &CancellationToken,
    separate_text: bool,
) -> Result<StreamedTurnEnd, LLMError> {
    let mut separator_pending = separate_text;
    let mut forward = |delta: TurnDelta| match delta {
        TurnDelta::Text(text) => {
            if std::mem::take(&mut separator_pending) {
                emit_stream_chunk(app_handle, request, message_id, "\n\n".to_string(), false, false);
            }
            emit_stream_chunk(app_handle, request, message_id, text, false, false);
        }
        TurnDelta::Thinking(text) => emit_stream_chunk(app_handle, request, message_id, text, true, false),
        TurnDelta::ThinkingBlock(block) => {
            let mut ignored = Vec::new();
            emit_thinking_block(
                app_handle,
                &request.session_id,
                message_id,
                block,
                &mut ignored,
                false,
            );
        }
    };
    run_streaming_request(
        &request.provider,
        url,
        body,
        api_key,
        request.retry_count.unwrap_or(DEFAULT_LLM_RETRY_COUNT),
        request.retry_interval_secs.unwrap_or(DEFAULT_LLM_RETRY_INTERVAL_SECS),
        cancel_token,
        &mut forward,
    )
    .await
}

pub(crate) fn add_usage(total: &mut Option<TokenUsage>, usage: Option<TokenUsage>) {
    let Some(usage) = usage else { return };
    match total {
        Some(sum) => {
            sum.prompt_tokens += usage.prompt_tokens;
            sum.completion_tokens += usage.completion_tokens;
            sum.total_tokens += usage.total_tokens;
        }
        None => *total = Some(usage),
    }
}

/// Anthropic 思考块的累积器：把 `content_block_start` / `thinking_delta` /
/// `signature_delta` / `content_block_stop` 这一串事件拼成可以原样回传的完整块。
///
/// 为什么不能只存思考文本：Anthropic 要求回传的思考块「完整且未修改」，
/// `signature`（以及 `redacted_thinking` 的加密数据）都是块的一部分，缺了它
/// 请求会被直接判为非法；Fable 5 这类模型甚至 thinking 文本恒为空，推理全在
/// 签名里。所以这里只做原样累积，不重新拼装。
#[derive(Default)]
pub(crate) struct ThinkingBlockAccumulator {
    /// 已开始但还没收尾的块，以 Anthropic 的块索引为键
    pub open: std::collections::BTreeMap<u32, serde_json::Value>,
    /// 当前正在接收文本增量的块索引。Anthropic 是顺序发块的（一个块结束
    /// 后下一个才开始），所以一个 Option 就够。
    pub current: Option<u32>,
}

impl ThinkingBlockAccumulator {
    pub(crate) fn start(&mut self, index: u32, block: serde_json::Value) {
        self.open.insert(index, block);
        self.current = Some(index);
    }

    /// 把思考文本增量拼进当前块
    pub(crate) fn append_text(&mut self, text: &str) {
        let Some(index) = self.current else { return };
        let Some(block) = self.open.get_mut(&index) else { return };
        let merged = format!(
            "{}{}",
            block.get("thinking").and_then(|t| t.as_str()).unwrap_or(""),
            text
        );
        block["thinking"] = serde_json::json!(merged);
    }

    /// 把签名增量拼进指定块（签名在块末尾分片到达）
    pub(crate) fn append_signature(&mut self, index: u32, signature: &str) {
        let Some(block) = self.open.get_mut(&index) else { return };
        let merged = format!(
            "{}{}",
            block.get("signature").and_then(|s| s.as_str()).unwrap_or(""),
            signature
        );
        block["signature"] = serde_json::json!(merged);
    }

    /// 块收尾（`content_block_stop`），返回已经收齐、可以发出的块
    pub(crate) fn finish(&mut self, index: u32) -> Option<serde_json::Value> {
        if self.current == Some(index) {
            self.current = None;
        }
        self.open.remove(&index)
    }

    /// 取走还没收尾的块（服务商没发 stop 时用），按块索引顺序返回
    pub(crate) fn take_pending(&mut self) -> Vec<serde_json::Value> {
        std::mem::take(&mut self.open).into_values().collect()
    }
}

/// 把一个已经收齐的 Anthropic 思考块发给前端，并记进本轮的块列表。
/// 发的是块的原始 JSON：前端只负责原样暂存，回传时也原样送回。
///
/// `record_in_turn` 为 false 时只发给前端、不进「随工具调用回传」的集合：
/// 开了交错思考（interleaved thinking）时，同一个助手消息里会是
/// 思考块、tool_use、思考块、tool_use 这样的交错结构，而本应用回传工具调用
/// 时是先所有思考块、再所有 tool_use——把第一条 tool_use 之后的思考块挪到
/// 它前面，等于把块序列重排，反而会被判为非法。所以只回传第一条 tool_use
/// 之前那一段（丢掉末尾的块是官方明确允许的：可以去掉开头、结尾或全部，
/// 只要留下的是一段连续序列），准确的重排留给以后真正建出 tool_use 结构时再做。
pub(crate) fn emit_thinking_block(
    app_handle: &AppHandle,
    session_id: &str,
    message_id: &str,
    block: serde_json::Value,
    turn_blocks: &mut Vec<serde_json::Value>,
    record_in_turn: bool,
) {
    let _ = app_handle.emit("stream-chunk", StreamChunk {
        session_id: session_id.to_string(),
        message_id: message_id.to_string(),
        content: String::new(),
        is_thinking: false,
        done: false,
        thinking_block: Some(block.clone()),
        stop_reason: None,
    });
    if record_in_turn {
        turn_blocks.push(block);
    }
}

// 流式发送消息命令
