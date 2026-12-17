// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 各家服务商 SSE 行的解析：正文/思考增量、用量、结束原因

use super::*;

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
        "google" => providers::google::parse_line(&json),
        "anthropic" => providers::anthropic::parse_line(&json),
        _ => providers::openai::parse_line(&json),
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
        "anthropic" => providers::anthropic::parse_usage(&json),
        "google" => providers::google::parse_usage(&json),
        _ => None,
    }
}

/// 从 SSE 事件里取出本轮停止原因（OpenAI / Anthropic / Gemini 字段各不相同）。
pub(crate) fn parse_stop_reason(provider: &str, line: &str) -> Option<String> {
    let data = line.strip_prefix("data: ")?;
    if data == "[DONE]" {
        return None;
    }
    let json: serde_json::Value = serde_json::from_str(data).ok()?;
    let reason = match provider {
        "anthropic" => providers::anthropic::stop_reason_value(&json),
        "google" => providers::google::stop_reason_value(&json),
        _ => providers::openai::stop_reason_value(&json),
    }?;
    reason
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}
