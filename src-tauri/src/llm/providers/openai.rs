// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

pub(crate) fn build_stream_body(
    provider: &str,
    messages: &[ChatMessage],
    model: &str,
    tools: &[MCPTool],
    enable_thinking: bool,
    max_tokens: Option<u32>,
    pass_thinking: bool,
) -> serde_json::Value {
    let msgs: Vec<_> = messages
        .iter()
        .map(|m| {
            if m.role == "user" && !m.images.is_empty() {
                // OpenAI 兼容的图片格式：image_url 内嵌 data URL
                let mut content: Vec<serde_json::Value> = vec![];
                if !m.content.is_empty() {
                    content.push(serde_json::json!({"type": "text", "text": m.content}));
                }
                for img in &m.images {
                    let data_uri = format!("data:{};base64,{}", img.media_type, img.data);
                    content.push(serde_json::json!({
                        "type": "image_url",
                        "image_url": image_value(provider, data_uri)
                    }));
                }
                serde_json::json!({"role": m.role, "content": content})
            } else {
                let mut msg = serde_json::json!({"role": m.role, "content": m.content});
                // 历史思考内容回传：assistant 消息附带 reasoning_content
                // （DeepSeek 带 tools 时必需；Kimi/GLM/Qwen 据此做 Preserved Thinking）
                if pass_thinking && m.role == "assistant" {
                    if let Some(thinking) = m.thinking.as_deref().filter(|t| !t.trim().is_empty()) {
                        msg["reasoning_content"] = serde_json::json!(thinking);
                    }
                }
                msg
            }
        })
        .collect();

    let mut body = serde_json::json!({
        "model": model,
        "messages": msgs,
        "stream": true,
    });
    // Mistral 对未知字段很严格，所以只在确认支持的服务商上请求用量统计。
    if sends_stream_options(provider) {
        body["stream_options"] = serde_json::json!({ "include_usage": true });
    }

    // 各家开启「保留思考」的额外请求参数（仅支持的服务商 + 开关打开时）
    if pass_thinking {
        apply_thinking_passthrough_params(&mut body, provider, model);
    } else {
        // 默认开启思考的服务商：关闭时下发各自的关闭参数。
        // 开了「回传历史思考」时不能覆盖厂商的保留式思考参数，否则同一个
        // `thinking` 字段会自相矛盾（例如 GLM 的 clear_thinking=false）。
        apply_thinking_switch(&mut body, provider, model, enable_thinking);
    }

    // 未设置时直接省略字段，而不是拿一个猜测值去顶替；这些 provider 并不
    // 强制要求这个字段，而一个写死的小数值会让所有没填这项的用户的长回复
    // 被悄悄截断。
    super::apply_max_tokens(&mut body, provider, max_tokens);

    // SiliconFlow 的推理开关默认是开启的。关闭时也必须显式传 false，
    // 否则 Qwen3.5 会只返回 reasoning_content，压缩等只需要正文的调用会失败。
    if provider == "siliconflow" {
        siliconflow::apply_toggle(&mut body, enable_thinking);
    }

    // 本地 OpenAI 兼容服务：思考开关关闭时显式关掉思考（见 local 模块）。
    local::apply_toggle(&mut body, provider, enable_thinking);

    // 如果有可用工具就加进去
    if !tools.is_empty() {
        let tools_json: Vec<_> = tools
            .iter()
            .map(|tool| {
                serde_json::json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.input_schema
                    }
                })
            })
            .collect();
        body["tools"] = serde_json::json!(tools_json);
    }

    body
}

pub(crate) fn build_run_turn_body(
    provider: &str,
    native_messages: &[serde_json::Value],
    model: &str,
    tools: &[MCPTool],
    system_prompt: Option<&str>,
    max_tokens: Option<u32>,
    enable_thinking: bool,
    pass_thinking: bool,
) -> serde_json::Value {
    let mut all_messages = Vec::with_capacity(native_messages.len() + 1);
    if let Some(sys) = system_prompt.filter(|s| !s.trim().is_empty()) {
        all_messages.push(serde_json::json!({ "role": "system", "content": sys }));
    }
    all_messages.extend_from_slice(native_messages);
    let mut b = serde_json::json!({ "model": model, "messages": all_messages, "stream": false });
    super::apply_max_tokens(&mut b, provider, max_tokens);
    // 与流式请求保持一致：SiliconFlow 默认开启思考，因此关掉时也要明确传 false。
    if provider == "siliconflow" {
        siliconflow::apply_toggle(&mut b, enable_thinking);
    }
    // 与流式路径同款：本地服务在思考开关关闭时显式关掉思考。
    local::apply_toggle(&mut b, provider, enable_thinking);
    if !tools.is_empty() {
        let tools_json: Vec<_> = tools
            .iter()
            .map(|t| {
                serde_json::json!({
                    "type": "function",
                    "function": { "name": t.name, "description": t.description, "parameters": t.input_schema }
                })
            })
            .collect();
        b["tools"] = serde_json::json!(tools_json);
    }
    // 与聊天路径同款：各家开启「保留思考」的额外请求参数
    if pass_thinking {
        apply_thinking_passthrough_params(&mut b, provider, model);
    } else {
        // 与聊天路径同款：关闭默认开启思考的模型（回传思考时不覆盖厂商参数）
        apply_thinking_switch(&mut b, provider, model, enable_thinking);
    }
    b
}

