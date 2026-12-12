// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! DeepSeek：V4 系才有 thinking 开关与强度。

use super::*;

pub(crate) const HAS_THINKING_SWITCH: bool = true;
pub(crate) const SUPPORTS_PASSTHROUGH: bool = true;

/// 官方文档只列了 V4 系（deepseek-flash / deepseek-v4-pro）；
/// 老的 deepseek-chat / deepseek-reasoner 不接受新的思考参数。
fn is_thinking_model(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.contains("v4") || m.contains("flash")
}

pub(crate) fn apply_thinking_switch(body: &mut serde_json::Value, model: &str) {
    if is_thinking_model(model) {
        body["thinking"] = serde_json::json!({ "type": "disabled" });
    }
}

pub(crate) fn supports_effort(model: &str) -> bool {
    is_thinking_model(model)
}

pub(crate) fn apply_effort(body: &mut serde_json::Value, effort: ThinkingEffort) {
    body["reasoning_effort"] = serde_json::json!(effort.as_coarse());
}
