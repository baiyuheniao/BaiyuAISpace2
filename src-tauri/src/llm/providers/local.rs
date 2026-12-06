// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 自托管服务（local / custom / openclaw）：用 reasoning_effort=none 关思考。

use super::*;

pub(crate) const HAS_THINKING_SWITCH: bool = true;
pub(crate) const SUPPORTS_PASSTHROUGH: bool = true;

/// qwen3.5 这类默认思考的模型在 LM Studio 上 chat_template_kwargs / no_think
/// 都关不掉，只有 reasoning_effort 有效。范围只限自托管服务：远端商业 provider
/// （Mistral 等严格实现）会拒收未知字段。
pub(crate) fn apply_toggle(body: &mut serde_json::Value, provider: &str, enable_thinking: bool) {
    if !enable_thinking && matches!(provider, "local" | "custom" | "openclaw") {
        body["reasoning_effort"] = serde_json::json!("none");
    }
}

pub(crate) fn apply_effort(body: &mut serde_json::Value, effort: ThinkingEffort) {
    body["reasoning_effort"] = serde_json::json!(effort.as_fine());
}
