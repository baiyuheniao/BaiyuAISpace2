// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::db;
use super::meeting::{self, MeetingCheckIn, MeetingConfig, MeetingHandle, MeetingsState};
use super::types::*;
use crate::llm::{
    append_text_reply, append_tool_round, build_native_messages, build_skill_context,
    run_turn_with_cancel, supports_thinking_passthrough, ChatMessage, ImageAttachment,
    PendingToolCall, TurnOutcome, TurnResult, TurnThinking,
};
use crate::commands::mcp::{call_mcp_tool, get_all_mcp_tools, MCPTool};
use crate::commands::file_tools::{self, FileAccessRule};
use crate::db::DbState;
use crate::knowledge_base::commands::{search_knowledge_base, KbState};
use crate::knowledge_base::retrieval::build_context as build_rag_context;
use crate::knowledge_base::types::{RetrievalMode, RetrievalRequest};
use crate::secure_storage;
use chrono::Utc;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use std::path::PathBuf;
use std::fs;
use std::process::Command;
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

// ============ 子模块 ============
//
// - state: 运行期状态容器与唤醒护栏常量
// - approvals: 审批/提案/提问的往返机制
// - messaging: 工作组消息写入、日志与主 Agent 通知
// - agent_loop: Agent 常驻循环与单次唤醒的处理流程
// - tools: Agent 可用工具定义与工具调用分发
// - worktree: 目录配置与 git worktree 操作
// - commands: 对前端暴露的 Tauri 命令

pub(crate) mod state;
pub(crate) mod approvals;
pub(crate) mod messaging;
pub(crate) mod agent_loop;
pub(crate) mod tools;
pub(crate) mod worktree;
pub(crate) mod commands;

#[cfg(test)]
mod tests;

pub(crate) use state::*;
pub(crate) use approvals::*;
pub(crate) use messaging::*;
pub(crate) use agent_loop::*;
pub(crate) use tools::*;
pub(crate) use worktree::*;
pub(crate) use commands::*;

pub use state::{
    AgentHandle, AutoPauseState, PendingProposals, PendingQuestions, PendingRoundsRequests,
    PendingSleepRequests, PendingToolApprovals, ProposalDecision, WakeRateState, WorkspaceState,
};
pub use approvals::{
    workspace_resolve_proposal, workspace_resolve_question, workspace_resolve_rounds_request,
    workspace_resolve_sleep_request, workspace_resolve_tool_approval,
};
pub use messaging::{
    insert_workspace_log, send_workspace_message, send_workspace_message_silent,
    send_workspace_message_with_thinking,
};
pub use worktree::{
    workspace_apply_agent_worktree, workspace_discard_agent_worktree_changes,
    workspace_update_directory, workspace_worktree_status,
};
pub use commands::{
    init_workspace_tables, workspace_create, workspace_create_agent_manual, workspace_delete,
    workspace_delete_agent, workspace_list, workspace_list_agent_tasks, workspace_list_agents,
    workspace_list_logs, workspace_list_messages, workspace_list_pending_events,
    workspace_pause_agent, workspace_resume_agent, workspace_send_user_message,
    workspace_set_scratchpad, workspace_set_task_done, workspace_update_agent,
};
