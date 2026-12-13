// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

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

// ============ 子模块 ============
//
// - transport: reqwest 客户端、重试、总超时
// - sse: SSE 行解析（正文/思考/用量/结束原因）
// - usage: 用量合并与结束原因文案
// - emit: 向前端推送流式增量与思考块

mod emit;
mod sse;
mod transport;
mod usage;

pub(crate) use emit::*;
pub(crate) use sse::*;
pub(crate) use transport::*;
pub(crate) use usage::*;
