// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 把流式增量与思考块推给前端

use super::*;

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
