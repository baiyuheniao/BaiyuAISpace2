// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

pub(crate) const HAS_THINKING_SWITCH: bool = true;
pub(crate) const SUPPORTS_PASSTHROUGH: bool = true;

pub(crate) fn build_stream_body(
    messages: &[ChatMessage],
    model: &str,
    tools: &[MCPTool],
    enable_thinking: bool,
    max_tokens: Option<u32>,
    pass_thinking: bool,
) -> serde_json::Value {
    let system_msg = messages.iter().find(|m| m.role == "system").map(|m| m.content.clone());

    let non_system: Vec<&ChatMessage> = messages.iter().filter(|m| m.role != "system").collect();
    // Prompt caching：把「最新一条消息之前的那条消息」标记为缓存断点。
    // 断点及其之前的内容都会在服务端被缓存，这样随着对话变长，每次请求
    // 只需为最新这一轮全价付费，而不用把整段历史都重新处理一遍。
    // 如果还没有真正的历史（只有第一条消息），就没什么好缓存的，跳过。
    let cache_breakpoint_idx = non_system.len().checked_sub(2);

    let msgs: Vec<_> = non_system
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let role = if m.role == "assistant" { "assistant" } else { "user" };
            let mut blocks: Vec<serde_json::Value> = if role == "user" && !m.images.is_empty() {
                // Anthropic 的图片格式：source.media_type 和 source.data 是分开的字段（不是 data URL）
                let mut b: Vec<serde_json::Value> = m.images.iter().map(|img| serde_json::json!({
                    "type": "image",
                    "source": { "type": "base64", "media_type": img.media_type, "data": img.data }
                })).collect();
                if !m.content.is_empty() {
                    b.push(serde_json::json!({"type": "text", "text": m.content}));
                }
                b
            } else if role == "assistant" && pass_thinking {
                // 历史思考内容回传：思考块原文在前，文本在后
                let blocks = anthropic_assistant_blocks(m, true);
                if blocks.is_empty() {
                    vec![serde_json::json!({"type": "text", "text": m.content})]
                } else {
                    blocks
                }
            } else {
                vec![serde_json::json!({"type": "text", "text": m.content})]
            };

            if cache_breakpoint_idx == Some(i) {
                if let Some(last_block) = blocks.last_mut() {
                    last_block["cache_control"] = serde_json::json!({"type": "ephemeral"});
                }
            }

            serde_json::json!({"role": role, "content": blocks})
        })
        .collect();

    // max_tokens 对 Anthropic 的 Messages API 是必填字段（不像这里其他
    // provider 那样可以直接省略），所以哪怕用户没填，也得给一个具体数值。
    // 32000 足够覆盖一段较长的回答，又不会超出模型输出 token 的上限被拒绝
    // （注意：这个上限比 200K 的*上下文*窗口小得多——如果天真地直接拿
    // 上下文大小当默认值，这里会直接 400）。
    //
    // 开启 thinking 时，这个上限必须超过它自己的 budget；具体到旧版
    // budget_tokens 格式，上限必须超过 8000，所以只要用户值搭配了
    // legacy thinking，就不能低于 9000。
    let is_legacy_thinking = enable_thinking
        && (model.contains("claude-3") || model.contains("4-5") || model.contains("4.5"));
    let default_max: u32 = 32000;
    let max_tokens_val = match max_tokens {
        Some(v) if is_legacy_thinking => v.max(9000),
        Some(v) => v,
        None => default_max,
    };
    let mut body = serde_json::json!({
        "model": model,
        "messages": msgs,
        "max_tokens": max_tokens_val,
        "stream": true,
    });

    if enable_thinking {
        body["thinking"] = anthropic_thinking_config(model, pass_thinking);
    }

    if let Some(sys) = system_msg {
        // 对同一个 Agent/Skill 配置来说，system prompt 每次请求都完全一样，
        // 所以它是最值得缓存的内容——始终标记它。
        body["system"] = serde_json::json!([{
            "type": "text",
            "text": sys,
            "cache_control": {"type": "ephemeral"}
        }]);
    }

    if !tools.is_empty() {
        let tools_json: Vec<_> = tools
            .iter()
            .map(|tool| {
                serde_json::json!({
                    "name": tool.name,
                    "description": tool.description,
                    "input_schema": tool.input_schema,
                })
            })
            .collect();
        body["tools"] = serde_json::json!(tools_json);
    }

    body
}

