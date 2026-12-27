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
        "anthropic" => providers::anthropic::response_stop_reason(&json),
        "google" => providers::google::response_stop_reason(&json),
        _ => providers::openai::response_stop_reason(&json),
    };

    let (outcome, thinking) = match provider {
        "anthropic" => providers::anthropic::parse_response(&json),
        "google" => providers::google::parse_response(&json),
        _ => providers::openai::parse_response(&json, allow_reasoning_fallback),
    };
    Ok(TurnResult { outcome, thinking, stop_reason })
}
