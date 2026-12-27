// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

pub(crate) const HAS_THINKING_SWITCH: bool = true;
/// Gemini 没有「历史思考内容回传」的概念（官方文档无此字段），
/// 即使前端打开开关也不会回传。
pub(crate) const SUPPORTS_PASSTHROUGH: bool = false;

pub(crate) fn build_stream_body(
    messages: &[ChatMessage],
    model: &str,
    tools: &[MCPTool],
    enable_thinking: bool,
    max_tokens: Option<u32>,
) -> serde_json::Value {
    let system_msg = messages.iter().find(|m| m.role == "system").map(|m| m.content.clone());

    let contents: Vec<_> = messages
        .iter()
        .filter(|m| m.role != "system")
        .map(|m| {
            let role = if m.role == "assistant" { "model" } else { "user" };
            if role == "user" && (!m.images.is_empty() || !m.videos.is_empty()) {
                // Gemini 的多模态格式：inline_data 里放 mime_type + 原始 base64（不是 data URL）
                let mut parts: Vec<serde_json::Value> = vec![];
                if !m.content.is_empty() {
                    parts.push(serde_json::json!({"text": m.content}));
                }
                for img in &m.images {
                    parts.push(serde_json::json!({
                        "inline_data": {"mime_type": img.media_type, "data": img.data}
                    }));
                }
                for vid in &m.videos {
                    parts.push(serde_json::json!({
                        "inline_data": {"mime_type": vid.media_type, "data": vid.data}
                    }));
                }
                serde_json::json!({"role": "user", "parts": parts})
            } else {
                serde_json::json!({"role": role, "parts": [{"text": m.content}]})
            }
        })
        .collect();

    // 和 Anthropic 不同，Gemini 并不要求必须填 maxOutputTokens——省略这个字段
    // 会让模型用它自己（高得多）的默认值，而不会被一个写死的小上限悄悄截断长回复。
    let mut generation_config = serde_json::json!({});
    if let Some(v) = max_tokens {
        generation_config["maxOutputTokens"] = serde_json::json!(v);
    }
    if enable_thinking {
        generation_config["thinkingConfig"] = google_thinking_config(model, None);
    }

    let mut body = serde_json::json!({
        "contents": contents,
        "generationConfig": generation_config,
    });

    // Gemini 会忽略 `contents` 里 role 为 system 的条目——system prompt
    // 必须放到单独的顶层字段 `systemInstruction` 里。
    if let Some(sys) = system_msg {
        body["systemInstruction"] = serde_json::json!({
            "parts": [{ "text": sys }]
        });
    }

    // Gemini 把所有函数声明都归到同一个
    // `tools[0].functionDeclarations` 数组里，不像 OpenAI/Anthropic
    // 那样一个 tool 对象一条记录地平铺列出。
    if !tools.is_empty() {
        let declarations: Vec<_> = tools
            .iter()
            .map(|tool| {
                serde_json::json!({
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.input_schema,
                })
            })
            .collect();
        body["tools"] = serde_json::json!([{ "functionDeclarations": declarations }]);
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
) -> serde_json::Value {
    let mut generation_config = serde_json::json!({});
    if let Some(v) = max_tokens {
        generation_config["maxOutputTokens"] = serde_json::json!(v);
    }
    if enable_thinking {
        generation_config["thinkingConfig"] = google_thinking_config(model, None);
    }
    let mut b = serde_json::json!({
        "contents": native_messages, "generationConfig": generation_config,
    });
    if let Some(sys) = system_prompt.filter(|s| !s.trim().is_empty()) {
        b["systemInstruction"] = serde_json::json!({ "parts": [{ "text": sys }] });
    }
    if !tools.is_empty() {
        let declarations: Vec<_> = tools
            .iter()
            .map(|t| serde_json::json!({ "name": t.name, "description": t.description, "parameters": t.input_schema }))
            .collect();
        b["tools"] = serde_json::json!([{ "functionDeclarations": declarations }]);
    }
    b
}

pub(crate) fn parse_line(json: &serde_json::Value) -> Option<StreamContent> {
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

pub(crate) fn parse_usage(json: &serde_json::Value) -> Option<TokenUsage> {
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


/// Gemini 的思考配置。
///
/// Gemini 3 及之后（含 4.x）用 `thinkingLevel`（REST 里是大写枚举
/// MINIMAL/LOW/MEDIUM/HIGH/XHIGH），官方明确说明把它发给更早的模型会直接报
/// 错；2.5 及更早则仍然用 `thinkingBudget`。`includeThoughts` 让模型把思考
/// 摘要作为 `thought: true` 的 part 一起返回，不开就只能看到最终答案。
pub(crate) fn google_thinking_config(model: &str, effort: Option<ThinkingEffort>) -> serde_json::Value {
    let uses_level = model.contains("gemini-3") || model.contains("gemini-4");
    match (uses_level, effort) {
        (true, Some(level)) => {
            serde_json::json!({ "thinkingLevel": level.as_gemini_level(), "includeThoughts": true })
        }
        (true, None) => serde_json::json!({ "thinkingLevel": "HIGH", "includeThoughts": true }),
        (false, Some(level)) => {
            serde_json::json!({ "thinkingBudget": level.as_gemini_budget(), "includeThoughts": true })
        }
        (false, None) => serde_json::json!({ "thinkingBudget": 8000, "includeThoughts": true }),
    }
}


pub(crate) fn stop_reason_value(json: &serde_json::Value) -> Option<&serde_json::Value> {
    json.get("candidates")
        .and_then(|c| c.as_array())?
        .first()?
        .get("finishReason")
}

/// 非流式的 `generateContent` 响应走和流式相同的 `candidates[0].finishReason`。
pub(crate) fn response_stop_reason(json: &serde_json::Value) -> Option<String> {
    stop_reason_value(json).and_then(|v| v.as_str()).map(str::to_string)
}

/// 非流式 `generateContent` 响应的正文部分：有 `functionCall` part 就是工具调用，
/// 否则把所有 `text` part 拼起来（`thought` part 是思考，不算正文）。
pub(crate) fn parse_response(json: &serde_json::Value) -> (TurnOutcome, TurnThinking) {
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
        return (TurnOutcome::ToolCalls(calls), TurnThinking::default());
    }
    let text: String = parts.iter().filter_map(|p| p.get("text").and_then(|t| t.as_str())).collect();
    (TurnOutcome::Text(text), TurnThinking::default())
}

pub(crate) fn native_messages(messages: &[ChatMessage], _pass_thinking: bool) -> Vec<serde_json::Value> {
    messages
        .iter()
        .filter(|m| m.role != "system")
        .map(|m| {
            let role = if m.role == "assistant" { "model" } else { "user" };
            if role == "user" && !m.images.is_empty() {
                let mut parts: Vec<serde_json::Value> = vec![];
                if !m.content.is_empty() {
                    parts.push(serde_json::json!({"text": m.content}));
                }
                for img in &m.images {
                    parts.push(serde_json::json!({
                        "inline_data": {"mime_type": img.media_type, "data": img.data}
                    }));
                }
                serde_json::json!({ "role": "user", "parts": parts })
            } else {
                serde_json::json!({ "role": role, "parts": [{ "text": m.content }] })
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
    let call_parts: Vec<_> = calls
        .iter()
        .map(|c| serde_json::json!({ "functionCall": { "name": c.name, "args": c.arguments } }))
        .collect();
    native_messages.push(serde_json::json!({ "role": "model", "parts": call_parts }));

    let response_parts: Vec<_> = calls
        .iter()
        .zip(results.iter())
        .map(|(c, r)| serde_json::json!({ "functionResponse": { "name": c.name, "response": r } }))
        .collect();
    // Gemini REST API 要求 functionResponse 部分的 role 必须是 "user"。
    native_messages.push(serde_json::json!({ "role": "user", "parts": response_parts }));
}

pub(crate) fn append_text_reply(
    native_messages: &mut Vec<serde_json::Value>,
    text: &str,
    _thinking: Option<&TurnThinking>,
) {
    native_messages.push(serde_json::json!({ "role": "model", "parts": [{ "text": text }] }))
}

pub(crate) fn append_continuation_rounds(
    body: &mut serde_json::Value,
    rounds: &[ToolRound],
    _turn_thinking_blocks: &[serde_json::Value],
    _pass_thinking: bool,
    force_final: bool,
) {
    let contents = body["contents"].as_array_mut().expect("google body has contents");
    for round in rounds {
        let mut call_parts: Vec<serde_json::Value> = Vec::new();
        if !round.text.trim().is_empty() {
            call_parts.push(serde_json::json!({ "text": round.text.trim() }));
        }
        call_parts.extend(round.calls.iter().map(|tc| {
            serde_json::json!({
                "functionCall": {
                    "name": tc.function.name,
                    "args": serde_json::from_str::<serde_json::Value>(&tc.function.arguments)
                        .unwrap_or_else(|_| serde_json::json!({})),
                }
            })
        }));
        contents.push(serde_json::json!({ "role": "model", "parts": call_parts }));

        // Gemini REST API 要求 functionResponse 部分的 role 必须是
        // "user"，不能是 "function"——模型角色是 "model"，用户输入是 "user"。
        let mut parts: Vec<serde_json::Value> = round
            .calls
            .iter()
            .zip(round.results.iter())
            .map(|(tc, result)| {
                serde_json::json!({
                    "functionResponse": {
                        "name": tc.function.name,
                        "response": result,
                    }
                })
            })
            .collect();
        if force_final {
            parts.push(serde_json::json!({ "text": FINAL_NOTICE }));
        }
        contents.push(serde_json::json!({ "role": "user", "parts": parts }));
    }
    if force_final { body["toolConfig"] = serde_json::json!({ "functionCallingConfig": { "mode": "NONE" } }); }
}

pub(crate) fn append_skill_tools(body: &mut serde_json::Value, autonomous_skills: &[Skill]) {
    let describe = |skill: &Skill| -> String {
        format!(
            "调用「{}」技能：{}。如果当前任务和这个技能相关，调用它获取具体操作指南。",
            skill.name, skill.description
        )
    };

    let declarations: Vec<_> = autonomous_skills
        .iter()
        .map(|skill| {
            serde_json::json!({
                "name": format!("skill__{}", skill.id),
                "description": describe(skill),
                "parameters": { "type": "object", "properties": {} }
            })
        })
        .collect();

    // Gemini 把所有函数声明都放在同一个
    // `tools[0].functionDeclarations` 数组里，而不是一个 tool 对象
    // 对应一条记录，所以这里要合并进那个嵌套数组，而不是往顶层
    // `tools` 里追加新条目。
    let merged = body
        .get_mut("tools")
        .and_then(|t| t.as_array_mut())
        .and_then(|arr| arr.first_mut())
        .and_then(|first| first.get_mut("functionDeclarations"))
        .and_then(|d| d.as_array_mut());

    match merged {
        Some(existing) => existing.extend(declarations),
        None => body["tools"] = serde_json::json!([{ "functionDeclarations": declarations }]),
    }
}