pub(crate) fn build_run_turn_body(
    native_messages: &[serde_json::Value],
    model: &str,
    tools: &[MCPTool],
    system_prompt: Option<&str>,
    max_tokens: Option<u32>,
    enable_thinking: bool,
    pass_thinking: bool,
) -> serde_json::Value {
    // 和 build_stream_request_body 一样的原因：max_tokens 对 Anthropic
    // 是必填字段，而且 legacy thinking 需要上限超过它自己 8000 token
    // 的 budget。
    let is_legacy_thinking =
        enable_thinking && (model.contains("claude-3") || model.contains("4-5") || model.contains("4.5"));
    let max_tokens_val = match max_tokens {
        Some(v) if is_legacy_thinking => v.max(9000),
        Some(v) => v,
        None => 32000,
    };

    // Prompt caching：把倒数第二条消息的最后一个 content block 标记为
    // 缓存断点，策略和流式路径一样——断点及之前的内容都会在服务端被
    // 缓存，这样随着对话变长，每次只需为最新一轮全价付费。
    // `native_messages` 本身已经会随轮次在原地增长
    // （见 `append_tool_round`/`append_text_reply`），所以这里是每次
    // 唤醒内的每次调用都重新计算一遍，和流式路径每次请求都重新计算
    // 是同样的做法。
    let cache_breakpoint_idx = native_messages.len().checked_sub(2);
    let msgs: Vec<serde_json::Value> = native_messages
        .iter()
        .enumerate()
        .map(|(i, m)| {
            if cache_breakpoint_idx != Some(i) {
                return m.clone();
            }
            let mut m = m.clone();
            match m.get("content") {
                // 普通字符串内容（常见于 build_native_messages/
                // append_text_reply 生成的消息）——包装成单个文本块，
                // 这样 cache_control 才有地方可挂；Anthropic 两种形状
                // 都能接受。
                Some(serde_json::Value::String(text)) => {
                    m["content"] = serde_json::json!([{
                        "type": "text", "text": text, "cache_control": {"type": "ephemeral"}
                    }]);
                }
                // 已经是 block 数组的内容（来自 append_tool_round 的
                // 一轮 tool_use/tool_result）——直接标记它的最后一个 block。
                Some(serde_json::Value::Array(_)) => {
                    if let Some(blocks) = m.get_mut("content").and_then(|c| c.as_array_mut()) {
                        if let Some(last) = blocks.last_mut() {
                            last["cache_control"] = serde_json::json!({"type": "ephemeral"});
                        }
                    }
                }
                _ => {}
            }
            m
        })
        .collect();

    let mut b = serde_json::json!({
        "model": model, "messages": msgs, "max_tokens": max_tokens_val, "stream": false,
    });
    if enable_thinking {
        b["thinking"] = anthropic_thinking_config(model, pass_thinking);
    }
    if let Some(sys) = system_prompt.filter(|s| !s.trim().is_empty()) {
        // 对同一个 Agent，system prompt 每次请求都完全一样，所以它是
        // 最值得缓存的内容——始终标记它。
        b["system"] = serde_json::json!([{ "type": "text", "text": sys, "cache_control": {"type": "ephemeral"} }]);
    }
    if !tools.is_empty() {
        let tools_json: Vec<_> = tools
            .iter()
            .map(|t| serde_json::json!({ "name": t.name, "description": t.description, "input_schema": t.input_schema }))
            .collect();
        b["tools"] = serde_json::json!(tools_json);
    }
    b
}

