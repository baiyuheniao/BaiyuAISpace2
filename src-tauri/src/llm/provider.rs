// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

/// LLM 提供商配置
/// 格式: (提供商标识符, API 端点, 认证头类型)
///
/// 第三个字段仅供人工参考，实际请求头由 build_headers() 按 provider 名
/// 单独匹配决定（google/azure/anthropic 各有专属分支，其余走 Bearer）。
/// - bearer: 使用 Authorization: Bearer token
/// - x_api_key: 使用 x-api-key 头
/// - api_key: 使用 api-key 头（Azure）
/// - x_goog_api_key: 使用 x-goog-api-key 头（Google）
pub(crate) const PROVIDER_CONFIGS: &[(&str, &str, &str)] = &[
    ("openai", "https://api.openai.com/v1/chat/completions", "bearer"),
    ("anthropic", "https://api.anthropic.com/v1/messages", "x_api_key"),
    ("google", "https://generativelanguage.googleapis.com/v1beta/models/", "x_goog_api_key"),
    ("azure", "", "api_key"),
    ("mistral", "https://api.mistral.ai/v1/chat/completions", "bearer"),
    ("moonshot", "https://api.moonshot.cn/v1/chat/completions", "bearer"),
    ("zhipu", "https://open.bigmodel.cn/api/paas/v4/chat/completions", "bearer"),
    ("aliyun", "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions", "bearer"),
    ("baidu", "https://qianfan.baidubce.com/v2/chat/completions", "bearer"),
    ("doubao", "https://ark.cn-beijing.volces.com/api/v3/chat/completions", "bearer"),
    ("deepseek", "https://api.deepseek.com/v1/chat/completions", "bearer"),
    ("siliconflow", "https://api.siliconflow.cn/v1/chat/completions", "bearer"),
    // MiniMax 已下线旧的 /v1/text/chatcompletion_v2，官方文档现在只提供
    // OpenAI 兼容的 /v1/chat/completions（另有 /v1/messages 与 /v1/responses）。
    ("minimax", "https://api.minimax.io/v1/chat/completions", "bearer"),
    ("yi", "https://api.lingyiwanwu.com/v1/chat/completions", "bearer"),
    ("local", "", "none"),
    ("custom", "", "bearer"),
    // OpenClaw 本地网关默认监听 127.0.0.1:18789，/v1/chat/completions 走
    // OpenAI 兼容格式，但该端点默认是关闭的（需要在 OpenClaw 的
    // gateway.http.endpoints.chatCompletions.enabled 里手动开启），且网关
    // auth 默认必须启用 —— 回环地址并不天然免鉴权，用户需要在 OpenClaw 侧
    // 配置 gateway.auth.token 并在这里填入相同的 Bearer token。
    ("openclaw", "", "bearer"),
];

pub(crate) fn build_url(provider: &str, base_url: &str, model: &str, streaming: bool) -> String {
    match provider {
        "google" => {
            // Google 是通过路径来区分端点的，不像其他 provider 那样靠请求体里的
            // `"stream"` 字段——工具调用之后那次非流式的续写请求必须打到
            // `generateContent`，而不是 `streamGenerateContent`，否则返回的
            // 就不是一个可解析的完整 JSON 对象。
            let method = if streaming { "streamGenerateContent?alt=sse" } else { "generateContent" };
            format!(
                "https://generativelanguage.googleapis.com/v1beta/models/{}:{}",
                model, method
            )
        }
        "azure" => {
            // 本项目的约定（参见 settings.ts 里的默认占位符
            // "https://your-resource.openai.azure.com/openai/deployments/"）：
            // 用户填的 base_url 已经包含了 `/openai/deployments/` 这一段，
            // 所以这里只需要再拼上部署名（`model`）+ `/chat/completions`。
            // 这正好对应真实的 Azure OpenAI REST 路径：
            // {endpoint}/openai/deployments/{deployment}/chat/completions?api-version=...
            let base = base_url.trim_end_matches('/');
            if base.is_empty() {
                "".to_string()
            } else {
                let base = if !model.is_empty() && !base.ends_with(model) {
                    format!("{}/{}", base, model)
                } else {
                    base.to_string()
                };
                format!("{}/chat/completions?api-version=2024-06-01", base)
            }
        }
        "custom" => format!("{}/chat/completions", base_url.trim_end_matches('/')),
        "local" => format!("{}/chat/completions", base_url.trim_end_matches('/')),
        "openclaw" => format!("{}/chat/completions", base_url.trim_end_matches('/')),
        _ => {
            if let Some((_, url, _)) = PROVIDER_CONFIGS.iter().find(|(p, _, _)| *p == provider) {
                url.to_string()
            } else {
                format!("{}/chat/completions", base_url.trim_end_matches('/'))
            }
        }
    }
}

