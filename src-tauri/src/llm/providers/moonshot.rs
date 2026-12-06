// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Moonshot Kimi：k3 / k2.7-code 恒思考，k2.6 需要显式保留。

use super::*;

pub(crate) const HAS_THINKING_SWITCH: bool = true;
pub(crate) const SUPPORTS_PASSTHROUGH: bool = true;

pub(crate) fn apply_thinking_switch(body: &mut serde_json::Value, model: &str) {
    // k3 不接受 thinking 参数（改用 reasoning_effort 调档），
    // k2.7-code 接受 thinking 但拒绝 disabled（它只能思考）。
    let always_thinking = model.contains("k3") || model.contains("k2.7-code");
    if !always_thinking {
        body["thinking"] = serde_json::json!({ "type": "disabled" });
    }
}

pub(crate) fn apply_passthrough(body: &mut serde_json::Value, model: &str) {
    // k2.7-code 恒保留、k3 恒保留且拒绝 thinking 参数，这两种只回传
    // reasoning_content 即可；k2.6 需要显式 keep all。
    if model.contains("k2.6") {
        body["thinking"] = serde_json::json!({ "type": "enabled", "keep": "all" });
    }
}

pub(crate) fn supports_effort(model: &str) -> bool {
    model.to_ascii_lowercase().contains("k3")
}

pub(crate) fn apply_effort(body: &mut serde_json::Value, effort: ThinkingEffort) {
    body["reasoning_effort"] = serde_json::json!(effort.as_coarse());
}