pub(crate) fn parse_line(json: &serde_json::Value) -> Option<StreamContent> {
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

pub(crate) fn stop_reason_value(json: &serde_json::Value) -> Option<&serde_json::Value> {
    if json.get("type").and_then(|t| t.as_str()) != Some("message_delta") {
        return None;
    }
    json.get("delta")?.get("stop_reason")
}

/// 非流式 `/v1/messages` 响应里的结束原因，直接放在顶层 `stop_reason`。
pub(crate) fn response_stop_reason(json: &serde_json::Value) -> Option<String> {
    json.get("stop_reason").and_then(|v| v.as_str()).map(str::to_string)
}

/// 非流式 `/v1/messages` 响应的正文部分：有 `tool_use` 块就是工具调用，
/// 否则取第一段 `text` 块（思考块本身不参与正文）。
pub(crate) fn parse_response(json: &serde_json::Value) -> (TurnOutcome, TurnThinking) {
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
        return (TurnOutcome::ToolCalls(calls), thinking_from_blocks(&blocks));
    }
    let text = blocks
        .iter()
        .find(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
        .and_then(|b| b.get("text"))
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_string();
    (TurnOutcome::Text(text), thinking_from_blocks(&blocks))
}

/// 从 Anthropic 的 content 块数组里拆出思考内容：思考块只取 thinking/redacted_thinking
/// （原样保留，含签名），文本则是把它们拼起来的结果（用于入库和界面）。
pub(crate) fn thinking_from_blocks(blocks: &[serde_json::Value]) -> TurnThinking {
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


/// Anthropic 的「思考块绑定」beta 头：`thinking.block_binding` 字段只有在
/// 请求带上这个 beta 值时才会被接受，否则会被当成未知字段直接 400（官方文档
/// 明确说明）。所以两者要么一起发，要么一起不发。
pub(crate) const ANTHROPIC_THINKING_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";


/// 开启思考块回传时，给 Anthropic 的请求头补上对应的 beta 值。
pub(crate) fn apply_anthropic_thinking_beta(
    provider: &str,
    headers: &mut reqwest::header::HeaderMap,
    pass_thinking: bool,
) {
    if provider != "anthropic" || !pass_thinking {
        return;
    }
    if let Ok(value) = ANTHROPIC_THINKING_BINDING_BETA.parse() {
        headers.insert("anthropic-beta", value);
    }
}


/// Anthropic 的思考配置。4.6 以上（Opus 4.6/4.7/4.8、Fable 5……）走新的
/// adaptive thinking；更早的 Claude 3.x / 4.5 系列仍然用 enabled+budget_tokens，
/// 而且在 4.7+ 上送 budget_tokens 会被 400 拒掉，所以两边不能混。
///
/// 开了思考块回传时额外挂上 block_binding：我们的 system 提示词（每轮注入的
/// 记忆召回内容）和 tools（按会话激活的 Skill 工具）都可能逐轮变化，一旦
/// 「块之前的内容」变了，Anthropic 默认会直接 400 拒掉整个请求；显式要求它
/// 丢弃失效的块而不是报错，让前缀漂移退化成“这轮拿不到旧推理”，而不是整个
/// 请求失败。
pub(crate) fn anthropic_thinking_config(model: &str, pass_thinking: bool) -> serde_json::Value {
    let is_legacy_thinking = model.contains("claude-3")
        || model.contains("4-5")
        || model.contains("4.5");
    let mut config = if is_legacy_thinking {
        serde_json::json!({ "type": "enabled", "budget_tokens": 8000 })
    } else {
        serde_json::json!({ "type": "adaptive" })
    };
    if pass_thinking {
        config["block_binding"] =
            serde_json::json!({ "prefix_mismatch_behavior": "drop_block" });
    }
    config
}


/// Anthropic 一轮工具调用的助手消息内容块：本轮思考块（只在第一轮带）+ tool_use 块。
///
/// 为什么只在第一轮带：思考块是「助手消息开头那段推理」，它属于本轮的*第一条*
/// 助手消息；在后续轮次里重复带上同一段块，等于把块序列重排/重复，Anthropic
/// 会直接判为非法。
pub(crate) fn anthropic_tool_round_assistant_blocks(
    tool_calls: &[ToolCall],
    turn_thinking_blocks: &[serde_json::Value],
    pass_thinking: bool,
    is_first_round: bool,
) -> Vec<serde_json::Value> {
    let mut blocks: Vec<serde_json::Value> = Vec::new();
    if pass_thinking && is_first_round {
        for block in turn_thinking_blocks {
            if matches!(
                block.get("type").and_then(|t| t.as_str()),
                Some("thinking") | Some("redacted_thinking")
            ) {
                blocks.push(block.clone());
            }
        }
    }
    blocks.extend(tool_calls.iter().map(|tc| {
        serde_json::json!({
            "type": "tool_use",
            "id": tc.id,
            "name": tc.function.name,
            "input": serde_json::from_str::<serde_json::Value>(&tc.function.arguments)
                .unwrap_or_else(|_| serde_json::json!({})),
        })
    }));
    blocks
}


/// Anthropic 的一条历史 assistant 消息在请求里该长什么样：先是上一轮思考块的
/// 原文（只在开启回传、并且确实保存过块时才发），然后是文本块。
///
/// 这里刻意「不」从 `thinking` 文本重新拼一个 thinking 块——Anthropic 对回传的
/// 思考块要求完整未修改，没有 signature 的块（或签名与原文不符的块）会被直接
/// 判为非法请求，所以没有原文块时就当这条消息本来就没有思考内容。
pub(crate) fn anthropic_assistant_blocks(
    message: &ChatMessage,
    pass_thinking: bool,
) -> Vec<serde_json::Value> {
    let mut blocks: Vec<serde_json::Value> = Vec::new();
    if pass_thinking {
        for block in message.thinking_blocks.iter().flatten() {
            // 只回传思考类块，别的块类型不往历史里塞
            if matches!(
                block.get("type").and_then(|t| t.as_str()),
                Some("thinking") | Some("redacted_thinking")
            ) {
                blocks.push(block.clone());
            }
        }
    }
    // 空文本块会被 Anthropic 拒掉，所以内容为空就不发文本块
    if !message.content.is_empty() {
        blocks.push(serde_json::json!({ "type": "text", "text": message.content }));
    }
    blocks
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


pub(crate) fn parse_usage(json: &serde_json::Value) -> Option<TokenUsage> {
    match json.get("type").and_then(|t| t.as_str())? {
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
    }
}

pub(crate) fn native_messages(messages: &[ChatMessage], pass_thinking: bool) -> Vec<serde_json::Value> {
    messages
        .iter()
        .filter(|m| m.role != "system")
        .map(|m| {
            let role = if m.role == "assistant" { "assistant" } else { "user" };
            if role == "user" && !m.images.is_empty() {
                let mut blocks: Vec<serde_json::Value> = m.images.iter().map(|img| serde_json::json!({
                    "type": "image",
                    "source": { "type": "base64", "media_type": img.media_type, "data": img.data }
                })).collect();
                if !m.content.is_empty() {
                    blocks.push(serde_json::json!({"type": "text", "text": m.content}));
                }
                serde_json::json!({ "role": role, "content": blocks })
            } else if role == "assistant" && pass_thinking && m.thinking_blocks.is_some() {
                let blocks = anthropic_assistant_blocks(m, true);
                if blocks.is_empty() {
                    serde_json::json!({ "role": role, "content": m.content })
                } else {
                    serde_json::json!({ "role": role, "content": blocks })
                }
            } else {
                serde_json::json!({ "role": role, "content": m.content })
            }
        })
        .collect()
}

pub(crate) fn append_tool_round(
    native_messages: &mut Vec<serde_json::Value>,
    calls: &[PendingToolCall],
    results: &[serde_json::Value],
    raw_blocks: Option<&[serde_json::Value]>,
) {
    let assistant_blocks: Vec<serde_json::Value> = match raw_blocks.filter(|b| !b.is_empty()) {
        Some(blocks) => blocks.to_vec(),
        None => calls
            .iter()
            .map(|c| {
                serde_json::json!({
                    "type": "tool_use", "id": c.id, "name": c.name, "input": c.arguments,
                })
            })
            .collect(),
    };
    native_messages.push(serde_json::json!({ "role": "assistant", "content": assistant_blocks }));

    let tool_result_blocks: Vec<_> = calls
        .iter()
        .zip(results.iter())
        .map(|(c, r)| {
            serde_json::json!({
                "type": "tool_result",
                "tool_use_id": c.id,
                "content": serde_json::to_string(r).unwrap_or_else(|_| "null".to_string()),
            })
        })
        .collect();
    native_messages.push(serde_json::json!({ "role": "user", "content": tool_result_blocks }));
}

pub(crate) fn append_text_reply(
    native_messages: &mut Vec<serde_json::Value>,
    text: &str,
    thinking: Option<&TurnThinking>,
) {
    let mut blocks: Vec<serde_json::Value> = thinking.map(|t| t.blocks.clone()).unwrap_or_default();
    blocks.push(serde_json::json!({ "type": "text", "text": text }));
    native_messages.push(serde_json::json!({ "role": "assistant", "content": blocks }));
}

pub(crate) fn append_continuation_rounds(
    body: &mut serde_json::Value,
    rounds: &[ToolRound],
    turn_thinking_blocks: &[serde_json::Value],
    pass_thinking: bool,
    force_final: bool,
) {
    // Anthropic 要求 tool_use/tool_result 块必须每轮恰好打包成一条
    // assistant 消息和一条 user 消息（它强制要求 user/assistant 严格
    // 交替），不像下面 OpenAI 那种一个结果对应一条工具消息的形状。
    let msgs = body["messages"].as_array_mut().expect("anthropic body has messages");
    for (index, round) in rounds.iter().enumerate() {
        let mut assistant_blocks = anthropic_tool_round_assistant_blocks(
            &[],
            turn_thinking_blocks,
            pass_thinking,
            index == 0,
        );
        if !round.text.trim().is_empty() {
            assistant_blocks.push(serde_json::json!({ "type": "text", "text": round.text.trim() }));
        }
        assistant_blocks.extend(anthropic_tool_round_assistant_blocks(
            &round.calls,
            &[],
            false,
            false,
        ));
        msgs.push(serde_json::json!({ "role": "assistant", "content": assistant_blocks }));

        let mut content: Vec<serde_json::Value> = round
            .calls
            .iter()
            .zip(round.results.iter())
            .map(|(tc, result)| {
                serde_json::json!({
                    "type": "tool_result",
                    "tool_use_id": tc.id,
                    "content": serde_json::to_string(result).unwrap_or_else(|_| "null".to_string()),
                })
            })
            .collect();
        if force_final {
            content.push(serde_json::json!({ "type": "text", "text": FINAL_NOTICE }));
        }
        msgs.push(serde_json::json!({ "role": "user", "content": content }));
    }
    if force_final { body["tool_choice"] = serde_json::json!({ "type": "none" }); }
}

pub(crate) fn append_skill_tools(body: &mut serde_json::Value, autonomous_skills: &[Skill]) {
    let describe = |skill: &Skill| -> String {
        format!(
            "调用「{}」技能：{}。如果当前任务和这个技能相关，调用它获取具体操作指南。",
            skill.name, skill.description
        )
    };

    let skill_tools: Vec<_> = autonomous_skills
        .iter()
        .map(|skill| {
            serde_json::json!({
                "name": format!("skill__{}", skill.id),
                "description": describe(skill),
                "input_schema": { "type": "object", "properties": {} }
            })
        })
        .collect();

    match body.get_mut("tools").and_then(|t| t.as_array_mut()) {
        Some(existing) => existing.extend(skill_tools),
        None => body["tools"] = serde_json::json!(skill_tools),
    }
}
