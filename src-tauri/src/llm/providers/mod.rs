// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 每家 LLM 服务商的适配代码。
//!
//! 通用流程（`request.rs` / `stream.rs` / `turn.rs`）只依赖本模块的分发函数，
//! 不再直接写「某家服务商」的分支。三种线格式各有一个实现模块：
//!
//! - `anthropic`：Messages API（content blocks / thinking / cache_control）
//! - `google`：Gemini generateContent（contents / functionDeclarations）
//! - `openai`：OpenAI Chat Completions 兼容格式（大多数服务商共用）
//!
//! 其余模块只承载各自服务商的差异（思考开关、保留思考参数、强度档位、
//! 输出上限字段、图片格式等），默认实现都是空操作。

use super::*;

pub(crate) mod aliyun;
pub(crate) mod anthropic;
pub(crate) mod azure;
pub(crate) mod baidu;
pub(crate) mod deepseek;
pub(crate) mod doubao;
pub(crate) mod google;
pub(crate) mod local;
pub(crate) mod minimax;
pub(crate) mod mistral;
pub(crate) mod moonshot;
pub(crate) mod openai;
pub(crate) mod siliconflow;
pub(crate) mod yi;
pub(crate) mod zhipu;

pub(crate) use anthropic::apply_anthropic_thinking_beta;
/// 生产路径已由 `providers::anthropic::append_continuation_rounds` 内部调用，
/// 这里只为单元测试直接验证块拼装逻辑而重新导出。
#[cfg(test)]
pub(crate) use anthropic::anthropic_tool_round_assistant_blocks;
pub(crate) use google::google_thinking_config;

/// 工具轮次用尽的收尾提示。三种线格式共用同一段文案，放在这里避免三份拷贝漂移。
pub(crate) const FINAL_NOTICE: &str = "工具调用次数已达上限。现在禁止再调用任何工具；请仅基于已有结果给出最终回答，并明确列出仍未完成或无法确认的工作。";

/// 这家服务商在界面上是否有「思考开/关」按钮。
pub(crate) fn provider_has_thinking_switch(provider: &str) -> bool {
    match provider {
        "anthropic" => anthropic::HAS_THINKING_SWITCH,
        "google" => google::HAS_THINKING_SWITCH,
        "openai" => openai::HAS_THINKING_SWITCH,
        "azure" => azure::HAS_THINKING_SWITCH,
        "mistral" => mistral::HAS_THINKING_SWITCH,
        "baidu" => baidu::HAS_THINKING_SWITCH,
        "yi" => yi::HAS_THINKING_SWITCH,
        "minimax" => minimax::HAS_THINKING_SWITCH,
        "siliconflow" => siliconflow::HAS_THINKING_SWITCH,
        "aliyun" => aliyun::HAS_THINKING_SWITCH,
        "zhipu" => zhipu::HAS_THINKING_SWITCH,
        "doubao" => doubao::HAS_THINKING_SWITCH,
        "moonshot" => moonshot::HAS_THINKING_SWITCH,
        "deepseek" => deepseek::HAS_THINKING_SWITCH,
        "local" | "custom" | "openclaw" => local::HAS_THINKING_SWITCH,
        _ => false,
    }
}

/// 官方文档确认支持「历史思考内容回传」（Preserved Thinking）的服务商。
pub(crate) fn supports_thinking_passthrough(provider: &str) -> bool {
    match provider {
        "anthropic" => anthropic::SUPPORTS_PASSTHROUGH,
        "google" => google::SUPPORTS_PASSTHROUGH,
        "openai" => openai::SUPPORTS_PASSTHROUGH,
        "azure" => azure::SUPPORTS_PASSTHROUGH,
        "mistral" => mistral::SUPPORTS_PASSTHROUGH,
        "baidu" => baidu::SUPPORTS_PASSTHROUGH,
        "yi" => yi::SUPPORTS_PASSTHROUGH,
        "minimax" => minimax::SUPPORTS_PASSTHROUGH,
        "siliconflow" => siliconflow::SUPPORTS_PASSTHROUGH,
        "moonshot" => moonshot::SUPPORTS_PASSTHROUGH,
        "deepseek" => deepseek::SUPPORTS_PASSTHROUGH,
        "aliyun" => aliyun::SUPPORTS_PASSTHROUGH,
        "zhipu" => zhipu::SUPPORTS_PASSTHROUGH,
        "doubao" => doubao::SUPPORTS_PASSTHROUGH,
        "local" | "custom" | "openclaw" => local::SUPPORTS_PASSTHROUGH,
        _ => false,
    }
}

