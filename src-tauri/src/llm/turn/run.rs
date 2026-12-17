// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 一次工具循环回合的执行（含取消）

use super::*;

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
