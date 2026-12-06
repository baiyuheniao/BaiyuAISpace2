// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 智谱 GLM：`thinking` 字段与保留式思考。

use super::*;

pub(crate) const HAS_THINKING_SWITCH: bool = true;
pub(crate) const SUPPORTS_PASSTHROUGH: bool = true;

/// 只有 4.5 及之后（含 glm-5）接受 `thinking`，老的 glm-4 会报参数错误。
fn accepts_thinking_field(model: &str) -> bool {
    model.contains("glm-4.5") || model.contains("glm-4.6") || model.contains("glm-5")
}

pub(crate) fn apply_thinking_switch(body: &mut serde_json::Value, model: &str) {
    if accepts_thinking_field(model) {
        body["thinking"] = serde_json::json!({ "type": "disabled" });
    }
}

/// 标准端点默认关闭保留式思考，需显式 clear_thinking=false。
pub(crate) fn apply_passthrough(body: &mut serde_json::Value, _model: &str) {
    body["thinking"] = serde_json::json!({ "type": "enabled", "clear_thinking": false });
}

pub(crate) fn supports_effort(model: &str) -> bool {
    model.to_ascii_lowercase().contains("glm-5")
}

pub(crate) fn apply_effort(body: &mut serde_json::Value, effort: ThinkingEffort) {
    body["reasoning_effort"] = serde_json::json!(effort.as_coarse());
}
