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
use super::*;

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


/// 前端据此决定要不要显示「思考强度」档位选择。必须与
/// `apply_reasoning_effort` 的分支保持同步，否则会出现「能选但没发」的空操作。
#[tauri::command]
pub fn supports_thinking_effort(provider: String, model: String) -> bool {
    provider_supports_effort(&provider, &model)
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