/// 判断某个 provider 的「思考模式」开关是否真的会改变请求行为。
///
/// 必须与 `build_stream_request_body` / `build_run_turn_body` 里实际发送思考参数
/// 的分支保持同步：只有这些 provider 的 `enable_thinking` 会落到请求里，其余
/// provider（OpenAI / Azure / Mistral / Moonshot / 智谱 / 通义 / 文心 / 豆包 /
/// DeepSeek / MiniMax / 零一万物等）的思考开关是空操作——前端据此隐藏按钮，
/// 避免用户点了个没反应的开关。
///
/// - anthropic / google：发送 thinking 配置
/// - siliconflow：发送 enable_thinking + thinking_budget
/// - aliyun / zhipu / doubao / moonshot：新一代模型默认开启思考，关闭时发送
///   各自厂商的关闭参数（见 `apply_thinking_switch`）
/// - deepseek：V4 系默认开启思考，关闭时发送 thinking.type=disabled
/// - local / custom / openclaw：关掉时发送 reasoning_effort=none（关思考生效）
#[tauri::command]
pub fn supports_thinking(provider: String) -> bool {
    provider_has_thinking_switch(&provider)
}

/// 这家服务商在界面上是否有「思考开/关」按钮。`apply_reasoning_effort` 用它
/// 判断：有开关且关着时，强度参数没有意义（此时会发 thinking=disabled）。
pub(crate) fn provider_has_thinking_switch(provider: &str) -> bool {
    matches!(
        provider,
        "anthropic"
            | "google"
            | "siliconflow"
            | "aliyun"
            | "zhipu"
            | "doubao"
            | "moonshot"
            | "deepseek"
            | "local"
            | "custom"
            | "openclaw"
    )
}

/// 前端据此决定要不要显示「思考强度」档位选择。必须与
/// `apply_reasoning_effort` 的分支保持同步，否则会出现「能选但没发」的空操作。
#[tauri::command]
pub fn supports_thinking_effort(provider: String, model: String) -> bool {
    provider_supports_effort(&provider, &model)
}

