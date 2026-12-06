// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

/**
 * LLM 聊天模块
 * 
 * 功能说明:
 * - 支持多种 LLM 提供商 (OpenAI, Anthropic, Google 等)
 * - 流式响应处理 (Server-Sent Events)
 * - MCP 工具集成
 * - 会话和消息管理
 */

use crate::commands::constants::{
    DEFAULT_LLM_RETRY_COUNT, DEFAULT_LLM_RETRY_INTERVAL_SECS, LLM_CONNECT_TIMEOUT,
    LLM_REQUEST_TIMEOUT, LLM_STREAM_READ_TIMEOUT,
};
use crate::commands::mcp::{get_all_mcp_tools, call_mcp_tool_with_context, BuiltinToolContext, MCPTool};
use crate::commands::file_tools::{self, FileAccessRule};
use crate::commands::skills::{read_skill_resource_text, Skill};
use crate::db::DbState;
use keyring::Entry as KeyringEntry;
use futures::StreamExt;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use thiserror::Error;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// 普通 Chat 的保护线。这里是确定性压缩，不会再调用一个模型产生费用或新失败链路。
const DEFAULT_MAX_TOOL_ROUNDS: usize = 20;
const MAX_TOOL_ROUNDS: usize = 100;
const TOOL_RESULT_TOKEN_BUDGET: usize = 6_000;
const TOOL_ROUND_TOKEN_BUDGET: usize = 12_000;
const TOOL_RESULT_CHAR_BUDGET: usize = TOOL_RESULT_TOKEN_BUDGET * 4;

// ============ 子模块 ============
//
// - types: 请求/响应/事件数据结构
// - providers: 每家服务商一个模块（线格式 + 各家差异）
// - provider: 服务商清单、能力查询、端点与请求头
// - request: 各服务商的请求体构造与历史消息拼装
// - stream: HTTP 客户端、SSE 解析、流式读取与事件上报
// - turn: 工具调用循环、单轮执行与收尾
// - compact: 上下文压缩
// - commands: 对前端暴露的 Tauri 命令

pub(crate) mod providers;
pub(crate) mod types;
pub(crate) mod provider;
pub(crate) mod request;
pub(crate) mod stream;
pub(crate) mod turn;
pub(crate) mod compact;
pub(crate) mod commands;

#[cfg(test)]
mod tests;

pub(crate) use provider::*;
pub(crate) use providers::*;
pub(crate) use request::*;
pub(crate) use stream::*;
pub(crate) use turn::*;
pub(crate) use compact::*;
pub(crate) use commands::*;

pub use types::{
    ChatMessage, ChatSession, CompactChatContextRequest, CompactChatContextResult, ContextCompaction,
    ImageAttachment, LLMError, SendMessageRequest, StreamChunk, TokenUsage, TokenUsageEvent,
    ToolCallEvent, VideoAttachment,
};
pub use provider::{supports_thinking, supports_thinking_effort};
pub use request::{append_text_reply, append_tool_round, build_native_messages, build_skill_context};
pub use turn::{run_turn, PendingToolCall, TurnOutcome, TurnResult, TurnThinking};
pub use commands::{cancel_stream, compact_chat_context, stream_message};
