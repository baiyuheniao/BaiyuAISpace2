// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 思考块与各家推理字段的提取

use super::*;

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
