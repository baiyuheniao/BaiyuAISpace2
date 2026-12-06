// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 阿里云通义（DashScope OpenAI 兼容模式）。

pub(crate) const HAS_THINKING_SWITCH: bool = true;
pub(crate) const SUPPORTS_PASSTHROUGH: bool = true;

pub(crate) fn apply_thinking_switch(body: &mut serde_json::Value, _model: &str) {
    body["enable_thinking"] = serde_json::json!(false);
}

/// Qwen3.6+：模型读取历史消息里的 reasoning_content。
pub(crate) fn apply_passthrough(body: &mut serde_json::Value, _model: &str) {
    body["preserve_thinking"] = serde_json::json!(true);
}
