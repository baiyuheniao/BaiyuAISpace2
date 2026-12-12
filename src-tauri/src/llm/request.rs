// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;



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
        "anthropic" => providers::anthropic::build_stream_body(messages, model, tools, enable_thinking, max_tokens, pass_thinking),
        "google" => providers::google::build_stream_body(messages, model, tools, enable_thinking, max_tokens),
        _ => providers::openai::build_stream_body(provider, messages, model, tools, enable_thinking, max_tokens, pass_thinking),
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
        "anthropic" => providers::anthropic::build_run_turn_body(native_messages, model, tools, system_prompt, max_tokens, enable_thinking, pass_thinking),
        "google" => providers::google::build_run_turn_body(native_messages, model, tools, system_prompt, max_tokens, enable_thinking),
        _ => providers::openai::build_run_turn_body(provider, native_messages, model, tools, system_prompt, max_tokens, enable_thinking, pass_thinking),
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