/// 官方文档确认支持「历史思考内容回传」（Preserved Thinking）的服务商名单。
/// 核对依据（2026-09）：
/// - anthropic：文档已核对，完整规则见 docs/api-manuals/anthropic.md 的
///   「思考块回传」一节。要点：块必须「完整且未修改」地带 signature 回传，
///   同一个工具调用轮次内思考块是必须回传的，而跨轮可以整段省略；
///   系统提示词 / tools / 它之前的 messages 一旦变化，块会失效。
/// - moonshot：kimi-k2.7-code / kimi-k3 强制保留（must），kimi-k2.6 用
///   `thinking.keep: "all"` 开启；历史 assistant 消息原样携带 reasoning_content；
/// - deepseek：请求带 tools 时 reasoning_content 必须完整回传（否则 400），
///   不带 tools 时会被忽略；
/// - aliyun：Qwen3.6+ 用 `preserve_thinking: true` 读取历史 reasoning_content；
/// - zhipu：`thinking.clear_thinking: false` 开启保留式思考，历史 reasoning_content
///   需原样回传（交错思考 + 工具时强制）；
/// - doubao：方舟文档明确要求多轮对话保留历史 `reasoning_content`，由模型
///   自行判断是否纳入推理输入；
/// - local / custom / openclaw：自托管服务，额外字段会被透传或静默忽略。
/// 明确不支持的不在此列（如 Mistral 会拒收未知字段、Google/OpenAI/Azure
/// 无此概念）——对这些服务商即使开关打开也不会回传。
pub(crate) fn supports_thinking_passthrough(provider: &str) -> bool {
    matches!(
        provider,
        "anthropic"
            | "moonshot"
            | "deepseek"
            | "aliyun"
            | "zhipu"
            | "doubao"
            | "local"
            | "custom"
            | "openclaw"
    )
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

/// 对 OpenAI 兼容的 provider 追加各家开启「保留思考」所需的额外请求参数。
/// 只在开关打开且 provider 支持时调用。
pub(crate) fn apply_thinking_passthrough_params(
    body: &mut serde_json::Value,
    provider: &str,
    model: &str,
) {
    match provider {
        "aliyun" => {
            // Qwen3.6+：模型读取历史消息里的 reasoning_content
            body["preserve_thinking"] = serde_json::json!(true);
        }
        "zhipu" => {
            // GLM 保留式思考：标准端点默认关闭，需显式 clear_thinking=false
            body["thinking"] = serde_json::json!({ "type": "enabled", "clear_thinking": false });
        }
        "moonshot" if model.contains("k2.6") => {
            // kimi-k2.6 需要显式 keep all；k2.7-code 恒保留、k3 恒保留且
            // 拒绝 thinking 参数，这两种只回传 reasoning_content 即可
            body["thinking"] = serde_json::json!({ "type": "enabled", "keep": "all" });
        }
        _ => {}
    }
}

/// 用户「思考模式」开关落到请求里。
///
/// 这几家的新一代模型默认就开着思考，所以真正需要下发的是**关闭**；打开时
/// 什么都不发，让模型用默认档位——这样既不会给不支持该字段的老模型塞未知
/// 字段，也不用去猜每一代模型的默认行为。
pub(crate) fn apply_thinking_switch(
    body: &mut serde_json::Value,
    provider: &str,
    model: &str,
    enable_thinking: bool,
) {
    if enable_thinking {
        return;
    }
    match provider {
        "aliyun" => body["enable_thinking"] = serde_json::json!(false),
        // 智谱只有 4.5 及之后（含 glm-5）接受 `thinking` 字段，老的 glm-4
        // 收到未知参数会直接报参数错误，所以按型号收窄。
        "zhipu"
            if model.contains("glm-4.5") || model.contains("glm-4.6") || model.contains("glm-5") =>
        {
            body["thinking"] = serde_json::json!({ "type": "disabled" })
        }
        // 豆包：方舟当前文生文模型都支持 thinking.type
        "doubao" => body["thinking"] = serde_json::json!({ "type": "disabled" }),
        "moonshot" => {
            // k3 系列不接受 thinking 参数（改用 reasoning_effort 调档），
            // k2.7-code 接受 thinking 但拒绝 disabled（它只能思考）。
            let always_thinking = model.contains("k3") || model.contains("k2.7-code");
            if !always_thinking {
                body["thinking"] = serde_json::json!({ "type": "disabled" });
            }
        }
        // DeepSeek：只有 V4 系（deepseek-flash / deepseek-v4-pro）有这个开关，
        // 老的 deepseek-chat / deepseek-reasoner 不接受。
        "deepseek" if is_deepseek_thinking_model(model) => {
            body["thinking"] = serde_json::json!({ "type": "disabled" })
        }
        _ => {}
    }
}

/// 写入输出上限。OpenAI 自 o 系列起改用 `max_completion_tokens`，推理模型
/// 收到 `max_tokens` 会被直接拒绝；其余 OpenAI 兼容服务商仍然只认
/// `max_tokens`，所以按 provider 分流。
pub(crate) fn apply_max_tokens(body: &mut serde_json::Value, provider: &str, max_tokens: Option<u32>) {
    let Some(v) = max_tokens else { return };
    if provider == "openai" {
        body["max_completion_tokens"] = serde_json::json!(v);
    } else {
        body["max_tokens"] = serde_json::json!(v);
    }
}

/// 界面只提供三档强度（低/中/高），各服务商的枚举并不一样，这里统一按官方
/// 文档映射；厂商只认 low/high 的，medium 折到 high（官方文档自己的映射也是
/// 这个方向）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ThinkingEffort {
    Low,
    Medium,
    High,
}

impl ThinkingEffort {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "low" | "minimal" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" | "xhigh" | "max" => Some(Self::High),
            _ => None,
        }
    }

    pub(crate) fn as_fine(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    pub(crate) fn as_coarse(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium | Self::High => "high",
        }
    }

    pub(crate) fn as_gemini_level(self) -> &'static str {
        match self {
            Self::Low => "LOW",
            Self::Medium => "MEDIUM",
            Self::High => "HIGH",
        }
    }

    /// Gemini 2.5 及更早只有 token 预算，没有档位，这里给三档一个可读的预算。
    pub(crate) fn as_gemini_budget(self) -> u32 {
        match self {
            Self::Low => 2048,
            Self::Medium => 8192,
            Self::High => 24576,
        }
    }
}

pub(crate) fn is_openai_reasoning_model(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.starts_with("o1")
        || m.starts_with("o3")
        || m.starts_with("o4")
        || m.starts_with("gpt-5")
        || m.starts_with("gpt-6")
        || m.contains("codex")
}

/// DeepSeek 当前官方文档只列了 V4 系（`deepseek-flash` / `deepseek-v4-pro`）；
/// 老的 `deepseek-chat` / `deepseek-reasoner` 不接受新的思考参数。
pub(crate) fn is_deepseek_thinking_model(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.contains("v4") || m.contains("flash")
}

