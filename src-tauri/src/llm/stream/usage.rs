// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! token 用量合并与结束原因（截断/被拦截）提示

use super::*;

pub(crate) fn parse_openai_usage(json: &serde_json::Value) -> Option<TokenUsage> {
    let usage = json.get("usage")?;
    Some(TokenUsage {
        prompt_tokens: usage.get("prompt_tokens")?.as_u64()?,
        completion_tokens: usage.get("completion_tokens")?.as_u64()?,
        total_tokens: usage.get("total_tokens")?.as_u64()?,
    })
}

/// 停止原因是否意味着「这一轮没正常结束」：达到输出上限、上下文超长、被安全
/// 策略拦截，或模型拒答。这些情况下正文即使看起来完整，也不该当作正常收尾。
pub(crate) fn stop_reason_is_incomplete(reason: Option<&str>) -> bool {
    matches!(
        reason.map(|r| r.to_ascii_uppercase()).as_deref(),
        Some(
            "LENGTH"
                | "MAX_TOKENS"
                | "MODEL_CONTEXT_WINDOW_EXCEEDED"
                | "CONTINUATION"
                | "CONTENT_FILTER"
                | "REFUSAL"
                | "SAFETY"
                | "RECITATION"
                | "BLOCKLIST"
                | "PROHIBITED_CONTENT"
                | "SPII"
                | "IMAGE_SAFETY"
                | "IMAGE_PROHIBITED_CONTENT"
                | "IMAGE_RECITATION"
                | "ESCALATION"
                | "PUP_LIMITED_DISABLED"
        )
    )
}

/// 把停止原因友好化显示
pub(crate) fn stop_reason_notice(reason: &str) -> String {
    match reason.to_ascii_uppercase().as_str() {
        "LENGTH" | "MAX_TOKENS" => "已达到模型输出上限，回答被截断".to_string(),
        "MODEL_CONTEXT_WINDOW_EXCEEDED" => "上下文超出模型窗口，回答被截断".to_string(),
        "CONTINUATION" => "本次生成未完成，回答被截断".to_string(),
        "CONTENT_FILTER" | "REFUSAL" => "模型拒绝继续生成这段内容".to_string(),
        "SAFETY" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII" | "RECITATION"
        | "IMAGE_SAFETY" | "IMAGE_PROHIBITED_CONTENT" | "IMAGE_RECITATION" | "ESCALATION"
        | "PUP_LIMITED_DISABLED" => "内容被服务商的安全策略拦截".to_string(),
        other => format!("模型未正常结束（{}）", other),
    }
}

/// 合并 Anthropic 分两帧到达的用量：输入相加，输出取累计最大值（message_delta
/// 给的是累计值，不是增量）。`total_tokens` 由两者相加得出。
pub(crate) fn merge_usage(total: &mut Option<TokenUsage>, usage: TokenUsage) {
    match total {
        Some(sum) => {
            sum.prompt_tokens += usage.prompt_tokens;
            sum.completion_tokens = sum.completion_tokens.max(usage.completion_tokens);
            sum.total_tokens = sum.prompt_tokens + sum.completion_tokens;
        }
        None => {
            *total = Some(TokenUsage {
                prompt_tokens: usage.prompt_tokens,
                completion_tokens: usage.completion_tokens,
                total_tokens: usage.prompt_tokens + usage.completion_tokens,
            })
        }
    }
}

pub(crate) fn add_usage(total: &mut Option<TokenUsage>, usage: Option<TokenUsage>) {
    let Some(usage) = usage else { return };
    match total {
        Some(sum) => {
            sum.prompt_tokens += usage.prompt_tokens;
            sum.completion_tokens += usage.completion_tokens;
            sum.total_tokens += usage.total_tokens;
        }
        None => *total = Some(usage),
    }
}
