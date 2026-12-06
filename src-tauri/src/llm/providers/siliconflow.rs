// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! SiliconFlow：默认开启思考，关闭时必须显式传 false。

pub(crate) const HAS_THINKING_SWITCH: bool = true;
pub(crate) const SUPPORTS_PASSTHROUGH: bool = false;

pub(crate) fn apply_toggle(body: &mut serde_json::Value, enable_thinking: bool) {
    body["enable_thinking"] = serde_json::json!(enable_thinking);
    if enable_thinking {
        body["thinking_budget"] = serde_json::json!(8000);
    }
}