pub(crate) fn is_zhipu_effort_model(model: &str) -> bool {
    model.to_ascii_lowercase().contains("glm-5")
}

/// MiniMax-M3 官方明确忽略 `reasoning_effort`；M4 / M3.1-Flash 支持。
pub(crate) fn is_minimax_effort_model(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.contains("m4") || m.contains("m3.1") || m.contains("flash")
}

/// 这家服务商 + 这个型号是否接受「思考强度」参数。与
/// `apply_reasoning_effort` 里的分支保持同步，前端据此决定要不要显示档位选择。
pub fn provider_supports_effort(provider: &str, model: &str) -> bool {
    match provider {
        "openai" => is_openai_reasoning_model(model),
        "deepseek" => is_deepseek_thinking_model(model),
        "moonshot" => model.to_ascii_lowercase().contains("k3"),
        "zhipu" => is_zhipu_effort_model(model),
        "doubao" => true,
        "minimax" => is_minimax_effort_model(model),
        "google" | "local" | "custom" | "openclaw" => true,
        _ => false,
    }
}

/// 把界面的思考强度落到请求里。只有文档明确支持的字段才会发；不支持的
/// 服务商宁可什么都不发，也不去赌它对未知字段的宽容度。
pub(crate) fn apply_reasoning_effort(
    body: &mut serde_json::Value,
    provider: &str,
    model: &str,
    enable_thinking: bool,
    effort: Option<&str>,
) {
    let Some(effort) = effort.and_then(ThinkingEffort::parse) else {
        return;
    };
    if !provider_supports_effort(provider, model) {
        return;
    }
    // 思考开关关着时，这几家会收到 thinking=disabled，再发强度没有意义。
    // 没有开关的服务商（OpenAI 推理模型、MiniMax M4）档位就是唯一的思考控制，
    // 不受此限。
    if !enable_thinking && provider_has_thinking_switch(provider) {
        return;
    }
    match provider {
        "google" => {
            body["generationConfig"]["thinkingConfig"] = google_thinking_config(model, Some(effort));
        }
        "deepseek" | "moonshot" | "zhipu" => {
            body["reasoning_effort"] = serde_json::json!(effort.as_coarse())
        }
        "openai" | "doubao" | "minimax" | "local" | "custom" | "openclaw" => {
            body["reasoning_effort"] = serde_json::json!(effort.as_fine())
        }
        _ => {}
    }
}

/// OpenAI 的提示词缓存路由键：同一会话固定一个值，缓存命中率更稳。官方说明
/// 它取代了旧的 `user` 字段。只对 OpenAI 发——其他兼容服务商对未知字段的
/// 容忍度参差不齐。
pub(crate) fn apply_prompt_cache_key(body: &mut serde_json::Value, provider: &str, session_id: &str) {
    if provider == "openai" && !session_id.is_empty() {
        body["prompt_cache_key"] = serde_json::json!(session_id);
    }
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

pub(crate) fn build_headers(provider: &str, api_key: &str) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CONTENT_TYPE,
        "application/json".parse().unwrap(),
    );
    headers.insert(
        reqwest::header::ACCEPT,
        "text/event-stream".parse().unwrap(),
    );

    match provider {
        "google" => {
            headers.insert("x-goog-api-key", api_key.parse().unwrap());
        }
        "azure" => {
            headers.insert("api-key", api_key.parse().unwrap());
        }
        "anthropic" => {
            headers.insert("x-api-key", api_key.parse().unwrap());
            headers.insert("anthropic-version", "2023-06-01".parse().unwrap());
        }
        "local" => {
            // 本地模型（如 Ollama）不需要鉴权
            // 不用加 Authorization 头
        }
        _ => {
            headers.insert(
                reqwest::header::AUTHORIZATION,
                format!("Bearer {}", api_key).parse().unwrap(),
            );
        }
    }

    headers
}

// 遮蔽密钥，只显示末尾 N 个字符

pub(crate) fn mask_secret(s: &str, show_last: usize) -> String {
    if s.len() <= show_last {
        "****".to_string()
    } else {
        let keep = &s[s.len() - show_last..];
        format!("{}{}", "*".repeat(s.len() - show_last), keep)
    }
}

pub(crate) fn mask_auth_header_value(value: &str) -> String {
    if value.starts_with("Bearer ") {
        let key = &value[7..];
        format!("Bearer {}", mask_secret(key, 4))
    } else {
        mask_secret(value, 4)
    }
}

// 解析一行 SSE，提取出内容或者工具调用
