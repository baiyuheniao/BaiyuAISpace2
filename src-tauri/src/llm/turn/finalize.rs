// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 一轮结束后的收尾：产出正文、上报用量

use super::*;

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
