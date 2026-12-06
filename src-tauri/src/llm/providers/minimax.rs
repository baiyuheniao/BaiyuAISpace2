// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! MiniMax：M4 / M3.1-Flash 支持 reasoning_effort，M3 忽略。

use super::*;

pub(crate) const HAS_THINKING_SWITCH: bool = false;
pub(crate) const SUPPORTS_PASSTHROUGH: bool = false;

pub(crate) fn supports_effort(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.contains("m4") || m.contains("m3.1") || m.contains("flash")
}

pub(crate) fn apply_effort(body: &mut serde_json::Value, effort: ThinkingEffort) {
    body["reasoning_effort"] = serde_json::json!(effort.as_fine());
}
