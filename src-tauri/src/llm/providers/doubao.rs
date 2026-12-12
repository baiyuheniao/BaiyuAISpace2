// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 火山方舟豆包：文生文模型都支持 thinking.type。

use super::*;

pub(crate) const HAS_THINKING_SWITCH: bool = true;
pub(crate) const SUPPORTS_PASSTHROUGH: bool = true;

pub(crate) fn apply_thinking_switch(body: &mut serde_json::Value, _model: &str) {
    body["thinking"] = serde_json::json!({ "type": "disabled" });
}

pub(crate) fn supports_effort(_model: &str) -> bool {
    true
}

pub(crate) fn apply_effort(body: &mut serde_json::Value, effort: ThinkingEffort) {
    body["reasoning_effort"] = serde_json::json!(effort.as_fine());
}
