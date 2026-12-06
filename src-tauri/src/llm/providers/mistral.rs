// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Mistral：图片用裸 data URI（不是 {"url": ...}），且不接受 stream_options。

pub(crate) const HAS_THINKING_SWITCH: bool = false;
pub(crate) const SUPPORTS_PASSTHROUGH: bool = false;

pub(crate) const SEND_STREAM_OPTIONS: bool = false;


pub(crate) fn image_value(data_uri: String) -> serde_json::Value {
    serde_json::json!(data_uri)
}