/// 这家服务商 + 这个型号是否接受「思考强度」参数。
pub(crate) fn provider_supports_effort(provider: &str, model: &str) -> bool {
    match provider {
        "openai" => openai::supports_effort(model),
        "deepseek" => deepseek::supports_effort(model),
        "moonshot" => moonshot::supports_effort(model),
        "zhipu" => zhipu::supports_effort(model),
        "doubao" => doubao::supports_effort(model),
        "minimax" => minimax::supports_effort(model),
        "google" | "local" | "custom" | "openclaw" => true,
        _ => false,
    }
}

/// 对 OpenAI 兼容的 provider 追加各家开启「保留思考」所需的额外请求参数。
pub(crate) fn apply_thinking_passthrough_params(
    body: &mut serde_json::Value,
    provider: &str,
    model: &str,
) {
    match provider {
        "aliyun" => aliyun::apply_passthrough(body, model),
        "zhipu" => zhipu::apply_passthrough(body, model),
        "moonshot" => moonshot::apply_passthrough(body, model),
        _ => {}
    }
}

/// 用户「思考模式」开关落到请求里（这些服务商默认开启思考，只需要下发关闭）。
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
        "aliyun" => aliyun::apply_thinking_switch(body, model),
        "zhipu" => zhipu::apply_thinking_switch(body, model),
        "doubao" => doubao::apply_thinking_switch(body, model),
        "moonshot" => moonshot::apply_thinking_switch(body, model),
        "deepseek" => deepseek::apply_thinking_switch(body, model),
        _ => {}
    }
}

/// 写入输出上限：OpenAI 用 `max_completion_tokens`，其余兼容服务商用 `max_tokens`。
pub(crate) fn apply_max_tokens(
    body: &mut serde_json::Value,
    provider: &str,
    max_tokens: Option<u32>,
) {
    let Some(v) = max_tokens else { return };
    if provider == "openai" {
        openai::apply_max_tokens(body, v);
    } else {
        openai::apply_max_tokens_compat(body, v);
    }
}

/// 把界面的思考强度落到请求里。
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
    if !enable_thinking && provider_has_thinking_switch(provider) {
        return;
    }
    match provider {
        "google" => {
            body["generationConfig"]["thinkingConfig"] = google_thinking_config(model, Some(effort));
        }
        "deepseek" => deepseek::apply_effort(body, effort),
        "moonshot" => moonshot::apply_effort(body, effort),
        "zhipu" => zhipu::apply_effort(body, effort),
        "openai" => openai::apply_effort(body, effort),
        "doubao" => doubao::apply_effort(body, effort),
        "minimax" => minimax::apply_effort(body, effort),
        "local" | "custom" | "openclaw" => local::apply_effort(body, effort),
        _ => {}
    }
}

/// 图片在 OpenAI 兼容请求里怎么放：Mistral 直接把 data URI 当字符串。
pub(crate) fn image_value(provider: &str, data_uri: String) -> serde_json::Value {
    if provider == "mistral" {
        mistral::image_value(data_uri)
    } else {
        serde_json::json!({ "url": data_uri })
    }
}

/// Mistral 的 Chat Completions 文档里没有 `stream_options`，其余兼容服务商都支持。
pub(crate) fn sends_stream_options(provider: &str) -> bool {
    match provider {
        "mistral" => mistral::SEND_STREAM_OPTIONS,
        _ => true,
    }
}

/// OpenAI 的提示词缓存路由键：只对 OpenAI 发。
pub(crate) fn apply_prompt_cache_key(
    body: &mut serde_json::Value,
    provider: &str,
    session_id: &str,
) {
    if provider == "openai" && !session_id.is_empty() {
        body["prompt_cache_key"] = serde_json::json!(session_id);
    }
}