pub(crate) fn parse_line(json: &serde_json::Value) -> Option<StreamContent> {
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

// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

pub(crate) const HAS_THINKING_SWITCH: bool = false;
pub(crate) const SUPPORTS_PASSTHROUGH: bool = false;

/// 推理型号：o1/o3/o4、gpt-5*/gpt-6*、codex。
pub(crate) fn supports_effort(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.starts_with("o1")
        || m.starts_with("o3")
        || m.starts_with("o4")
        || m.starts_with("gpt-5")
        || m.starts_with("gpt-6")
        || m.contains("codex")
}

pub(crate) fn apply_effort(body: &mut serde_json::Value, effort: ThinkingEffort) {
    body["reasoning_effort"] = serde_json::json!(effort.as_fine());
}

/// OpenAI 自 o 系列起改用 `max_completion_tokens`，推理模型收到 `max_tokens` 会被拒。
pub(crate) fn apply_max_tokens(body: &mut serde_json::Value, value: u32) {
    body["max_completion_tokens"] = serde_json::json!(value);
}

/// 其余 OpenAI 兼容服务商仍然只认 `max_tokens`。
pub(crate) fn apply_max_tokens_compat(body: &mut serde_json::Value, value: u32) {
    body["max_tokens"] = serde_json::json!(value);
}


pub(crate) fn stop_reason_value(json: &serde_json::Value) -> Option<&serde_json::Value> {
    json.get("choices")
        .and_then(|c| c.as_array())?
        .first()?
        .get("finish_reason")
}

/// 非流式的 Chat Completions 响应走和流式相同的 `choices[0].finish_reason`。
pub(crate) fn response_stop_reason(json: &serde_json::Value) -> Option<String> {
    stop_reason_value(json).and_then(|v| v.as_str()).map(str::to_string)
}

/// 非流式 Chat Completions 响应的正文部分：有 `tool_calls` 就是工具调用，
/// 否则取 `message.content`。`allow_reasoning_fallback` 只在上下文压缩路径打开
/// （某些推理模型会把摘要写进 reasoning 字段），普通聊天绝不能兜底，以免把
/// 模型思考过程显示给用户。
pub(crate) fn parse_response(
    json: &serde_json::Value,
    allow_reasoning_fallback: bool,
) -> (TurnOutcome, TurnThinking) {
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
        return (TurnOutcome::ToolCalls(calls), reasoning_thinking(&message));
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
    // 本分支仅在 compact_chat_context 传 allow_reasoning_fallback=true 时可达。
    if used_reasoning_fallback {
        log::warn!(
            "[LLM] 上下文压缩响应正文为空，改用 {} 字符的 reasoning 字段",
            text.len()
        );
    }
    (TurnOutcome::Text(text), reasoning_thinking(&message))
}

/// OpenAI 兼容响应里的思考文本：`reasoning_content`（DeepSeek/Kimi/GLM/Qwen）或
/// `reasoning`（部分本地模型）。只当文本用（落库 + 回传），不当回复内容。
pub(crate) fn reasoning_thinking(message: &serde_json::Value) -> TurnThinking {
    let text = message
        .get("reasoning_content")
        .and_then(|value| value.as_str())
        .or_else(|| message.get("reasoning").and_then(|value| value.as_str()))
        .filter(|value| !value.trim().is_empty())
        .map(|value| value.to_string());
    TurnThinking { text, blocks: Vec::new(), raw_blocks: None }
}

pub(crate) fn native_messages(messages: &[ChatMessage], pass_thinking: bool) -> Vec<serde_json::Value> {
    messages
        .iter()
        .map(|m| {
            if m.role == "user" && !m.images.is_empty() {
                // OpenAI 兼容的图片格式：image_url 内嵌 data URL
                let mut content: Vec<serde_json::Value> = vec![];
                if !m.content.is_empty() {
                    content.push(serde_json::json!({"type": "text", "text": m.content}));
                }
                for img in &m.images {
                    let data_uri = format!("data:{};base64,{}", img.media_type, img.data);
                    content.push(serde_json::json!({
                        "type": "image_url",
                        "image_url": {"url": data_uri}
                    }));
                }
                serde_json::json!({ "role": m.role, "content": content })
            } else if m.role == "assistant" && pass_thinking {
                // 历史思考回传（OpenAI 系）：assistant 消息带上 reasoning_content
                let mut msg = serde_json::json!({ "role": m.role, "content": m.content });
                if let Some(thinking) = m.thinking.as_deref().filter(|t| !t.trim().is_empty()) {
                    msg["reasoning_content"] = serde_json::json!(thinking);
                }
                msg
            } else {
                serde_json::json!({ "role": m.role, "content": m.content })
            }
        })
        .collect()
}

pub(crate) fn append_tool_round(
    native_messages: &mut Vec<serde_json::Value>,
    calls: &[PendingToolCall],
    results: &[serde_json::Value],
    _raw_blocks: Option<&[serde_json::Value]>,
) {
    let tool_calls_json: Vec<_> = calls
        .iter()
        .map(|c| {
            serde_json::json!({
                "id": c.id,
                "type": "function",
                "function": {
                    "name": c.name,
                    "arguments": serde_json::to_string(&c.arguments).unwrap_or_else(|_| "{}".to_string()),
                }
            })
        })
        .collect();
    native_messages.push(serde_json::json!({
        "role": "assistant", "content": serde_json::Value::Null, "tool_calls": tool_calls_json,
    }));
    for (c, r) in calls.iter().zip(results.iter()) {
        native_messages.push(serde_json::json!({
            "role": "tool",
            "tool_call_id": c.id,
            "content": serde_json::to_string(r).unwrap_or_else(|_| "null".to_string()),
        }));
    }
}

pub(crate) fn append_text_reply(
    native_messages: &mut Vec<serde_json::Value>,
    text: &str,
    thinking: Option<&TurnThinking>,
) {
    let mut message = serde_json::json!({ "role": "assistant", "content": text });
    if let Some(t) = thinking {
        if let Some(thinking_text) = t.text.as_deref().filter(|s| !s.trim().is_empty()) {
            message["reasoning_content"] = serde_json::json!(thinking_text);
        }
    }
    native_messages.push(message);
}

pub(crate) fn append_continuation_rounds(
    body: &mut serde_json::Value,
    rounds: &[ToolRound],
    _turn_thinking_blocks: &[serde_json::Value],
    _pass_thinking: bool,
    force_final: bool,
) {
    let msgs = body["messages"].as_array_mut().expect("openai-shaped body has messages");
    for round in rounds {
        let tool_calls_json: Vec<_> = round
            .calls
            .iter()
            .map(|tc| {
                serde_json::json!({
                    "id": tc.id,
                    "type": "function",
                    "function": {
                        "name": tc.function.name,
                        "arguments": tc.function.arguments,
                    }
                })
            })
            .collect();

        msgs.push(serde_json::json!({
            "role": "assistant",
            "content": if round.text.trim().is_empty() {
                serde_json::Value::Null
            } else {
                serde_json::json!(round.text.trim())
            },
            "tool_calls": tool_calls_json,
        }));

        for (tc, result) in round.calls.iter().zip(round.results.iter()) {
            msgs.push(serde_json::json!({
                "role": "tool",
                "tool_call_id": tc.id,
                "content": serde_json::to_string(result).unwrap_or_else(|_| "null".to_string()),
            }));
        }
    }
    if force_final {
        msgs.push(serde_json::json!({ "role": "user", "content": FINAL_NOTICE }));
        body["tool_choice"] = serde_json::json!("none");
    }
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
                "type": "function",
                "function": {
                    "name": format!("skill__{}", skill.id),
                    "description": describe(skill),
                    "parameters": { "type": "object", "properties": {} }
                }
            })
        })
        .collect();

    match body.get_mut("tools").and_then(|t| t.as_array_mut()) {
        Some(existing) => existing.extend(skill_tools),
        None => body["tools"] = serde_json::json!(skill_tools),
    }
}
