// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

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

pub(crate) fn build_stream_request_body(provider: &str, model: &str, messages: &[ChatMessage], tools: &[MCPTool], enable_thinking: bool, max_tokens: Option<u32>, include_thinking: bool) -> serde_json::Value {
    // 一次流式请求如果在收到任何 token 之前就被停止了（见 `cancel_stream`），
    // 会留下一条内容为空、也没有附件的 assistant 消息。把这种消息原样传回去
    // 作为历史毫无意义，而且有些要求严格的 provider（比如 Moonshot）会直接
    // 用 "message ... must not be empty" 拒掉整个请求——由于这条空消息永远
    // 不会自动从历史里消失，之后每一轮都会重复触发这个 400。
    let non_empty: Vec<ChatMessage> = messages
        .iter()
        .filter(|m| !m.content.trim().is_empty() || !m.images.is_empty() || !m.videos.is_empty())
        .cloned()
        .collect();
    let messages = non_empty.as_slice();
    // 「回传历史思考内容」只对官方支持的服务商生效，其余 provider 一律不发
    let pass_thinking = include_thinking && supports_thinking_passthrough(provider);
    match provider {
        "anthropic" => {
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
        "google" => {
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
        _ => {
            // Mistral 的 Chat Completions 端点把 data URI 直接当作 `image_url`
            // 的值（一个字符串），而不是像 OpenAI 及这里其他"OpenAI 兼容"的
            // provider 那样嵌套在 `{"url": ...}` 对象里。给 Mistral 发嵌套对象
            // 格式的话，服务端会解析失败。
            let is_mistral = provider == "mistral";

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
                                "image_url": if is_mistral { serde_json::json!(data_uri) } else { serde_json::json!({"url": data_uri}) }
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
            // Mistral 的 Chat Completions 文档里没有 `stream_options` 字段，
            // 而它对未知字段很严格，所以只在确认支持的服务商上请求用量统计。
            if provider != "mistral" {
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
            apply_max_tokens(&mut body, provider, max_tokens);

            // SiliconFlow 的推理开关默认是开启的。关闭时也必须显式传 false，
            // 否则 Qwen3.5 会只返回 reasoning_content，压缩等只需要正文的调用会失败。
            if provider == "siliconflow" {
                body["enable_thinking"] = serde_json::json!(enable_thinking);
                if enable_thinking {
                    body["thinking_budget"] = serde_json::json!(8000);
                }
            }

            // 本地 OpenAI 兼容服务：思考开关关闭时，显式发送 reasoning_effort=none
            // 关闭思考。此前这个开关对 local 是摆设——qwen3.5 这类默认思考的模型
            // 在 LM Studio 上每条消息都要先想几百上千个 token 才吐正文（实测
            // chat_template_kwargs 和 /no_think 都关不掉，只有 reasoning_effort
            // 有效）。范围只限自托管服务：Ollama 等不认识该字段的会静默忽略；
            // 不发给远端商业 provider（Mistral 等严格实现会拒收未知字段）。
            if !enable_thinking && matches!(provider, "local" | "custom" | "openclaw") {
                body["reasoning_effort"] = serde_json::json!("none");
            }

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
    }
}

/// 为一个或多个已激活的 skill 构造合并后的 instructions + 可读资源文件文本，
/// 准备好合并进 system prompt。
pub async fn build_skill_context(skills: &[Skill], app_handle: &AppHandle) -> String {
    let mut parts = Vec::new();
    for skill in skills {
        let mut section = format!("# Skill: {}\n{}", skill.name, skill.instructions);
        for filename in &skill.resource_files {
            if let Some(content) = read_skill_resource_text(app_handle, &skill.id, filename).await {
                section.push_str(&format!("\n\n## 附带资源文件: {}\n{}", filename, content));
            }
        }
        parts.push(section);
    }
    parts.join("\n\n---\n\n")
}

/// 为模型可以自主调用的每个 skill 追加一条合成的工具定义。这个工具只携带
/// name + description——调用它实际返回的是该 skill 的 instructions 作为结果
/// （见 `finalize_turn` 里对 `skill__` 的处理），它本身从不对外发起任何调用。
///
/// 每家 provider 的工具 schema 形状都不一样，所以这里按分支分别构造，但三种
/// 形状都已接入（参见 `build_stream_request_body`，它现在会给每一家 provider
/// 都填充 `tools`，而不只是通用的 OpenAI 兼容分支）。
pub(crate) fn append_skill_tools(body: &mut serde_json::Value, provider: &str, autonomous_skills: &[Skill]) {
    if autonomous_skills.is_empty() {
        return;
    }

    let describe = |skill: &Skill| -> String {
        format!(
            "调用「{}」技能：{}。如果当前任务和这个技能相关，调用它获取具体操作指南。",
            skill.name, skill.description
        )
    };

    match provider {
        "anthropic" => {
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
        "google" => {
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
        _ => {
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
    }
}

/// 把一段扁平的 `ChatMessage` 历史，构造成 provider 原生格式的"目前为止的
/// 对话" JSON 数组。这是 `build_stream_request_body` 那种内联消息映射的
/// 多轮版本：一个扁平的 `ChatMessage` 列表没法表示 tool_use/tool_result 这
/// 一轮（Anthropic/Google 是用结构化的 content block 来编码的，不是纯文本），
/// 所以需要多轮工具调用的调用方——也就是 Workspace Agent 循环——在这里
/// 一次性构造出原生数组，然后用 `append_tool_round` / `append_text_reply`
/// 在原地随轮次增长，而不是每次都重新推导一遍。
///
/// `include_thinking` 与普通聊天页的开关同一个语义：把历史助手消息里的思考
/// 一并回传给服务商（Anthropic 用原始思考块，OpenAI 系用 reasoning_content）。
pub fn build_native_messages(provider: &str, messages: &[ChatMessage], include_thinking: bool) -> Vec<serde_json::Value> {
    let pass_thinking = include_thinking && supports_thinking_passthrough(provider);
    match provider {
        "anthropic" => messages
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
            .collect(),
        "google" => messages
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
            .collect(),
        _ => messages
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
            .collect(),
    }
}

/// 把一轮工具调用（模型的调用请求 + 已执行的结果）追加到原生消息数组上，
/// 用的是每家 provider 期望在下一轮历史里看到的那种回放形状。和
/// `build_continuation_body` 里已经确立的各 provider 形状保持一致。
pub fn append_tool_round(
    provider: &str,
    native_messages: &mut Vec<serde_json::Value>,
    calls: &[PendingToolCall],
    results: &[serde_json::Value],
    // Anthropic：模型这一轮返回的原始 content 块（thinking + tool_use，按原顺序）。
    // 原样回放比重新拼安全：思考块要求“完整且未修改”，交错思考的顺序也只有
    // 原样拷过来才保得住。None/空 时回退到只拼 tool_use 块的老行为。
    raw_blocks: Option<&[serde_json::Value]>,
) {
    match provider {
        "anthropic" => {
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
        "google" => {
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
        _ => {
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
    }
}

/// 把模型自己的最终纯文本回复追加到原生消息数组上，这样下一次外层调用
/// `run_turn`（比如等到一条新的 Workspace 消息到达时）就能把它当作
/// 之前的 assistant 历史看到。
pub fn append_text_reply(
    provider: &str,
    native_messages: &mut Vec<serde_json::Value>,
    text: &str,
    // 这段回复对应的思考（已在回传开关打开时才有意义）：一次性回放成
    // 「思考块 + 文本」形状，而不是仅仅追加一条纯文本——同一次对话里模型
    // 看到自己的历史时才不会把刚才那段推理凭空断掉。
    thinking: Option<&TurnThinking>,
    include_thinking: bool,
) {
    // 开关只在官方支持这个用法的服务商上生效（与聊天路径同一套名单）
    let include_thinking = include_thinking && supports_thinking_passthrough(provider);
    let thinking = thinking.filter(|t| include_thinking && !t.is_empty());
    match provider {
        "google" => native_messages.push(serde_json::json!({ "role": "model", "parts": [{ "text": text }] })),
        "anthropic" => {
            let mut blocks: Vec<serde_json::Value> = thinking.map(|t| t.blocks.clone()).unwrap_or_default();
            blocks.push(serde_json::json!({ "type": "text", "text": text }));
            native_messages.push(serde_json::json!({ "role": "assistant", "content": blocks }));
        }
        _ => {
            let mut message = serde_json::json!({ "role": "assistant", "content": text });
            if let Some(t) = thinking {
                if let Some(thinking_text) = t.text.as_deref().filter(|s| !s.trim().is_empty()) {
                    message["reasoning_content"] = serde_json::json!(thinking_text);
                }
            }
            native_messages.push(message);
        }
    }
}

/// 构造工具调用之后的续写请求体（流式）：把原始对话、之前每一轮"模型说了什么
/// ＋调用了什么＋返回了什么"一并告诉模型，从而继续这段对话。
///
/// 底座直接复用首轮的 `build_stream_request_body`，这样历史消息里的图片/视频、
/// 各 provider 的思考配置（`enable_thinking`）、工具定义等和首轮完全一致，不会
/// 因为续写走了另一套构造逻辑而悄悄丢东西；这里只负责在其后追加每一轮的工具调用
/// 与结果（每家 provider 对"我调用了什么"/"这是结果"的表达形状都不一样，所以按
/// 分支分别追加）。
///
/// 模型随工具调用一起说的话（`ToolRound::text`）会原样放回它自己那条 assistant
/// 消息里，这样模型看到的是完整的上下文，而不是一串没有任何说明的工具调用。
///
/// Anthropic 要求带 tool_use 的 assistant 消息以本轮原样思考块（含签名）开头；
/// 这些块由流读取层保留，并仅在回传开关启用时随工具续写发送。
pub(crate) fn build_continuation_body_with_thinking(
    provider: &str,
    model: &str,
    original_messages: &[ChatMessage],
    rounds: &[ToolRound],
    mcp_tools: &[MCPTool],
    autonomous_skills: &[Skill],
    turn_thinking_blocks: &[serde_json::Value],
    max_tokens: Option<u32>,
    enable_thinking: bool,
    force_final: bool,
    include_thinking: bool,
) -> serde_json::Value {
    const FINAL_NOTICE: &str = "工具调用次数已达上限。现在禁止再调用任何工具；请仅基于已有结果给出最终回答，并明确列出仍未完成或无法确认的工作。";

    let pass_thinking = include_thinking && supports_thinking_passthrough(provider);
    let mut body = build_stream_request_body(
        provider,
        model,
        original_messages,
        mcp_tools,
        enable_thinking,
        max_tokens,
        include_thinking,
    );

    match provider {
        "anthropic" => {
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
        "google" => {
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
        _ => {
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
    }
    append_skill_tools(&mut body, provider, autonomous_skills);
    body
}

pub(crate) fn build_continuation_body(
    provider: &str,
    model: &str,
    original_messages: &[ChatMessage],
    rounds: &[ToolRound],
    mcp_tools: &[MCPTool],
    autonomous_skills: &[Skill],
    max_tokens: Option<u32>,
    enable_thinking: bool,
    force_final: bool,
) -> serde_json::Value {
    build_continuation_body_with_thinking(
        provider,
        model,
        original_messages,
        rounds,
        mcp_tools,
        autonomous_skills,
        &[],
        max_tokens,
        enable_thinking,
        force_final,
        false,
    )
}

/// `run_turn` 的纯请求体构造逻辑，单独拆出来是为了让每家 provider 的
/// max_tokens/thinking/cache-breakpoint 处理可以在不发起真实 HTTP 往返的
/// 情况下做单元测试——和流式路径里 `build_stream_request_body` 的拆分方式
/// 是一样的。
pub(crate) fn build_run_turn_body(
    provider: &str,
    model: &str,
    system_prompt: Option<&str>,
    native_messages: &[serde_json::Value],
    tools: &[MCPTool],
    max_tokens: Option<u32>,
    enable_thinking: bool,
    include_thinking: bool,
) -> serde_json::Value {
    // 与聊天路径同一个语义：只对官方支持思考回传的服务商生效
    let pass_thinking = include_thinking && supports_thinking_passthrough(provider);
    match provider {
        "anthropic" => {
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
        "google" => {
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
        _ => {
            let mut all_messages = Vec::with_capacity(native_messages.len() + 1);
            if let Some(sys) = system_prompt.filter(|s| !s.trim().is_empty()) {
                all_messages.push(serde_json::json!({ "role": "system", "content": sys }));
            }
            all_messages.extend_from_slice(native_messages);
            let mut b = serde_json::json!({ "model": model, "messages": all_messages, "stream": false });
            apply_max_tokens(&mut b, provider, max_tokens);
            // 与流式请求保持一致：SiliconFlow 默认开启思考，因此关掉时也要明确传 false。
            if provider == "siliconflow" {
                b["enable_thinking"] = serde_json::json!(enable_thinking);
                if enable_thinking {
                    b["thinking_budget"] = serde_json::json!(8000);
                }
            }
            // 与流式路径同款：本地服务在思考开关关闭时显式关掉思考，
            // Workspace Agent 也能享受到（不开思考的 Agent 不再白等思考）
            if !enable_thinking && matches!(provider, "local" | "custom" | "openclaw") {
                b["reasoning_effort"] = serde_json::json!("none");
            }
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
    }
}

pub(crate) fn get_api_key(request: &SendMessageRequest) -> Result<String, LLMError> {
    get_api_key_for_config(&request.provider, &request.api_config_id)
}

/// 普通对话和“压缩摘要”共用同一条 keyring 读取路径，避免任何密钥进入 IPC。
pub(crate) fn get_api_key_for_config(provider: &str, api_config_id: &str) -> Result<String, LLMError> {
    // 本地模型不需要 API key
    if provider == "local" {
        return Ok(String::new());
    }
    // 没有传 api_key —— 退回到以 provider 为键的系统 keyring 查找。
    // 前端调用 save_api_key(provider, key) 时，keyring 里的标签就是
    // "api_keys_{provider}"。这样一来，只要密钥已经存在 keyring 里，
    // 调用方就可以逐步不再在 IPC 请求里嵌入明文密钥。
    if !api_config_id.is_empty() {
        let label = format!("api_keys_{}", api_config_id);
        if let Ok(entry) = KeyringEntry::new("BaiyuAISpace", &label) {
            if let Ok(key) = entry.get_password() {
                if !key.is_empty() {
                    log::info!("[LLM] API key resolved from keyring for configured provider");
                    return Ok(key);
                }
            }
        }
    }
    Err(LLMError::MissingApiKey)
}
