// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

/// 一轮已经执行完的工具调用：模型随调用一起说的话、它发起的调用、以及各调用
/// （已压缩过的）结果。
#[derive(Debug)]
pub(crate) struct ToolRound {
    pub text: String,
    pub calls: Vec<ToolCall>,
    pub results: Vec<serde_json::Value>,
}

/// 模型想要执行的一次工具调用，已经完整解析好、可以直接派发。和上面私有的、
/// 仅用于流式场景的 `ToolCall`/`ToolFunction` 不同：这是 `run_turn`
/// （Workspace Agent 循环）使用的多轮、非流式版本，其中 `arguments` 已经是
/// 解析好的 JSON 值，而不是还需要拼接的字符串片段。
#[derive(Debug, Clone)]
pub struct PendingToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

/// 一次 `run_turn` 往返的结果。
#[derive(Debug)]
pub enum TurnOutcome {
    Text(String),
    ToolCalls(Vec<PendingToolCall>),
}

/// 一次往返里模型产出的思考内容。两半各有用途，不能互相替代：
///
/// - `text`：reasoning 文本（OpenAI 系的 reasoning_content、Anthropic 思考块拼起来的文本）。
///   落库、供“历史思考回传”里的文本形式使用；不当作回复内容展示给用户。
/// - `blocks`：Anthropic 思考块原文（含 signature）。只能原样回传，不能从文本重拼。
/// - `raw_blocks`：Anthropic 这一轮返回的完整 content 块（thinking + tool_use，按原顺序）。
///   工具轮内部回放时直接用它：思考块要求“完整且未修改”，原样放回比重新拼一遍安全得多
///   （交错思考时“思考块、tool_use、思考块、tool_use”的顺序也才保得住）。
#[derive(Debug, Clone, Default)]
pub struct TurnThinking {
    pub text: Option<String>,
    pub blocks: Vec<serde_json::Value>,
    pub raw_blocks: Option<Vec<serde_json::Value>>,
}

impl TurnThinking {
    pub fn is_empty(&self) -> bool {
        self.text.is_none() && self.blocks.is_empty()
    }
}

/// `run_turn` 的完整返回：结果本身 + 这次往返的思考内容。
#[derive(Debug)]
pub struct TurnResult {
    pub outcome: TurnOutcome,
    pub thinking: TurnThinking,
    /// 本轮结束原因原文（`finish_reason` / `stop_reason` / `finishReason`）。
    /// Workspace Agent 用 `stop_reason_is_incomplete` 判断回复是否被截断。
    pub stop_reason: Option<String>,
}

// ============ 子模块 ============
//
// - tool_result: 工具结果的裁剪与展示、轮次预算
// - finalize: 一轮收尾（正文产出、用量上报）
// - thinking: 思考块提取（Anthropic blocks / OpenAI reasoning）
// - run: 工具循环回合的执行与取消

mod finalize;
mod run;
mod thinking;
mod tool_result;

pub(crate) use finalize::*;
pub(crate) use run::*;
pub use run::run_turn;
pub(crate) use thinking::*;
pub(crate) use tool_result::*;
