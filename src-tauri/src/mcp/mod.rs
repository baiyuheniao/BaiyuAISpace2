// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

/**
 * MCP (Model Context Protocol) 模块
 * 
 * 功能说明:
 * - MCP 服务器管理 (stdio/SSE/HTTP 类型)
 * - 工具列表获取
 * - 工具调用
 * - 服务器连接测试
 * 
 * MCP 服务器类型:
 * - stdio: 标准输入输出 (本地进程)
 * - SSE: 服务器发送事件
 * - HTTP: HTTP API
 */

use crate::constants::{MCP_HTTP_TIMEOUT, MCP_STDIO_TIMEOUT, MCP_TOOL_CALL_TIMEOUT};
use crate::db::DbState;
use once_cell::sync::Lazy;
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::Mutex;
use tokio::sync::oneshot;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;
use tauri::{AppHandle, Emitter, Manager, State};

// ============ 子模块 ============
//
// - types: MCP 数据类型与错误（含 JSON-RPC 内部结构）
// - client: MCP 协议客户端（stdio/HTTP 握手、tools/list、tools/call）
// - builtin: 进程内内置工具（网页搜索/抓取、终端、提问、演示工具）
// - approvals: 聊天里的提问/终端审批往返状态
// - commands: 对前端暴露的 Tauri 命令

pub(crate) mod types;
pub(crate) mod client;
pub(crate) mod builtin;
pub(crate) mod file_tools;
pub(crate) mod approvals;
pub(crate) mod commands;

pub(crate) use types::*;
pub(crate) use client::*;
pub(crate) use builtin::*;
pub(crate) use approvals::*;
pub(crate) use commands::*;

// 供 crate 其他模块（main.rs 的命令注册、llm、workspace、db）直接使用的名字
pub use types::{MCPConnectionTestResult, MCPError, MCPServer, MCPServerType, MCPTool};
pub use client::{call_mcp_tool, call_mcp_tool_with_context, get_all_mcp_tools};
pub use builtin::set_builtin_fetch_allow_local_network;
pub use approvals::{PendingChatQuestions, PendingChatToolApprovals};
pub use commands::{create_mcp_server, delete_mcp_server, get_mcp_tools, list_mcp_servers, test_mcp_connection};
