// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::db;
use super::meeting::{self, MeetingCheckIn, MeetingConfig, MeetingHandle, MeetingsState};
use super::types::*;
use crate::commands::llm::{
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

const PROPOSAL_TIMEOUT_SECS: u64 = 600;
// 单次唤醒的工具轮上限原是写死的常量 8，现改为每个 Agent 可配
// （`WorkspaceAgent::max_tool_rounds`，默认 20，见 types.rs）。
/// 会议轮次（屏障式签到）不计入 Agent 的工具轮上限，否则长会议会被正常
/// 工具轮上限拦腰截断；这个总轮数是防失控的兜底保险丝。
const MAX_TOTAL_ROUNDS_PER_WAKE: u32 = 500;
// 每次唤醒回放的历史条数原是写死的常量 40，现按 Agent 可配
// （`WorkspaceAgent::history_limit`，默认 40，见 types.rs）。
/// 唤醒频率护栏：滑动窗口内唤醒次数超过这个数就自动暂停这个 Agent，防止
/// Agent 间来回搭话失控、无节制消耗 API 调用（多 Agent 自主互聊没有刹车的
/// 那个风险）。正常使用（人工来回对话、一场会议）远远达不到这个频率。
/// 暂停是冷却式的：`WAKE_RATE_COOLDOWN_SECS` 后自动恢复并通知；如果同一个
/// Agent 连续 `WAKE_RATE_ESCALATION_THRESHOLD` 次触发（中间没有一次正常唤醒
/// 把连续计数清零），说明短冷却压不住，升级为 `WAKE_RATE_ESCALATED_COOLDOWN_SECS`
/// 的长冷却，并额外给主 Agent 发消息让它介入判断。
const WAKE_RATE_WINDOW_SECS: i64 = 300;
const MAX_WAKES_PER_WINDOW: usize = 20;
const WAKE_RATE_COOLDOWN_SECS: i64 = 300;
const WAKE_RATE_ESCALATION_THRESHOLD: u32 = 3;
const WAKE_RATE_ESCALATED_COOLDOWN_SECS: i64 = 3600;

/// 一个运行中 Agent 的唤醒信号 + 停止开关。只存在于内存里，但 `main.rs` 的
/// `setup()` 在启动时会对每个活跃 Agent 再调一次 `start_agent_loop`（走的是
/// 同一个函数），所以应用重启后各工作组的 Agent 会恢复运行，而不是永久沉睡。
pub struct AgentHandle {
    pub notify: Arc<Notify>,
    pub cancel: CancellationToken,
}

/// 运行中 Agent 循环的注册表，key 是 agent id（id 是 UUID，天然全局唯一，
/// 所以跨工作组用一个扁平 map 就够了）。
#[derive(Default)]
pub struct WorkspaceState(pub Arc<Mutex<HashMap<String, AgentHandle>>>);

/// 用户对主 Agent 的 `workspace_create_agent` 提议做出的决定。`Approved`
/// 携带的是*最终*的 request，由前端确认卡片填入（它会补上 `api_config_id`/
/// `base_url`，这些是模型不可能知道的）。
pub enum ProposalDecision {
    Approved(Box<CreateAgentRequest>),
    Rejected,
}

#[derive(Default)]
pub struct PendingProposals(pub Arc<Mutex<HashMap<String, oneshot::Sender<ProposalDecision>>>>);

/// 一个子 Agent 待处理的 `workspace_sleep` 请求，key 是生成的 request id。
/// 由主 Agent 调用 `workspace_approve_sleep`/`workspace_reject_sleep` 解决，
/// 或者由用户通过 `workspace_resolve_sleep_request` 直接越权处理——谁先到谁
/// 生效，因为把这条记录从 map 里摘掉这个动作本身就等于拿到了处理权。
#[derive(Default)]
pub struct PendingSleepRequests(pub Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>);

/// 等待裁决的"追加工具轮数"申请，键为 request_id。子 Agent 在本次唤醒的
/// 工具轮配额不够用时通过 `workspace_request_more_rounds` 发起申请并阻塞等待；
/// 主 Agent 用 `workspace_approve_more_rounds`/`workspace_reject_more_rounds`
/// 裁决，用户也可以通过 `workspace_resolve_rounds_request` 越权处理——谁先
/// 摘走 sender，谁的决定生效。超时/取消一律视为拒绝（申请方走强制收尾）。
#[derive(Default)]
pub struct PendingRoundsRequests(pub Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>);

/// 一个待处理的 `workspace_asks` 问题，key 是生成的 question id。由用户通过
/// `workspace_resolve_question` 回答来解决。
#[derive(Default)]
pub struct PendingQuestions(pub Arc<Mutex<HashMap<String, oneshot::Sender<String>>>>);

/// 一个待处理的 MCP 工具调用审批，key 是生成的 approval id。只有在发起调用
/// 的 Agent `require_tool_approval` 为 true 时才会触发——见 `dispatch_tool_call`
/// 的兜底分支。
#[derive(Default)]
pub struct PendingToolApprovals(pub Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>);

/// 每个 Agent 最近的唤醒时间戳（毫秒），是个固定大小的滑动窗口——用来防止
/// 失控互相搭话：如果一个 Agent 在 `WAKE_RATE_WINDOW_SECS` 内被唤醒次数超过
/// `MAX_WAKES_PER_WINDOW`，就自动暂停它。刻意只存内存不落库，因为重启会
/// 自然把计数清零，这没问题——这个护栏只需要在单次运行会话内抓住失控行为
/// 就够了。
#[derive(Default)]
pub struct WakeRateState(pub Arc<Mutex<HashMap<String, VecDeque<i64>>>>);

/// 每个 Agent 当前这一次自动暂停的"版本号"（`token`）+ 连续触发计数。
/// `token` 用来让冷却计时器在到点时确认自己对应的仍是最新一次自动暂停——
/// 如果期间用户手动暂停/恢复过，或者又触发了一次新的自动暂停，`token` 会
/// 变化，旧计时器发现对不上就直接放弃，不会去覆盖更新的状态。
#[derive(Default, Clone, Copy)]
pub struct AutoPauseEntry {
    pub consecutive_trips: u32,
    pub token: u64,
}

#[derive(Default)]
pub struct AutoPauseState(pub Arc<Mutex<HashMap<String, AutoPauseEntry>>>);

pub fn init_workspace_tables(conn: &rusqlite::Connection) -> Result<(), rusqlite::Error> {
    db::init_workspace_tables(conn)
}

// ---------------------------------------------------------------------------
// Tauri command（前端可直接调用的命令）
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn workspace_create(
    request: CreateWorkspaceRequest,
    db_state: State<'_, DbState>,
) -> Result<Workspace, WorkspaceError> {
    if request.name.trim().is_empty() {
        return Err(WorkspaceError::InvalidConfig("工作组名称不能为空".to_string()));
    }
    let now = Utc::now().timestamp_millis();
    let workspace = Workspace {
        id: Uuid::new_v4().to_string(),
        name: request.name,
        description: request.description,
        max_agents: request.max_agents.unwrap_or(DEFAULT_MAX_AGENTS).max(1),
        working_directory: request.working_directory.filter(|path| !path.trim().is_empty()),
        created_at: now,
        updated_at: now,
    };
    let db = db_state.0.lock().await;
    let conn = db::open_conn(&db.path)?;
    db::insert_workspace(&conn, &workspace)?;
    Ok(workspace)
}

#[tauri::command]
pub async fn workspace_list(db_state: State<'_, DbState>) -> Result<Vec<Workspace>, WorkspaceError> {
    let db = db_state.0.lock().await;
    let conn = db::open_conn(&db.path)?;
    db::list_workspaces(&conn)
}

#[tauri::command]
pub async fn workspace_delete(
    workspace_id: String,
    db_state: State<'_, DbState>,
    workspace_state: State<'_, WorkspaceState>,
    meetings: State<'_, MeetingsState>,
) -> Result<(), WorkspaceError> {
    let agent_ids: Vec<String> = {
        let db = db_state.0.lock().await;
        let conn = db::open_conn(&db.path)?;
        db::list_agents(&conn, &workspace_id)?.into_iter().map(|a| a.id).collect()
    };

    {
        let mut handles = workspace_state.0.lock().unwrap();
        for id in &agent_ids {
            if let Some(handle) = handles.remove(id) {
                handle.cancel.cancel();
            }
        }
    }

    // 注销进行中的会议：丢掉注册表里的 sender，阻止新的签到进来；协调器
    // 会在集合超时后因所有人缺席而自行收场。
    {
        let mut map = meetings.0.lock().unwrap();
        map.remove(&workspace_id);
    }

    let db = db_state.0.lock().await;
    let conn = db::open_conn(&db.path)?;
    db::delete_workspace(&conn, &workspace_id)?;
    Ok(())
}

/// 手动创建路径：用户填表单，这里直接生成 Agent 及其后台循环。另一条创建
/// 路径——主 Agent 的 `workspace_create_agent` 工具——在用户通过
/// `workspace_resolve_proposal` 批准提议之后，也会汇入同一个
/// `spawn_agent_internal`，所以两条路径从这里往后就完全一致了。
#[tauri::command]
pub async fn workspace_create_agent_manual(
    request: CreateAgentRequest,
    app_handle: AppHandle,
    workspace_state: State<'_, WorkspaceState>,
) -> Result<WorkspaceAgent, WorkspaceError> {
    spawn_agent_internal(&app_handle, workspace_state.0.clone(), request).await
}

/// 返回包括软删除在内的全部 Agent——前端也需要已删除的那些，才能在历史
/// 消息/日志里正确解析出发送者名字，而不是显示一串原始 UUID；前端自己会
/// 用 `deletedAt` 把它们从活跃名册/下拉框里过滤掉。
#[tauri::command]
pub async fn workspace_list_agents(
    workspace_id: String,
    db_state: State<'_, DbState>,
) -> Result<Vec<WorkspaceAgent>, WorkspaceError> {
    let db = db_state.0.lock().await;
    let conn = db::open_conn(&db.path)?;
    db::list_agents_including_deleted(&conn, &workspace_id)
}

/// 把用户的编辑应用到一个已存在的 Agent（名字/模型/提示词/工具权限/RAG 配置）。
/// 刻意不重启 Agent 的后台循环——`process_agent_wake` 每次唤醒开始时都会
/// 从数据库重新读一遍这一行，所以普通配置更新在它下一轮就会生效。
#[tauri::command]
pub async fn workspace_update_agent(
    request: UpdateAgentRequest,
    db_state: State<'_, DbState>,
) -> Result<WorkspaceAgent, WorkspaceError> {
    if request.name.trim().is_empty() || request.provider.trim().is_empty() || request.model.trim().is_empty() {
        return Err(WorkspaceError::InvalidConfig("name/provider/model 不能为空".to_string()));
    }
    let db = db_state.0.lock().await;
    let conn = db::open_conn(&db.path)?;
    db::update_agent(&conn, &request)?;
    db::get_agent(&conn, &request.id)?.ok_or_else(|| WorkspaceError::AgentNotFound(request.id.clone()))
}

#[tauri::command]
pub async fn workspace_delete_agent(
    agent_id: String,
    db_state: State<'_, DbState>,
    workspace_state: State<'_, WorkspaceState>,
) -> Result<(), WorkspaceError> {
    {
        let mut handles = workspace_state.0.lock().unwrap();
        if let Some(handle) = handles.remove(&agent_id) {
            handle.cancel.cancel();
        }
    }
    let db = db_state.0.lock().await;
    let conn = db::open_conn(&db.path)?;
    db::delete_agent(&conn, &agent_id)?;
    Ok(())
}

/// 手动紧急停止：立刻把 Agent 标记为 Paused，此后它的循环每次唤醒都会
/// 空操作跳过，直到被恢复。不会取消当前这一轮已经在跑的工作（那一轮会
/// 正常跑完）；只是阻止*下一轮*开始。
#[tauri::command]
pub async fn workspace_pause_agent(
    agent_id: String,
    app_handle: AppHandle,
) -> Result<(), WorkspaceError> {
    let agent = load_agent(&app_handle, &agent_id).await?.ok_or_else(|| WorkspaceError::AgentNotFound(agent_id.clone()))?;
    set_agent_status(&app_handle, &agent_id, AgentStatus::Paused).await;
    insert_workspace_log(&app_handle, &agent.workspace_id, Some(agent_id.clone()), "paused", format!("「{}」已手动暂停", agent.name)).await;
    // 手动暂停优先级更高：让任何正在冷却中的自动恢复计时器失效，避免它到点
    // 后把用户刚下的手动暂停指令当成自己那次自动暂停给恢复掉。
    {
        let pause_state = app_handle.state::<AutoPauseState>();
        let mut map = pause_state.0.lock().unwrap();
        map.entry(agent_id.clone()).or_default().token += 1;
    }
    Ok(())
}

#[tauri::command]
pub async fn workspace_resume_agent(
    agent_id: String,
    app_handle: AppHandle,
    workspace_state: State<'_, WorkspaceState>,
) -> Result<(), WorkspaceError> {
    let agent = load_agent(&app_handle, &agent_id).await?.ok_or_else(|| WorkspaceError::AgentNotFound(agent_id.clone()))?;
    set_agent_status(&app_handle, &agent_id, AgentStatus::Idle).await;
    insert_workspace_log(&app_handle, &agent.workspace_id, Some(agent_id.clone()), "resumed", format!("「{}」已恢复运行", agent.name)).await;
    // 暂停期间到达的消息，其唤醒已经消耗掉了 `Notify` 的 permit（然后在暂停
    // 检查那里被空操作跳过了）——如果这里不显式再 notify 一次，积压的消息
    // 就会一直没人回应，直到某条不相关的未来消息碰巧再把循环唤醒。
    if let Some(handle) = workspace_state.0.lock().unwrap().get(&agent_id) {
        handle.notify.notify_one();
    }
    Ok(())
}

/// 用户往工作组里发一条消息——发给某个具体 Agent，或者用
/// `to_agent_id: "all"` 广播给所有人。一个刚创建的 Agent 也是靠这个拿到
/// 第一次唤醒：Agent 的循环起步时是沉睡的（挂在自己的 `Notify` 上），只有
/// 真的有消息发给它才会开始跑，所以一个全新的 Agent 永远不会在零上下文
/// 的情况下被要求回复。
#[tauri::command]
pub async fn workspace_send_user_message(
    workspace_id: String,
    to_agent_id: String,
    content: String,
    images: Option<Vec<ImageAttachment>>,
    app_handle: AppHandle,
) -> Result<(), WorkspaceError> {
    let images = images.unwrap_or_default();
    if content.trim().is_empty() && images.is_empty() {
        return Err(WorkspaceError::InvalidConfig("消息内容不能为空".to_string()));
    }
    send_workspace_message_impl(&app_handle, &workspace_id, "user", &to_agent_id, &content, images, true, TurnThinking::default()).await;

    // Agent 后台循环只存在于内存中（见 `start_agent_loop`），应用重新启动后
    // 不会自动恢复。如果目标 Agent 的 handle 不存在，上面 `send_workspace_message`
    // 内部的 notify 就静默地什么也没做：消息本身照常存库、照常显示，但不会
    // 有人真正去处理它。这里告诉前端一声，让它能提醒用户，而不是让用户干等
    // 一个永远不会来的回复。
    let has_live_handle = {
        let workspace_state = app_handle.state::<WorkspaceState>();
        let handles = workspace_state.0.lock().unwrap();
        handles.contains_key(&to_agent_id)
    };
    if !has_live_handle {
        if let Ok(Some(agent)) = load_agent(&app_handle, &to_agent_id).await {
            let _ = app_handle.emit(
                "workspace://agent-inactive",
                serde_json::json!({ "agentId": agent.id, "agentName": agent.name }),
            );
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn workspace_list_messages(
    workspace_id: String,
    limit: Option<i64>,
    db_state: State<'_, DbState>,
) -> Result<Vec<WorkspaceMessage>, WorkspaceError> {
    let db = db_state.0.lock().await;
    let conn = db::open_conn(&db.path)?;
    db::list_messages(&conn, &workspace_id, limit.unwrap_or(500))
}

#[tauri::command]
pub async fn workspace_list_logs(
    workspace_id: String,
    limit: Option<i64>,
    db_state: State<'_, DbState>,
) -> Result<Vec<WorkspaceLogEntry>, WorkspaceError> {
    let db = db_state.0.lock().await;
    let conn = db::open_conn(&db.path)?;
    db::list_logs(&conn, &workspace_id, limit.unwrap_or(500))
}

/// 前端响应 `workspace://agent-proposal` 事件调用此命令：用户查看/编辑完
/// 主 Agent 提议的子 Agent 配置后，点了批准或拒绝。`approved` 为 true 时，
/// `request` 必须是完整的、经用户确认的 `CreateAgentRequest`（包括模型从
/// 未提供过的 `api_config_id`/`base_url`）。
#[tauri::command]
pub async fn workspace_resolve_proposal(
    proposal_id: String,
    approved: bool,
    request: Option<CreateAgentRequest>,
    pending: State<'_, PendingProposals>,
    app_handle: AppHandle,
) -> Result<(), WorkspaceError> {
    let sender = {
        let mut map = pending.0.lock().unwrap();
        map.remove(&proposal_id)
    };
    let Some(sender) = sender else {
        // 发起这条等待的阻塞调用已经不在了（超时收场、被别人抢先处理，或者
        // 应用重启过）。顺手把数据库里的记录也标掉并广播移除，免得它变成一张
        // 永远点不动的僵尸卡片。
        mark_pending_event_resolved(&app_handle, &proposal_id).await;
        return Err(WorkspaceError::NotFound(format!("提议 {} 已过期或已被处理", proposal_id)));
    };

    let decision = if approved {
        match request {
            Some(req) => ProposalDecision::Approved(Box::new(req)),
            None => {
                return Err(WorkspaceError::InvalidConfig(
                    "同意创建时必须提供完整的 Agent 配置".to_string(),
                ))
            }
        }
    } else {
        ProposalDecision::Rejected
    };

    let _ = sender.send(decision);
    mark_pending_event_resolved(&app_handle, &proposal_id).await;
    Ok(())
}

/// 让用户绕过主 Agent，直接批准/拒绝一个子 Agent 待处理的 `workspace_sleep`
/// 请求——对应设计文档里"用户也能直接代为批准/拒绝"这条越权规则。谁先把
/// 这条记录从 map 里摘掉（这里，或者主 Agent 调用 `workspace_approve_sleep`/
/// `workspace_reject_sleep`），谁的决定就真正生效。
#[tauri::command]
pub async fn workspace_resolve_sleep_request(
    request_id: String,
    approved: bool,
    pending: State<'_, PendingSleepRequests>,
    app_handle: AppHandle,
) -> Result<(), WorkspaceError> {
    let sender = {
        let mut map = pending.0.lock().unwrap();
        map.remove(&request_id)
    };
    let Some(sender) = sender else {
        mark_pending_event_resolved(&app_handle, &request_id).await;
        return Err(WorkspaceError::NotFound(format!("休眠请求 {} 已过期或已被处理", request_id)));
    };
    let _ = sender.send(approved);
    mark_pending_event_resolved(&app_handle, &request_id).await;
    Ok(())
}

/// 用户对"追加工具轮数"申请的越权裁决——与休眠申请同款规则：主 Agent 的
/// 审批工具和这里谁先摘走 sender，谁的决定生效。
#[tauri::command]
pub async fn workspace_resolve_rounds_request(
    request_id: String,
    approved: bool,
    pending: State<'_, PendingRoundsRequests>,
    app_handle: AppHandle,
) -> Result<(), WorkspaceError> {
    let sender = {
        let mut map = pending.0.lock().unwrap();
        map.remove(&request_id)
    };
    let Some(sender) = sender else {
        mark_pending_event_resolved(&app_handle, &request_id).await;
        return Err(WorkspaceError::NotFound(format!("轮数申请 {} 已过期或已被处理", request_id)));
    };
    let _ = sender.send(approved);
    mark_pending_event_resolved(&app_handle, &request_id).await;
    Ok(())
}

/// 前端在用户对着 `workspace://question` 事件弹出的卡片输入完答案后调用。
#[tauri::command]
pub async fn workspace_resolve_question(
    question_id: String,
    answer: String,
    pending: State<'_, PendingQuestions>,
    app_handle: AppHandle,
) -> Result<(), WorkspaceError> {
    let sender = {
        let mut map = pending.0.lock().unwrap();
        map.remove(&question_id)
    };
    let Some(sender) = sender else {
        mark_pending_event_resolved(&app_handle, &question_id).await;
        return Err(WorkspaceError::NotFound(format!("问题 {} 已过期或已被处理", question_id)));
    };
    let _ = sender.send(answer);
    mark_pending_event_resolved(&app_handle, &question_id).await;
    Ok(())
}

/// 列出这个工作组里所有还在等人工决策的事项——前端在选中一个工作组时会拉
/// 一次，这样即便页面（或整个应用）没打开期间提出了提议/休眠请求/问题，
/// 它们也不会像与之配对的一次性事件那样直接丢失。
#[tauri::command]
pub async fn workspace_list_pending_events(
    workspace_id: String,
    db_state: State<'_, DbState>,
) -> Result<Vec<WorkspacePendingEvent>, WorkspaceError> {
    let db = db_state.0.lock().await;
    let conn = db::open_conn(&db.path)?;
    db::list_unresolved_pending_events(&conn, &workspace_id)
}

/// 前端在用户批准/拒绝一张 `workspace://tool-approval` 卡片后调用。
/// `remember` 为 true 且是批准时，把该工具写进这个 Agent 的白名单——之后
/// 同一工具对它不再弹审批（下次唤醒起生效；编辑表单可撤销）。
#[tauri::command]
pub async fn workspace_resolve_tool_approval(
    approval_id: String,
    approved: bool,
    remember: Option<bool>,
    agent_id: Option<String>,
    tool_name: Option<String>,
    pending: State<'_, PendingToolApprovals>,
    db_state: State<'_, DbState>,
    app_handle: AppHandle,
) -> Result<(), WorkspaceError> {
    let sender = {
        let mut map = pending.0.lock().unwrap();
        map.remove(&approval_id)
    };
    let Some(sender) = sender else {
        mark_pending_event_resolved(&app_handle, &approval_id).await;
        return Err(WorkspaceError::NotFound(format!("工具调用审批 {} 已过期或已被处理", approval_id)));
    };

    if approved && remember.unwrap_or(false) {
        if let (Some(agent_id), Some(tool_name)) = (agent_id, tool_name) {
            let db = db_state.0.lock().await;
            match db::open_conn(&db.path).and_then(|conn| db::add_tool_to_whitelist(&conn, &agent_id, &tool_name)) {
                Ok(()) => log::info!("[workspace] 工具 {} 已加入 Agent {} 的审批白名单", tool_name, agent_id),
                Err(e) => log::warn!("[workspace] 写入工具白名单失败: {}", e),
            }
        }
    }

    let _ = sender.send(approved);
    mark_pending_event_resolved(&app_handle, &approval_id).await;
    Ok(())
}

/// 让前端能直接查看/管理一个 Agent 的结构化待办清单，而不是只能让 Agent
/// 自己通过 `workspace_task_list` 工具去管理。
#[tauri::command]
pub async fn workspace_list_agent_tasks(
    agent_id: String,
    db_state: State<'_, DbState>,
) -> Result<Vec<WorkspaceAgentTask>, WorkspaceError> {
    let db = db_state.0.lock().await;
    let conn = db::open_conn(&db.path)?;
    db::list_tasks(&conn, &agent_id)
}

#[tauri::command]
pub async fn workspace_set_task_done(
    task_id: String,
    done: bool,
    db_state: State<'_, DbState>,
) -> Result<(), WorkspaceError> {
    let db = db_state.0.lock().await;
    let conn = db::open_conn(&db.path)?;
    db::set_task_done(&conn, &task_id, done)
}

/// 让用户能直接查看/编辑/清空一个 Agent 的工作备忘（scratchpad），而不是只能
/// 任由 Agent 自己通过 workspace_scratchpad 工具维护——Agent 记了什么、记错了
/// 什么，用户得看得见也改得动，这是"透明可控"的底线。传空字符串即清空。
#[tauri::command]
pub async fn workspace_set_scratchpad(
    agent_id: String,
    content: String,
    db_state: State<'_, DbState>,
) -> Result<(), WorkspaceError> {
    let db = db_state.0.lock().await;
    let conn = db::open_conn(&db.path)?;
    db::set_scratchpad(&conn, &agent_id, &content)
}

/// 标记一条待处理事项已解决，并广播 `workspace://pending-resolved` 事件让
/// 前端移除对应卡片——不管它是被用户点的、被主 Agent 用工具处理的、还是
/// 超时/取消自动收场的。没有这个事件，凡是"不经前端的手"解决的事项，卡片
/// 都会在界面上一直挂着，用户再点一次就报"不存在或已被处理"。
async fn mark_pending_event_resolved(app_handle: &AppHandle, id: &str) {
    {
        let db_state = app_handle.state::<DbState>();
        let db = db_state.0.lock().await;
        match db::open_conn(&db.path) {
            Ok(conn) => {
                if let Err(e) = db::resolve_pending_event(&conn, id) {
                    log::error!("[workspace] 标记待处理事项已解决失败: {}", e);
                }
            }
            Err(e) => log::error!("[workspace] 打开数据库连接失败（标记待处理事项）: {}", e),
        }
    }
    let _ = app_handle.emit("workspace://pending-resolved", serde_json::json!({ "id": id }));
}

async fn record_pending_event(
    app_handle: &AppHandle,
    workspace_id: &str,
    agent_id: &str,
    agent_name: &str,
    kind: &str,
    payload: serde_json::Value,
    id: &str,
) {
    let event = WorkspacePendingEvent {
        id: id.to_string(),
        workspace_id: workspace_id.to_string(),
        agent_id: agent_id.to_string(),
        agent_name: agent_name.to_string(),
        kind: kind.to_string(),
        payload,
        created_at: Utc::now().timestamp_millis(),
        resolved_at: None,
    };
    let db_state = app_handle.state::<DbState>();
    let db = db_state.0.lock().await;
    match db::open_conn(&db.path) {
        Ok(conn) => {
            if let Err(e) = db::insert_pending_event(&conn, &event) {
                log::error!("[workspace] 持久化待处理事项失败: {}", e);
            }
        }
        Err(e) => log::error!("[workspace] 打开数据库连接失败（持久化待处理事项）: {}", e),
    }
}

// ---------------------------------------------------------------------------
// 两条创建路径和 Agent 循环共用的内部辅助函数
// ---------------------------------------------------------------------------

pub(crate) async fn load_agent(app_handle: &AppHandle, agent_id: &str) -> Result<Option<WorkspaceAgent>, WorkspaceError> {
    let db_state = app_handle.state::<DbState>();
    let db = db_state.0.lock().await;
    let conn = db::open_conn(&db.path)?;
    db::get_agent(&conn, agent_id)
}

async fn load_workspace(app_handle: &AppHandle, workspace_id: &str) -> Result<Option<Workspace>, WorkspaceError> {
    let db_state = app_handle.state::<DbState>();
    let db = db_state.0.lock().await;
    let conn = db::open_conn(&db.path)?;
    db::get_workspace(&conn, workspace_id)
}

pub(crate) async fn set_agent_status(app_handle: &AppHandle, agent_id: &str, status: AgentStatus) {
    let db_state = app_handle.state::<DbState>();
    {
        let db = db_state.0.lock().await;
        match db::open_conn(&db.path) {
            Ok(conn) => {
                if let Err(e) = db::update_agent_status(&conn, agent_id, status) {
                    log::error!("[workspace] 更新 Agent 状态失败: {}", e);
                }
            }
            Err(e) => log::error!("[workspace] 打开数据库连接失败（更新状态）: {}", e),
        }
    }
    let _ = app_handle.emit(
        "workspace://agent-status",
        serde_json::json!({ "agentId": agent_id, "status": status.as_str() }),
    );
}

pub async fn insert_workspace_log(
    app_handle: &AppHandle,
    workspace_id: &str,
    agent_id: Option<String>,
    kind: &str,
    content: String,
) {
    let entry = WorkspaceLogEntry {
        id: Uuid::new_v4().to_string(),
        workspace_id: workspace_id.to_string(),
        agent_id,
        kind: kind.to_string(),
        content,
        created_at: Utc::now().timestamp_millis(),
    };
    let db_state = app_handle.state::<DbState>();
    {
        let db = db_state.0.lock().await;
        match db::open_conn(&db.path) {
            Ok(conn) => {
                if let Err(e) = db::insert_log(&conn, &entry) {
                    log::error!("[workspace] 写入活动日志失败: {}", e);
                }
            }
            Err(e) => log::error!("[workspace] 打开数据库连接失败（写日志）: {}", e),
        }
    }
    let _ = app_handle.emit("workspace://log", &entry);
}

/// 落库一条消息，并唤醒它指向的那个（或那些）Agent。`to_agent_id` 为
/// `"all"` 时，只唤醒**这个工作组**的成员——启动时全量恢复循环之后，注册表
/// 里挂着所有工作组的 Agent，按注册表广播会把别的工作组吵醒：多数情况下
/// 虚假唤醒去重能兜住，但一个历史停在未回复消息上的 Agent 会凭空开始推理，
/// 休眠中的 Agent 也会被无谓打扰。
pub async fn send_workspace_message(
    app_handle: &AppHandle,
    workspace_id: &str,
    from_agent_id: &str,
    to_agent_id: &str,
    content: &str,
) {
    send_workspace_message_impl(app_handle, workspace_id, from_agent_id, to_agent_id, content, vec![], true, TurnThinking::default()).await
}

/// 带思考的变体：Agent 发出的消息由哪一轮推理产出，就把那轮的思考一起落库。
/// 不存下来的话，Agent 每次唤醒重建历史时就只剩消息正文，“历史思考回传”
/// 在 Agent Team 里就等于没有历史可回传（Anthropic 还要求回传的思考块
/// “完整且未修改”，丢掉再补回去反而会让后续块全部失效）。
pub async fn send_workspace_message_with_thinking(
    app_handle: &AppHandle,
    workspace_id: &str,
    from_agent_id: &str,
    to_agent_id: &str,
    content: &str,
    thinking: &TurnThinking,
) {
    send_workspace_message_impl(app_handle, workspace_id, from_agent_id, to_agent_id, content, vec![], true, thinking.clone()).await
}

/// 静默变体：照常落库 + 发前端事件，但不唤醒任何 Agent。会议发言用它存档——
/// 与会者正挂在会议签到上，发言已经通过工具结果送达它们了，再 notify 只会
/// 在散会后多触发一轮毫无新内容的唤醒。
pub async fn send_workspace_message_silent(
    app_handle: &AppHandle,
    workspace_id: &str,
    from_agent_id: &str,
    to_agent_id: &str,
    content: &str,
) {
    send_workspace_message_impl(app_handle, workspace_id, from_agent_id, to_agent_id, content, vec![], false, TurnThinking::default()).await
}

async fn send_workspace_message_impl(
    app_handle: &AppHandle,
    workspace_id: &str,
    from_agent_id: &str,
    to_agent_id: &str,
    content: &str,
    images: Vec<ImageAttachment>,
    wake: bool,
    thinking: TurnThinking,
) {
    log::info!(
        "[workspace] 消息路由: {} → {} | {}...",
        from_agent_id,
        to_agent_id,
        content.chars().take(80).collect::<String>()
    );
    let msg = WorkspaceMessage {
        id: Uuid::new_v4().to_string(),
        workspace_id: workspace_id.to_string(),
        from_agent_id: from_agent_id.to_string(),
        to_agent_id: to_agent_id.to_string(),
        content: content.to_string(),
        images,
        // 这条消息由哪一轮推理产出，就把那轮的思考一起存下来（见 thinking 的
        // 语义说明）；用户直接发的消息没有思考，走默认值
        thinking: thinking.text.clone(),
        thinking_blocks: if thinking.blocks.is_empty() { None } else { Some(thinking.blocks.clone()) },
        created_at: Utc::now().timestamp_millis(),
    };

    let db_state = app_handle.state::<DbState>();
    {
        let db = db_state.0.lock().await;
        match db::open_conn(&db.path) {
            Ok(conn) => {
                if let Err(e) = db::insert_message(&conn, &msg) {
                    log::error!("[workspace] 写入消息失败: {}", e);
                } else if from_agent_id!="user" && from_agent_id!="system" {
                    let context=crate::memory::Context::agent(workspace_id,from_agent_id);
                    if app_handle.state::<crate::memory::MemoryState>().capture(&context,&msg.id,&format!("助手（待核实）：{content}")).is_err() {log::warn!("Agent 消息已保存，但记忆副本未保存");}
                }
            }
            Err(e) => log::error!("[workspace] 打开数据库连接失败（写消息）: {}", e),
        }
    }
    let _ = app_handle.emit("workspace://message", &msg);

    if !wake {
        return;
    }
    if to_agent_id == "all" {
        // 先查成员名单再锁 handle 表——std::sync::Mutex 的锁不能跨 await 持有。
        let member_ids: Vec<String> = list_agents_for_workspace(app_handle, workspace_id)
            .await
            .into_iter()
            .map(|a| a.id)
            .collect();
        let workspace_state = app_handle.state::<WorkspaceState>();
        let handles = workspace_state.0.lock().unwrap();
        for id in &member_ids {
            if id != from_agent_id {
                if let Some(handle) = handles.get(id) {
                    handle.notify.notify_one();
                }
            }
        }
    } else {
        let workspace_state = app_handle.state::<WorkspaceState>();
        let handles = workspace_state.0.lock().unwrap();
        if let Some(handle) = handles.get(to_agent_id) {
            handle.notify.notify_one();
        }
    }
}

async fn list_agents_for_workspace(app_handle: &AppHandle, workspace_id: &str) -> Vec<WorkspaceAgent> {
    let db_state = app_handle.state::<DbState>();
    let db = db_state.0.lock().await;
    match db::open_conn(&db.path) {
        Ok(conn) => db::list_agents(&conn, workspace_id).unwrap_or_default(),
        Err(_) => vec![],
    }
}

async fn find_main_agent_id(app_handle: &AppHandle, workspace_id: &str) -> Option<String> {
    list_agents_for_workspace(app_handle, workspace_id)
        .await
        .into_iter()
        .find(|a| a.role == AgentRole::Main)
        .map(|a| a.id)
}

/// 一个子 Agent 的休眠请求被批准（或有子 Agent 进入 Error 状态）之后，检查
/// 这个工作组里是不是所有子 Agent 都已停止推进；如果是，给主 Agent 发消息
/// （同时也会唤醒它），请它验收一下任务是否已经完成。
///
/// Error 也算"不会再自己推进"的终态——只认 Sleeping 的话，一个报错卡死的
/// 子 Agent 会让验收永远无法触发，任务无声烂尾。但要求至少有一个真的在
/// 休眠：全员报错的场景由逐个的出错上报（`notify_main_agent_of_error`）
/// 覆盖，再发一条"请验收"只会误导主 Agent 以为有成果可验。
async fn maybe_trigger_main_agent_review(app_handle: &AppHandle, workspace_id: &str) {
    let agents = list_agents_for_workspace(app_handle, workspace_id).await;
    let subs: Vec<_> = agents.iter().filter(|a| a.role == AgentRole::Sub).collect();
    if subs.is_empty() {
        return;
    }
    let sleeping = subs.iter().filter(|a| a.status == AgentStatus::Sleeping).count();
    let errored = subs.iter().filter(|a| a.status == AgentStatus::Error).count();
    if sleeping == 0 || sleeping + errored < subs.len() {
        return;
    }
    let Some(main) = agents.iter().find(|a| a.role == AgentRole::Main) else {
        return;
    };

    let status_brief = if errored > 0 {
        format!("（休眠 {} 个，异常 {} 个）", sleeping, errored)
    } else {
        String::new()
    };
    send_workspace_message(
        app_handle,
        workspace_id,
        "system",
        &main.id,
        &format!(
            "工作组内所有子 Agent 都已停止推进{}，请验收当前任务进度：如果任务已经完成，用 workspace_message \
             告知用户；如果还没完成，可以用 workspace_message 叫醒某个子 Agent 继续推进（给异常状态的 Agent \
             发消息也会让它重试），或者用 workspace_create_agent 创建新的 Agent。",
            status_brief
        ),
    )
    .await;
    insert_workspace_log(
        app_handle,
        workspace_id,
        None,
        "acceptance_review",
        format!("所有子 Agent 已停止推进{}，已唤醒主 Agent 验收任务进度", status_brief),
    )
    .await;
}

/// 子 Agent 进入 Error 状态时，把出错的事实和原因告知主 Agent（同时唤醒它），
/// 让它决定重试、换人还是上报用户——否则一个悄悄倒下的 Agent 只会留下一条
/// 日志，任务无声烂尾。主 Agent 自己出错时没有更上级可通知，状态标签和
/// 错误日志的悬浮提示已经能让用户看到。
async fn notify_main_agent_of_error(app_handle: &AppHandle, workspace_id: &str, agent_id: &str, error: &str) {
    let agents = list_agents_for_workspace(app_handle, workspace_id).await;
    let Some(errored) = agents.iter().find(|a| a.id == agent_id) else {
        return;
    };
    if errored.role == AgentRole::Main {
        return;
    }
    let Some(main) = agents.iter().find(|a| a.role == AgentRole::Main) else {
        return;
    };
    send_workspace_message(
        app_handle,
        workspace_id,
        "system",
        &main.id,
        &format!(
            "Agent「{}」处理消息时出错：{}。请决定下一步：给它发消息让它重试、用 workspace_message 告知用户\
             检查它的配置、或安排其他 Agent 接手它的工作。",
            errored.name, error
        ),
    )
    .await;
}

/// 唤醒频率护栏连续多次触发同一个 Agent（见 `WAKE_RATE_ESCALATION_THRESHOLD`），
/// 短冷却压不住，已经升级为长冷却——顺带给主 Agent 发条消息，让它判断这是
/// 不是真出了问题（比如两个 Agent 陷入无意义的来回搭话），需不需要人工介入。
async fn notify_main_agent_of_guardrail_escalation(
    app_handle: &AppHandle,
    workspace_id: &str,
    agent_id: &str,
    consecutive_trips: u32,
) {
    let agents = list_agents_for_workspace(app_handle, workspace_id).await;
    let Some(paused) = agents.iter().find(|a| a.id == agent_id) else {
        return;
    };
    if paused.role == AgentRole::Main {
        // 主 Agent 自己触发的护栏没有"上级"可以通知，日志里已经记过一笔了。
        return;
    }
    let Some(main) = agents.iter().find(|a| a.role == AgentRole::Main) else {
        return;
    };
    send_workspace_message(
        app_handle,
        workspace_id,
        "system",
        &main.id,
        &format!(
            "Agent「{}」连续 {} 次触发唤醒频率护栏（短时间内被唤醒次数过多），已升级为 {} 分钟长冷却，\
             到点会自动恢复。这通常意味着它和别的 Agent 陷入了无意义的来回搭话，或者收到了异常密集的消息。\
             建议看一下工作区日志排查原因，必要时手动暂停它或调整它的配置。",
            paused.name, consecutive_trips, WAKE_RATE_ESCALATED_COOLDOWN_SECS / 60
        ),
    )
    .await;
}

/// 唤醒频率护栏自动暂停后，冷却计时器到点时调用：确认这次暂停仍是"最新"
/// 的（`token` 没被更新的自动暂停或用户手动操作超越），且状态仍是 Paused，
/// 才把它恢复成 Idle 并重新唤醒一次（冷却期间积压的消息此时才会被处理）。
async fn auto_resume_after_cooldown(app_handle: &AppHandle, workspace_id: &str, agent_id: &str, token: u64) {
    let still_current = {
        let pause_state = app_handle.state::<AutoPauseState>();
        let map = pause_state.0.lock().unwrap();
        map.get(agent_id).map(|e| e.token) == Some(token)
    };
    if !still_current {
        return;
    }
    let Ok(Some(agent)) = load_agent(app_handle, agent_id).await else {
        return;
    };
    if agent.status != AgentStatus::Paused {
        // 用户已经手动恢复/重新暂停过，不要用这个过时的定时器覆盖当前状态。
        return;
    }
    set_agent_status(app_handle, agent_id, AgentStatus::Idle).await;
    insert_workspace_log(
        app_handle,
        workspace_id,
        Some(agent_id.to_string()),
        "auto_resumed",
        format!("「{}」冷却结束，已自动恢复运行", agent.name),
    )
    .await;
    // 暂停期间到达的消息，其唤醒已经消耗掉了 `Notify` 的 permit（然后在暂停
    // 检查那里被空操作跳过了）——不显式再 notify 一次，积压的消息就会一直
    // 没人回应，直到某条不相关的未来消息碰巧再把循环唤醒。
    let workspace_state = app_handle.state::<WorkspaceState>();
    if let Some(handle) = workspace_state.0.lock().unwrap().get(agent_id) {
        handle.notify.notify_one();
    };
}

/// 手动创建命令和一个被批准的 `workspace_create_agent` 提议共用这个函数：
/// 校验 Agent 数量安全上限、插入数据库行、启动 Agent 的后台循环。
async fn spawn_agent_internal(
    app_handle: &AppHandle,
    agent_handles: Arc<Mutex<HashMap<String, AgentHandle>>>,
    request: CreateAgentRequest,
) -> Result<WorkspaceAgent, WorkspaceError> {
    if request.name.trim().is_empty() || request.provider.trim().is_empty() || request.model.trim().is_empty() {
        return Err(WorkspaceError::InvalidConfig("name/provider/model 不能为空".to_string()));
    }

    let workspace = load_workspace(app_handle, &request.workspace_id)
        .await?
        .ok_or_else(|| WorkspaceError::NotFound(request.workspace_id.clone()))?;

    let agent_id = Uuid::new_v4().to_string();
    let isolation_mode = request.isolation_mode.clone().unwrap_or_else(|| "shared".to_string());
    let private_directory = prepare_agent_private_directory(&workspace, &agent_id, &isolation_mode)?;

    let db_state = app_handle.state::<DbState>();
    let now = Utc::now().timestamp_millis();
    let agent = {
        let db = db_state.0.lock().await;
        let conn = db::open_conn(&db.path)?;

        let current_count = db::count_agents(&conn, &workspace.id)?;
        if current_count >= workspace.max_agents as i64 {
            return Err(WorkspaceError::AgentLimitReached(format!(
                "工作组「{}」Agent 数量已达上限 ({})，不能再创建新的 Agent",
                workspace.name, workspace.max_agents
            )));
        }

        let agent = WorkspaceAgent {
            id: agent_id,
            workspace_id: workspace.id.clone(),
            name: request.name.clone(),
            role: request.role,
            provider: request.provider.clone(),
            model: request.model.clone(),
            base_url: request.base_url.clone(),
            api_config_id: request.api_config_id.clone(),
            system_prompt: request.system_prompt.clone(),
            mcp_server_ids: request.mcp_server_ids.clone(),
            knowledge_base_ids: request.knowledge_base_ids.clone(),
            active_skill_ids: request.active_skill_ids.clone(),
            status: AgentStatus::Idle,
            file_access_mode: request.file_access_mode.clone().unwrap_or_else(|| if request.role == AgentRole::Main { "write".to_string() } else { "read".to_string() }),
            private_working_directory: private_directory,
            isolation_mode,
            rag_top_k: request.rag_top_k,
            rag_retrieval_mode: request.rag_retrieval_mode.clone(),
            rag_reranker_config_id: request.rag_reranker_config_id.clone(),
            rag_reranker_base_url: request.rag_reranker_base_url.clone(),
            rag_reranker_model: request.rag_reranker_model.clone(),
            rag_rerank_top_n: request.rag_rerank_top_n,
            scratchpad: String::new(),
            require_tool_approval: request.require_tool_approval,
            enable_thinking: request.enable_thinking,
            include_thinking_history: request.include_thinking_history,
            max_tool_rounds: request.max_tool_rounds.max(1),
            history_limit: request.history_limit.max(1),
            max_tokens: request.max_tokens.map(|v| v.max(1)),
            tool_whitelist: request.tool_whitelist.clone(),
            deleted_at: None,
            created_at: now,
            updated_at: now,
        };
        db::insert_agent(&conn, &agent)?;
        agent
    };

    insert_workspace_log(
        app_handle,
        &workspace.id,
        Some(agent.id.clone()),
        "agent_created",
        format!(
            "已创建 Agent「{}」（{} / {}，角色：{}）",
            agent.name,
            agent.provider,
            agent.model,
            agent.role.as_str()
        ),
    )
    .await;

    start_agent_loop(app_handle.clone(), agent_handles, agent.clone());

    Ok(agent)
}

/// 刻意写成同步函数（不是 `async fn`）：它做的事只是往 `std::sync::Mutex`
/// 里做一次不阻塞的快速插入，然后把循环任务丢出去。保持同步是为了打破一个
/// 间接的递归 async 环，否则会把 rustc 的 Send 检查绕晕——当一个主 Agent 的
/// 提议被批准时，`run_agent_loop` 会经由 `process_agent_wake` ->
/// `dispatch_tool_call` -> `propose_agent_creation` -> `spawn_agent_internal`
/// 这条链路又绕回这里，如果这里也是 `async fn`，这条链就会自己引用自己。
fn prepare_agent_private_directory(workspace: &Workspace, agent_id: &str, isolation_mode: &str) -> Result<Option<String>, WorkspaceError> {
    let Some(root) = workspace.working_directory.as_ref() else { return Ok(None); };
    let root = PathBuf::from(root);
    if !root.is_dir() { return Err(WorkspaceError::InvalidConfig("团队项目目录不存在或不是文件夹".to_string())); }
    let private = root.join(".baiyu-agent-workspaces").join(agent_id);
    if private.exists() && fs::read_dir(&private).map_err(|e| WorkspaceError::InvalidConfig(e.to_string()))?.next().is_some() {
        let backup = root.join(".baiyu-agent-workspace-backups").join(format!("{}-{}", agent_id, Utc::now().timestamp_millis()));
        fs::create_dir_all(backup.parent().unwrap()).map_err(|e| WorkspaceError::InvalidConfig(e.to_string()))?;
        fs::rename(&private, &backup).map_err(|e| WorkspaceError::InvalidConfig(format!("无法备份遗留 Agent 工作目录：{}", e)))?;
    }
    fs::create_dir_all(&private).map_err(|e| WorkspaceError::InvalidConfig(e.to_string()))?;
    let gitignore = root.join(".gitignore");
    let ignore_line = ".baiyu-agent-workspaces/";
    let current = fs::read_to_string(&gitignore).unwrap_or_default();
    if !current.lines().any(|line| line.trim() == ignore_line) {
        let mut updated = current;
        if !updated.is_empty() && !updated.ends_with('\n') { updated.push('\n'); }
        updated.push_str(ignore_line); updated.push('\n');
        fs::write(&gitignore, updated).map_err(|e| WorkspaceError::InvalidConfig(format!("无法更新 .gitignore：{}", e)))?;
    }
    if isolation_mode == "worktree" {
        let git_check = Command::new("git").args(["-C", root.to_string_lossy().as_ref(), "rev-parse", "--is-inside-work-tree"]).output()
            .map_err(|e| WorkspaceError::InvalidConfig(format!("无法调用 Git：{}", e)))?;
        if !git_check.status.success() { return Err(WorkspaceError::InvalidConfig("团队项目不是 Git 仓库，不能使用 worktree 模式".to_string())); }
        fs::remove_dir(&private).map_err(|e| WorkspaceError::InvalidConfig(format!("无法准备 worktree 目录：{}", e)))?;
        let branch = format!("baiyu-agent-{}", &agent_id[..8]);
        let output = Command::new("git").args(["-C", root.to_string_lossy().as_ref(), "worktree", "add", "-b", &branch, private.to_string_lossy().as_ref(), "HEAD"]).output()
            .map_err(|e| WorkspaceError::InvalidConfig(format!("创建 Git worktree 失败：{}", e)))?;
        if !output.status.success() { return Err(WorkspaceError::InvalidConfig(format!("创建 Git worktree 失败：{}", String::from_utf8_lossy(&output.stderr)))); }
    }
    Ok(Some(private.to_string_lossy().to_string()))
}

#[tauri::command]
pub async fn workspace_update_directory(workspace_id: String, working_directory: Option<String>, db_state: State<'_, DbState>) -> Result<(), WorkspaceError> {
    let db = db_state.0.lock().await;
    let conn = db::open_conn(&db.path)?;
    db::update_workspace_directory(&conn, &workspace_id, working_directory.filter(|p| !p.trim().is_empty()))
}

#[tauri::command]
pub async fn workspace_worktree_status(agent_id: String, app_handle: AppHandle) -> Result<serde_json::Value, WorkspaceError> {
    let agent = load_agent(&app_handle, &agent_id).await?.ok_or_else(|| WorkspaceError::AgentNotFound(agent_id.clone()))?;
    if agent.isolation_mode != "worktree" { return Err(WorkspaceError::InvalidConfig("该 Agent 未使用独立 Git worktree".to_string())); }
    let path = agent.private_working_directory.ok_or_else(|| WorkspaceError::InvalidConfig("worktree 路径缺失".to_string()))?;
    let output = Command::new("git").args(["-C", &path, "status", "--porcelain"]).output().map_err(|e| WorkspaceError::InvalidConfig(e.to_string()))?;
    if !output.status.success() { return Err(WorkspaceError::InvalidConfig(String::from_utf8_lossy(&output.stderr).to_string())); }
    Ok(serde_json::json!({"path":path,"changes":String::from_utf8_lossy(&output.stdout).lines().collect::<Vec<_>>(),"clean":output.stdout.is_empty()}))
}

#[tauri::command]
pub async fn workspace_apply_agent_worktree(agent_id: String, app_handle: AppHandle) -> Result<(), WorkspaceError> {
    let agent = load_agent(&app_handle, &agent_id).await?.ok_or_else(|| WorkspaceError::AgentNotFound(agent_id.clone()))?;
    let workspace = load_workspace(&app_handle, &agent.workspace_id).await?.ok_or_else(|| WorkspaceError::NotFound(agent.workspace_id.clone()))?;
    if agent.isolation_mode != "worktree" { return Err(WorkspaceError::InvalidConfig("该 Agent 未使用独立 Git worktree".to_string())); }
    let wt = agent.private_working_directory.ok_or_else(|| WorkspaceError::InvalidConfig("worktree 路径缺失".to_string()))?;
    let root = workspace.working_directory.ok_or_else(|| WorkspaceError::InvalidConfig("团队项目目录缺失".to_string()))?;
    let mut patch = Command::new("git").args(["-C", &wt, "diff", "--binary", "HEAD"]).output().map_err(|e| WorkspaceError::InvalidConfig(e.to_string()))?;
    if !patch.status.success() { return Err(WorkspaceError::InvalidConfig(String::from_utf8_lossy(&patch.stderr).to_string())); }
    // `git diff` does not include new, untracked files.  Include a binary patch
    // for each one so applying a worktree also carries agent-created output.
    let untracked = Command::new("git").args(["-C", &wt, "ls-files", "--others", "--exclude-standard", "-z"]).output()
        .map_err(|e| WorkspaceError::InvalidConfig(e.to_string()))?;
    if !untracked.status.success() { return Err(WorkspaceError::InvalidConfig(String::from_utf8_lossy(&untracked.stderr).to_string())); }
    for relative in untracked.stdout.split(|b| *b == 0).filter(|entry| !entry.is_empty()) {
        let relative = std::str::from_utf8(relative).map_err(|_| WorkspaceError::InvalidConfig("worktree 中存在无法解析的文件名".to_string()))?;
        let addition = Command::new("git").args(["-C", &wt, "diff", "--no-index", "--binary", "--", "/dev/null", relative]).output()
            .map_err(|e| WorkspaceError::InvalidConfig(e.to_string()))?;
        // git diff --no-index returns 1 when it successfully found a difference.
        if !addition.status.success() && addition.status.code() != Some(1) {
            return Err(WorkspaceError::InvalidConfig(String::from_utf8_lossy(&addition.stderr).to_string()));
        }
        patch.stdout.extend_from_slice(&addition.stdout);
    }
    if patch.stdout.is_empty() { return Ok(()); }
    let mut apply = Command::new("git").args(["-C", &root, "apply", "--whitespace=nowarn", "-"]).stdin(std::process::Stdio::piped()).spawn().map_err(|e| WorkspaceError::InvalidConfig(e.to_string()))?;
    use std::io::Write;
    apply.stdin.take().ok_or_else(|| WorkspaceError::InvalidConfig("无法写入 Git patch".to_string()))?.write_all(&patch.stdout).map_err(|e| WorkspaceError::InvalidConfig(e.to_string()))?;
    let status = apply.wait().map_err(|e| WorkspaceError::InvalidConfig(e.to_string()))?;
    if !status.success() { return Err(WorkspaceError::InvalidConfig("应用 worktree 修改失败，项目目录未被自动合并".to_string())); }
    insert_workspace_log(&app_handle, &workspace.id, Some(agent.id), "worktree_applied", "已将 Agent worktree 的未提交修改应用到团队项目目录".to_string()).await;
    Ok(())
}

/// Explicitly abandon changes in an Agent worktree.  The worktree itself stays
/// in place so deleting an Agent never silently removes its private directory.
#[tauri::command]
pub async fn workspace_discard_agent_worktree_changes(agent_id: String, app_handle: AppHandle) -> Result<(), WorkspaceError> {
    let agent = load_agent(&app_handle, &agent_id).await?.ok_or_else(|| WorkspaceError::AgentNotFound(agent_id.clone()))?;
    if agent.isolation_mode != "worktree" {
        return Err(WorkspaceError::InvalidConfig("该 Agent 未使用独立 Git worktree".to_string()));
    }
    let path = agent.private_working_directory.ok_or_else(|| WorkspaceError::InvalidConfig("worktree 路径缺失".to_string()))?;
    let reset = Command::new("git").args(["-C", &path, "reset", "--hard", "HEAD"]).output()
        .map_err(|e| WorkspaceError::InvalidConfig(format!("无法重置 worktree：{}", e)))?;
    if !reset.status.success() {
        return Err(WorkspaceError::InvalidConfig(String::from_utf8_lossy(&reset.stderr).to_string()));
    }
    let clean = Command::new("git").args(["-C", &path, "clean", "-fd"]).output()
        .map_err(|e| WorkspaceError::InvalidConfig(format!("无法清理 worktree：{}", e)))?;
    if !clean.status.success() {
        return Err(WorkspaceError::InvalidConfig(String::from_utf8_lossy(&clean.stderr).to_string()));
    }
    insert_workspace_log(&app_handle, &agent.workspace_id, Some(agent.id), "worktree_discarded", "用户已放弃 Agent worktree 的未提交修改；私有目录仍保留".to_string()).await;
    Ok(())
}

pub(crate) fn start_agent_loop(app_handle: AppHandle, agent_handles: Arc<Mutex<HashMap<String, AgentHandle>>>, agent: WorkspaceAgent) {
    let notify = Arc::new(Notify::new());
    let cancel = CancellationToken::new();

    {
        let mut handles = agent_handles.lock().unwrap();
        handles.insert(agent.id.clone(), AgentHandle { notify: notify.clone(), cancel: cancel.clone() });
    }

    let workspace_id = agent.workspace_id.clone();
    let agent_id = agent.id.clone();

    tauri::async_runtime::spawn(async move {
        run_agent_loop(app_handle, workspace_id, agent_id, notify, cancel).await;
    });
}

/// Agent 的常驻后台任务：挂在 `notify` 上睡眠，直到有东西找上它，处理完
/// 这期间积累的一切之后再重新睡回去。一直运行到 `cancel` 触发为止（工作组
/// 或 Agent 被删除）。
async fn run_agent_loop(
    app_handle: AppHandle,
    workspace_id: String,
    agent_id: String,
    notify: Arc<Notify>,
    cancel: CancellationToken,
) {
    // 只在"进入 Error"的那一刻通知主 Agent 一次，连续出错不重复刷屏；
    // 成功跑完一轮就复位，之后再出错会重新通知。
    let mut error_notified = false;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = notify.notified() => {}
        }
        if cancel.is_cancelled() {
            break;
        }

        match process_agent_wake(&app_handle, &workspace_id, &agent_id, &cancel).await {
            Ok(()) => {
                error_notified = false;
            }
            Err(e) => {
                // 删除 Agent / 工作组时，取消令牌会主动中断正在等待的模型请求。
                // 这是正常的生命周期收尾，不应再写 error 日志、回写已删除行，
                // 或向主 Agent 上报一条“处理失败”的误报。
                if cancel.is_cancelled() {
                    log::info!("Workspace agent {} 的进行中任务已随停止信号取消", agent_id);
                    break;
                }
                log::error!("Workspace agent {} 处理失败: {}", agent_id, e);
                insert_workspace_log(&app_handle, &workspace_id, Some(agent_id.clone()), "error", e.to_string()).await;
                // 用户已手动暂停的 Agent 保持 Paused，别用 Error 覆盖掉这个
                // 明确的人为决定；也不再向主 Agent 上报（用户已经介入了）。
                let paused = matches!(
                    load_agent(&app_handle, &agent_id).await,
                    Ok(Some(a)) if a.status == AgentStatus::Paused
                );
                if !paused {
                    set_agent_status(&app_handle, &agent_id, AgentStatus::Error).await;
                    if !error_notified {
                        error_notified = true;
                        notify_main_agent_of_error(&app_handle, &workspace_id, &agent_id, &e.to_string()).await;
                        // Error 属于验收条件里的终态之一：这个 Agent 一倒，
                        // 可能恰好凑齐"全员停止推进"。
                        maybe_trigger_main_agent_review(&app_handle, &workspace_id).await;
                    }
                }
            }
        }
    }
    log::info!("Workspace agent {} 循环已停止", agent_id);
}

/// 一次"唤醒"：重新加载 Agent 当前配置，回放跟它相关的消息历史，然后
/// 在模型调用和工具执行之间反复交替（受 `MAX_ROUNDS_PER_WAKE` 约束），
/// 直到模型给出一段纯文本回复而不是又一次工具调用为止。
async fn process_agent_wake(
    app_handle: &AppHandle,
    workspace_id: &str,
    agent_id: &str,
    cancel: &CancellationToken,
) -> Result<(), WorkspaceError> {
    let agent = load_agent(app_handle, agent_id)
        .await?
        .ok_or_else(|| WorkspaceError::AgentNotFound(agent_id.to_string()))?;
    let workspace = load_workspace(app_handle, workspace_id)
        .await?
        .ok_or_else(|| WorkspaceError::NotFound(workspace_id.to_string()))?;

    // 暂停中：用户手动暂停过，或已经被下面的唤醒频率护栏自动暂停过，静默
    // 跳过。手动暂停要等用户手动 workspace_resume_agent；护栏自动暂停会在
    // 冷却时间到后由 `auto_resume_after_cooldown` 自己恢复。
    if agent.status == AgentStatus::Paused {
        log::debug!("[workspace] Agent「{}」处于暂停状态，跳过本次唤醒", agent.name);
        return Ok(());
    }

    // 唤醒频率护栏：滑动窗口内唤醒次数超阈值就自动暂停，防止 Agent 间来回
    // 搭话失控、无节制消耗 API 调用。这一次触发阈值的唤醒本身也不处理。
    {
        let rate_state = app_handle.state::<WakeRateState>();
        let now = Utc::now().timestamp_millis();
        let window_start = now - WAKE_RATE_WINDOW_SECS * 1000;
        let exceeded = {
            let mut map = rate_state.0.lock().unwrap();
            let entry = map.entry(agent_id.to_string()).or_default();
            entry.retain(|&t| t >= window_start);
            entry.push_back(now);
            entry.len() > MAX_WAKES_PER_WINDOW
        };
        if exceeded {
            // 连续触发计数：中间只要有一次唤醒没撞阈值（见下方 else 分支），
            // 这个计数就会被清零——"连续"指的是一次冷却恢复后立刻又撞线，
            // 而不是历史上累计撞过几次。
            let (consecutive_trips, token) = {
                let pause_state = app_handle.state::<AutoPauseState>();
                let mut map = pause_state.0.lock().unwrap();
                let entry = map.entry(agent_id.to_string()).or_default();
                entry.consecutive_trips += 1;
                entry.token += 1;
                (entry.consecutive_trips, entry.token)
            };
            let escalated = consecutive_trips >= WAKE_RATE_ESCALATION_THRESHOLD;
            let cooldown_secs = if escalated { WAKE_RATE_ESCALATED_COOLDOWN_SECS } else { WAKE_RATE_COOLDOWN_SECS };

            log::warn!(
                "[workspace] Agent「{}」{} 秒内被唤醒超过 {} 次，自动暂停以防失控（连续第 {} 次触发，冷却 {} 秒{}）",
                agent.name, WAKE_RATE_WINDOW_SECS, MAX_WAKES_PER_WINDOW, consecutive_trips, cooldown_secs,
                if escalated { "，已升级" } else { "" }
            );
            set_agent_status(app_handle, agent_id, AgentStatus::Paused).await;
            insert_workspace_log(
                app_handle,
                workspace_id,
                Some(agent_id.to_string()),
                "auto_paused",
                format!(
                    "「{}」{} 秒内被唤醒超过 {} 次，已自动暂停（防止无节制消耗 API 调用），{} 分钟后自动恢复{}",
                    agent.name, WAKE_RATE_WINDOW_SECS, MAX_WAKES_PER_WINDOW, cooldown_secs / 60,
                    if escalated { "（连续多次触发，已升级为长冷却，已通知主 Agent）" } else { "" }
                ),
            )
            .await;
            if escalated {
                notify_main_agent_of_guardrail_escalation(app_handle, workspace_id, agent_id, consecutive_trips).await;
            }

            let app_handle = app_handle.clone();
            let workspace_id = workspace_id.to_string();
            let agent_id = agent_id.to_string();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(cooldown_secs as u64)).await;
                auto_resume_after_cooldown(&app_handle, &workspace_id, &agent_id, token).await;
            });
            return Ok(());
        } else {
            // 正常唤醒（没撞阈值）：连续触发的记录清零，下次再撞线重新从 1 计起。
            let pause_state = app_handle.state::<AutoPauseState>();
            if let Some(entry) = pause_state.0.lock().unwrap().get_mut(agent_id) {
                entry.consecutive_trips = 0;
            };
        }
    }

    log::info!(
        "[workspace] 唤醒 Agent「{}」({}) - workspace: {} model: {}/{}",
        agent.name, agent_id, workspace.name, agent.provider, agent.model
    );

    // 注意：确认"确实有新内容要处理"之前不碰状态。以前这里先把状态改成
    // Running、空转检查不通过再改成 Idle——一次虚假唤醒（比如广播的余波）就
    // 会把休眠中 Agent 的 Sleeping 状态洗成 Idle，"全员休眠→触发验收"的
    // 条件随之被无声破坏。
    let mut chat_history = build_chat_history(app_handle, workspace_id, &agent).await;
    if chat_history.is_empty() {
        log::debug!("[workspace] Agent「{}」历史消息为空，跳过本次唤醒（状态保持 {:?}）", agent.name, agent.status);
        return Ok(());
    }
    // 虚假唤醒去重：`Notify` 的 permit 语义下，处理期间收到的通知会在处理结束
    // 后再触发一轮唤醒；如果这时最新一条相关消息就是自己上次发的回复，说明
    // 没有任何人在这之后说过话，没有新内容可回应，直接跳过，避免对着同一段
    // 历史重新推理一遍、很可能又重复回复一次。
    if chat_history.last().map(|m| m.role.as_str()) == Some("assistant") {
        log::debug!("[workspace] Agent「{}」自上次发言后没有新消息，跳过本次唤醒（状态保持 {:?}）", agent.name, agent.status);
        return Ok(());
    }

    // Agent 在轮转发言时保持 Meeting 状态可见；只有开始一次普通（非会议）
    // 唤醒时，才把状态提升为 Running。
    if agent.status != AgentStatus::Meeting {
        set_agent_status(app_handle, agent_id, AgentStatus::Running).await;
    }
    let latest_query = chat_history
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .map(|m| m.content.clone())
        .unwrap_or_default();
    let memory_state = app_handle.state::<crate::memory::MemoryState>();
    let _memory_activity = memory_state.activity();
    let memory_context = crate::memory::Context::agent(workspace_id, agent_id);
    if let Some(latest) = chat_history.iter().rev().find(|m|m.role=="user") {
        if memory_state.capture(&memory_context,&latest.id,&latest.content).is_err() { log::warn!("Agent 上下文未保存到记忆"); }
    }
    let mut system_prompt = build_agent_system_prompt(app_handle, &agent, &latest_query).await;

    // 本地模型（比如 Ollama）不需要 API 密钥——跟 llm.rs 请求层
    // `get_api_key()` 里的同一条例外规则保持一致。
    let api_key = if agent.provider == "local" {
        String::new()
    } else {
        secure_storage::get_api_key(agent.api_config_id.clone())
            .map_err(|e| WorkspaceError::InvalidConfig(e.to_string()))?
            .ok_or_else(|| {
                WorkspaceError::InvalidConfig(format!(
                    "Agent「{}」找不到可用的 API 密钥（原本引用的 API 配置可能已在设置页被删除，或从未设置过密钥）；\
                     请在设置页重新配置对应的 API 密钥，或编辑这个 Agent 换一个 API 配置",
                    agent.name
                ))
            })?
    };

    // 无条件拉取：内置工具（server_id "builtin"，网络搜索/网页抓取）不在
    // agent.mcp_server_ids 白名单可选范围内（UI 里压根不会把它列成一个可勾选
    // 的服务器），但设计意图是它像聊天页一样「开箱即用、不需要额外配置」——
    // 之前这里被 mcp_server_ids 是否为空整个短路掉，导致没勾选任何外部 MCP
    // 服务器的 Agent（包括没配置过 MCP 的主 Agent）永远拿不到这两个内置工具。
    let memory_settings=memory_state.settings();
    if memory_settings.enabled && memory_settings.auto_compact {
        if let Some(summary)=memory_state.compaction(&memory_context.session) { chat_history=crate::commands::llm::apply_context_compaction(chat_history,&summary); }
        let budget=if chat_history.len()>agent.history_limit.max(8) as usize {0} else {memory_settings.context_tokens};
        if let Some(summary)=crate::commands::llm::auto_compact_messages(&agent.provider,&agent.model,&api_key,&agent.base_url,&chat_history,budget,cancel).await.map_err(|e|WorkspaceError::InvalidConfig(e.to_string()))? {
            memory_state.save_compaction(&memory_context.session,&summary).map_err(WorkspaceError::InvalidConfig)?;
            chat_history=crate::commands::llm::apply_context_compaction(chat_history,&summary);
        }
        for message in chat_history.iter().filter(|m|m.role=="system") { system_prompt.push_str("\n\n"); system_prompt.push_str(&message.content); }
    }
    // 这个 Agent 的思考到底要不要回传：开关 + 服务商支持，两个条件都满足才算。
    // 关着时思考照样落库（开关随时可以再打开），只是不进请求。
    let pass_thinking = agent.include_thinking_history && supports_thinking_passthrough(&agent.provider);
    let mut native_messages = build_native_messages(&agent.provider, &chat_history, pass_thinking);
    let mut tools = workspace_tool_defs(&workspace, &agent);
    if memory_state.settings().enabled { tools.extend(crate::memory::tool_defs()); }
    {
        let db_state = app_handle.state::<DbState>();
        match get_all_mcp_tools(db_state).await {
            Ok(all_tools) => {
                tools.extend(
                    all_tools
                        .into_iter()
                        .filter(|t| t.server_id == "builtin" || agent.mcp_server_ids.contains(&t.server_id)),
                );
            }
            Err(e) => log::warn!("Workspace agent {} 获取 MCP 工具列表失败: {}", agent_id, e),
        }
    }

    log::debug!(
        "[workspace] Agent「{}」开始推理 - 历史 {} 条消息，可用工具 {} 个",
        agent.name, chat_history.len(), tools.len()
    );
    let mut produced_final_text = false;
    // 会议轮次（全部工具调用都是会议签到且没出错的轮）不占用普通工具轮
    // 配额，让屏障式会议能开满自己的发言上限；MAX_TOTAL_ROUNDS_PER_WAKE 兜底。
    let mut counted_rounds: u32 = 0;
    let mut total_rounds: u32 = 0;
    // 每 Agent 可配的工具轮上限；老数据/异常值兜底到至少 1 轮。mut：获批的
    // 轮数扩容申请（workspace_request_more_rounds）会在本次唤醒内当场加额
    let mut max_tool_rounds = agent.max_tool_rounds.max(1) as u32;
    // 本次唤醒的工具调用摘要，唤醒结束后自动落入 scratchpad——工具轮的中间
    // 结果不跨唤醒，此前全靠模型自觉记备忘，不自觉就永久失忆
    let mut wake_tool_notes: Vec<String> = Vec::new();
    // 强制收尾失败不能被当成一次成功唤醒；先记住错误，让下面仍有机会把
    // 已完成的工具摘要写入 scratchpad，再在状态复位前交给外层错误处理。
    let mut finalization_failure: Option<String> = None;
    // 子 Agent 真正断供前的最后一次求救机会：request_more_rounds 本身免
    // 配额，但轮数耗尽后强制收尾轮会把 tools 字段整个摘掉（见下方），这个
    // 逃生舱反而在最需要它的时刻不可用了。每次唤醒只给一次求救机会，避免
    // 模型靠反复申请刷无限轮数；主 Agent 没有这个工具（额度由用户在配置里
    // 调整，见 workspace_request_more_rounds 的 dispatch 分支），不参与求救。
    let mut rescue_attempted = false;
    'main: loop {
        if cancel.is_cancelled() {
            return Ok(());
        }
        if counted_rounds >= max_tool_rounds || total_rounds >= MAX_TOTAL_ROUNDS_PER_WAKE {
            if agent.role != AgentRole::Main && !rescue_attempted && total_rounds < MAX_TOTAL_ROUNDS_PER_WAKE {
                rescue_attempted = true;
                total_rounds += 1;
                let rescue_tools: Vec<MCPTool> = tools
                    .iter()
                    .filter(|t| t.name == "workspace_request_more_rounds")
                    .cloned()
                    .collect();
                let rescue_hint = ChatMessage {
                    id: uuid::Uuid::new_v4().to_string(),
                    role: "user".to_string(),
                    content: "【系统】本次唤醒的工具调用轮数配额已用完。如果任务确实还没做完，现在是最后机会调用 workspace_request_more_rounds 申请追加轮数（这个调用本身不占配额）；如果已有信息已经够用，直接给出最终回复即可，不要调用其他工具。".to_string(),
                    timestamp: chrono::Utc::now().timestamp_millis(),
                    error: None,
                    images: vec![],
                    videos: vec![],
                    thinking: None,
                    thinking_blocks: None,
                    token_usage: None,
                    tool_calls: None,
                };
                native_messages.extend(build_native_messages(&agent.provider, std::slice::from_ref(&rescue_hint), false));

                let rescue_outcome = run_turn_with_cancel(
                    &agent.provider,
                    &agent.model,
                    &api_key,
                    &agent.base_url,
                    Some(&system_prompt),
                    &native_messages,
                    &rescue_tools,
                    agent.max_tokens.map(|v| v.max(1) as u32),
                    agent.enable_thinking,
                    false,
                    pass_thinking,
                    Some(cancel),
                )
                .await
                .map_err(|e| WorkspaceError::LlmError(e.to_string()))?;

                let TurnResult { outcome: rescue_outcome, thinking: rescue_thinking, stop_reason: _ } = rescue_outcome;
                match rescue_outcome {
                    TurnOutcome::Text(text) if !text.trim().is_empty() => {
                        append_text_reply(&agent.provider, &mut native_messages, &text, Some(&rescue_thinking), pass_thinking);
                        send_workspace_message_with_thinking(app_handle, workspace_id, agent_id, "user", &text, &rescue_thinking).await;
                        produced_final_text = true;
                        break 'main;
                    }
                    TurnOutcome::Text(_) => {
                        break 'main;
                    }
                    TurnOutcome::ToolCalls(calls) => {
                        let mut results = Vec::with_capacity(calls.len());
                        for call in &calls {
                            insert_workspace_log(
                                app_handle,
                                workspace_id,
                                Some(agent_id.to_string()),
                                "tool_call",
                                format!("调用工具 {} 参数: {}", call.name, call.arguments),
                            )
                            .await;
                            let result = dispatch_tool_call(app_handle, &workspace, &agent, call, cancel, &rescue_thinking).await;
                            results.push(result);
                        }
                        for (call, result) in calls.iter().zip(results.iter()) {
                            if call.name == "workspace_request_more_rounds" {
                                if let Some(extra) = result.get("extra_rounds").and_then(|v| v.as_u64()) {
                                    max_tool_rounds += extra as u32;
                                    log::info!(
                                        "[workspace] Agent「{}」求救轮获批追加 {} 轮工具调用，本次唤醒上限提升至 {}",
                                        agent.name, extra, max_tool_rounds
                                    );
                                }
                            }
                        }
                        append_tool_round(&agent.provider, &mut native_messages, &calls, &results, raw_blocks_to_replay(&rescue_thinking, pass_thinking));
                        // 求救轮不占普通工具轮配额，直接回到循环顶部：获批了
                        // max_tool_rounds 已提高，会正常进入下一轮；没获批则
                        // 上限不变，下一次判断仍会成立，落入强制收尾轮兜底
                        continue 'main;
                    }
                }
            }
            break;
        }
        total_rounds += 1;

        log::debug!("[workspace] Agent「{}」第 {} 轮推理", agent.name, total_rounds);
        let outcome = run_turn_with_cancel(
            &agent.provider,
            &agent.model,
            &api_key,
            &agent.base_url,
            Some(&system_prompt),
            &native_messages,
            &tools,
            // 未配置时传 None——让各 provider 应用自己那套宽裕的默认值
            // （Anthropic 是 32000，其余不设限），配置了就按 Agent 的来。
            agent.max_tokens.map(|v| v.max(1) as u32),
            agent.enable_thinking,
            false,
            pass_thinking,
            Some(cancel),
        )
        .await
        .map_err(|e| WorkspaceError::LlmError(e.to_string()))?;
        let TurnResult { outcome, thinking: round_thinking, stop_reason } = outcome;

        match outcome {
            TurnOutcome::Text(text) => {
                // 空文本不算交卷：思考型模型（qwen3.5 经 Ollama 等）可能把整轮
                // 输出都写进 reasoning 字段、content 为空。此前这里照样标记
                // produced_final_text 并收工，表现为"Agent 明明跑了，工作区却
                // 一条消息都没有"的静默失败。现在改为跳出循环但不标记完成，
                // 交给下面的无工具强制收尾轮再逼一次真答案。
                if text.trim().is_empty() {
                    log::warn!(
                        "[workspace] Agent「{}」返回空文本回复（疑似思考型模型把输出埋进 reasoning 字段），转入强制收尾轮",
                        agent.name
                    );
                    break;
                }
                log::info!(
                    "[workspace] Agent「{}」产出最终回复 ({} 字符)",
                    agent.name, text.len()
                );
                // 截断/拦截的回复不能当正常收尾：把原因带到消息里，用户才知道
                // 自己看到的是半截答案，而不是模型本来就这么短。
                let text = match stop_reason.as_deref() {
                    Some(reason) if crate::commands::llm::stop_reason_is_incomplete(Some(reason)) => {
                        log::warn!(
                            "[workspace] Agent「{}」回复未正常结束: {}",
                            agent.name, reason
                        );
                        format!(
                            "{}\n\n（本轮回复未完整结束：{}）",
                            text.trim_end(),
                            crate::commands::llm::stop_reason_notice(reason)
                        )
                    }
                    _ => text,
                };
                append_text_reply(&agent.provider, &mut native_messages, &text, Some(&round_thinking), pass_thinking);
                send_workspace_message_with_thinking(app_handle, workspace_id, agent_id, "user", &text, &round_thinking).await;
                produced_final_text = true;
                break;
            }
            TurnOutcome::ToolCalls(calls) => {
                log::info!(
                    "[workspace] Agent「{}」调用 {} 个工具: {}",
                    agent.name, calls.len(),
                    calls.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(", ")
                );
                let mut results = Vec::with_capacity(calls.len());
                for call in &calls {
                    insert_workspace_log(
                        app_handle,
                        workspace_id,
                        Some(agent_id.to_string()),
                        "tool_call",
                        if call.name.starts_with("memory_") {format!("调用记忆工具 {}（正文不写入工具审计）",call.name)} else {format!("调用工具 {} 参数: {}", call.name, call.arguments)},
                    )
                    .await;
                    let result = dispatch_tool_call(app_handle, &workspace, &agent, call, cancel, &round_thinking).await;
                    log::debug!(
                        "[workspace] 工具 {} 返回: {}",
                        call.name,
                        result.to_string().chars().take(200).collect::<String>()
                    );
                    results.push(result);
                }
                // 采集非 workspace 内部工具的调用摘要（参数截 60 字符、结果
                // 截 150 字符），唤醒结束后写入 scratchpad 作跨唤醒工作记忆
                for (call, result) in calls.iter().zip(results.iter()) {
                    if !call.name.starts_with("workspace_") {
                        let args: String = call.arguments.to_string().chars().take(60).collect();
                        let res: String = result.to_string().chars().take(150).collect();
                        wake_tool_notes.push(format!("- {}({}) → {}", call.name, args, res));
                    }
                }
                // 获批的轮数扩容当场生效：提高本次唤醒的剩余配额
                for (call, result) in calls.iter().zip(results.iter()) {
                    if call.name == "workspace_request_more_rounds" {
                        if let Some(extra) = result.get("extra_rounds").and_then(|v| v.as_u64()) {
                            max_tool_rounds += extra as u32;
                            log::info!(
                                "[workspace] Agent「{}」获批追加 {} 轮工具调用，本次唤醒上限提升至 {}",
                                agent.name, extra, max_tool_rounds
                            );
                        }
                    }
                }
                // 会议签到轮与轮数申请轮不占普通工具轮配额——申请扩容这个
                // 动作本身如果还要烧一轮配额，临门一脚的申请就永远发不出去
                let exempt_round = calls
                    .iter()
                    .all(|c| matches!(
                        c.name.as_str(),
                        "workspace_meeting" | "workspace_meeting_checkin" | "workspace_request_more_rounds"
                    ))
                    && results.iter().all(|r| r.get("error").is_none());
                if !exempt_round {
                    counted_rounds += 1;
                }
                append_tool_round(&agent.provider, &mut native_messages, &calls, &results, raw_blocks_to_replay(&round_thinking, pass_thinking));

                // 配额将尽提醒：模型自己感知不到还剩几轮，没有这个提示，
                // workspace_request_more_rounds 工具就永远不会在最需要的时刻
                // 被想起。只在"恰好还剩 1 轮"时插入——获批扩容后上限变大，
                // 下次逼近新上限时会再触发一次，语义正好。
                if counted_rounds + 1 == max_tool_rounds {
                    let hint = if agent.role == AgentRole::Sub {
                        "【系统】提醒：你本次唤醒的工具调用轮数配额只剩最后 1 轮。若任务尚未完成且确有必要，\
                         可调用 workspace_request_more_rounds 向主 Agent 申请追加轮数（申请本身不消耗配额）；\
                         否则请利用最后一轮后直接给出最终回复。"
                    } else {
                        "【系统】提醒：你本次唤醒的工具调用轮数配额只剩最后 1 轮，请尽快基于已有信息收尾并给出最终回复。"
                    };
                    let warn = ChatMessage {
                        id: uuid::Uuid::new_v4().to_string(),
                        role: "user".to_string(),
                        content: hint.to_string(),
                        timestamp: chrono::Utc::now().timestamp_millis(),
                        error: None,
                        images: vec![],
                        videos: vec![],
                        thinking: None,
                        thinking_blocks: None,
                        token_usage: None,
                        tool_calls: None,
                    };
                    native_messages.extend(build_native_messages(&agent.provider, std::slice::from_ref(&warn), false));
                }
            }
        }
    }

    if !produced_final_text && !cancel.is_cancelled() {
        log::warn!(
            "Workspace agent {} 在轮数上限内没有给出最终回复，进入无工具强制收尾轮（计数 {} 轮 / 总 {} 轮）",
            agent_id,
            counted_rounds,
            total_rounds
        );
        // 强制交卷轮：此前工具轮配额烧完就直接结束，整轮唤醒的成果原地蒸发
        // ——已抓取的所有工具结果被丢弃，工作区一条消息都收不到（日报助手
        // 实测：8 轮全花在逐个 fetch 网页上，报告永远写不出来）。这里追加
        // 一条明确的"预算用完，立即交卷"指令，再跑一轮**不带任何工具**的
        // 推理：请求里没有 tools 字段，模型没有再发起调用的原生手段，只能
        // 基于已经拿到的结果给出文字回复。
        let nudge = ChatMessage {
            id: uuid::Uuid::new_v4().to_string(),
            role: "user".to_string(),
            content: "【系统】本次唤醒的工具调用配额已用完。请立即基于以上已获得的全部工具结果，直接给出你的最终回复；如信息不完整，说明还缺什么即可，不要再尝试调用任何工具。".to_string(),
            timestamp: chrono::Utc::now().timestamp_millis(),
            error: None,
            images: vec![],
            videos: vec![],
            thinking: None,
            thinking_blocks: None,
            token_usage: None,
            tool_calls: None,
        };
        native_messages.extend(build_native_messages(&agent.provider, std::slice::from_ref(&nudge), false));

        let finalization = run_turn_with_cancel(
            &agent.provider,
            &agent.model,
            &api_key,
            &agent.base_url,
            Some(&system_prompt),
            &native_messages,
            &[],
            agent.max_tokens.map(|v| v.max(1) as u32),
            agent.enable_thinking,
            false,
            pass_thinking,
            Some(cancel),
        )
        .await
        .map_err(|e| e.to_string());

        match require_forced_final_text(finalization) {
            Ok((text, thinking)) => {
                log::info!(
                    "[workspace] Agent「{}」强制收尾轮产出回复 ({} 字符)",
                    agent.name,
                    text.len()
                );
                append_text_reply(&agent.provider, &mut native_messages, &text, Some(&thinking), pass_thinking);
                send_workspace_message_with_thinking(app_handle, workspace_id, agent_id, "user", &text, &thinking).await;
            }
            Err(error) => {
                log::warn!("[workspace] Agent「{}」强制收尾失败: {}", agent.name, error);
                finalization_failure = Some(error);
            }
        }
    }

    // 跨唤醒工作记忆：把本次唤醒的工具调用摘要自动落入 scratchpad——不再
    // 指望模型自觉调用 workspace_scratchpad 记备忘。追加块限 1500 字符，
    // scratchpad 总量超 6000 字符时从最旧的开头裁剪，防止无限膨胀。
    if !wake_tool_notes.is_empty() && !cancel.is_cancelled() {
        let mut block = format!(
            "\n【{} 唤醒的工具调用记录（系统自动记录）】\n{}",
            chrono::Local::now().format("%m-%d %H:%M"),
            wake_tool_notes.join("\n")
        );
        if block.chars().count() > 1500 {
            block = block.chars().take(1500).collect();
        }
        let db_state = app_handle.state::<DbState>();
        let db = db_state.0.lock().await;
        if let Ok(conn) = db::open_conn(&db.path) {
            let current = db::get_scratchpad(&conn, agent_id).unwrap_or_default();
            let mut merged = format!("{}{}", current, block);
            let total = merged.chars().count();
            if total > 6000 {
                merged = merged.chars().skip(total - 6000).collect();
            }
            if let Err(e) = db::set_scratchpad(&conn, agent_id, &merged) {
                log::warn!("[workspace] Agent「{}」自动写入 scratchpad 失败: {}", agent.name, e);
            } else {
                log::debug!(
                    "[workspace] Agent「{}」本次唤醒的 {} 条工具记录已自动写入 scratchpad",
                    agent.name,
                    wake_tool_notes.len()
                );
            }
        }
    }

    // 旧实现会在强制收尾失败后继续返回 Ok，并把 Agent 复位为 Idle，造成
    // “没有回复也没有错误”的静默失败。现在保留完工具摘要后把错误交给
    // run_agent_loop：它会写入可见日志、设为 Error，并按既有规则通知主 Agent。
    if let Some(error) = finalization_failure {
        return Err(WorkspaceError::LlmError(error));
    }

    // 别覆盖掉 Sleeping（由 workspace_sleep 设置）、Meeting（由会议协调器
    // 管理，散会时协调器自己会还原与会者状态），也别覆盖 Paused——用户在
    // 这轮进行中按下的"暂停"是紧急停止，如果这里照旧复位成 Idle，暂停就
    // 会在当前轮跑完的瞬间自动失效，下一条消息照常把它唤醒。
    let blocking = matches!(
        load_agent(app_handle, agent_id).await,
        Ok(Some(WorkspaceAgent {
            status: AgentStatus::Sleeping | AgentStatus::Meeting | AgentStatus::Paused,
            ..
        }))
    );
    if !blocking {
        set_agent_status(app_handle, agent_id, AgentStatus::Idle).await;
    }
    Ok(())
}

/// 本轮工具轮回放时要不要带上模型原始 content 块（含思考块）：只有开关打开、
/// 服务商支持、且确实拿到了原始块时才带。关着时必须传 None——否则即使关掉了
/// 开关，思考块仍会随工具轮发出去，开关就成了摆设。
fn raw_blocks_to_replay<'a>(
    thinking: &'a TurnThinking,
    pass_thinking: bool,
) -> Option<&'a [serde_json::Value]> {
    if !pass_thinking {
        return None;
    }
    thinking.raw_blocks.as_deref().filter(|blocks| !blocks.is_empty())
}

/// 强制收尾轮必须产出非空文字。请求失败、空文字或（未提供 tools 时仍然）
/// 返回工具调用都属于真实失败，不能让上层把本次唤醒误记为成功。
fn require_forced_final_text(outcome: Result<TurnResult, String>) -> Result<(String, TurnThinking), String> {
    match outcome {
        Ok(TurnResult { outcome: TurnOutcome::Text(text), thinking, .. }) if !text.trim().is_empty() => Ok((text, thinking)),
        Ok(TurnResult { outcome: TurnOutcome::Text(_), .. }) => Err("强制收尾轮未产出文字内容".to_string()),
        Ok(TurnResult { outcome: TurnOutcome::ToolCalls(_), .. }) => Err("强制收尾轮在未提供工具时仍返回工具调用".to_string()),
        Err(error) => Err(format!("强制收尾轮请求失败: {}", error)),
    }
}

/// 跟这个 Agent 相关的近期消息，转换成 `build_native_messages` 期望的扁平
/// `ChatMessage` 结构。发给它的消息会加上发送者的显示名字前缀，这样多方
/// 对话对模型来说依然可读；Agent 自己发过的历史消息则原样保留，因为它
/// 本来就知道那是自己说的话。
async fn build_chat_history(app_handle: &AppHandle, workspace_id: &str, agent: &WorkspaceAgent) -> Vec<ChatMessage> {
    let db_state = app_handle.state::<DbState>();
    let (messages, agents) = {
        let db = db_state.0.lock().await;
        let conn = match db::open_conn(&db.path) {
            Ok(c) => c,
            Err(_) => return vec![],
        };
        // 开启摘要时先读取完整可见历史，再应用已存摘要边界；不能先丢掉窗口外消息。
        let memory_settings=app_handle.state::<crate::memory::MemoryState>().settings();
        let limit=if memory_settings.enabled && memory_settings.auto_compact {i64::MAX} else {agent.history_limit.max(1) as i64};
        let messages = db::list_recent_messages_for_agent(&conn, workspace_id, &agent.id, limit)
            .unwrap_or_default();
        // 这里也要包含软删除的 Agent——一个已删除 Agent 过去发的消息仍然
        // 落在这个历史窗口里，需要能正确解析出发送者名字，而不是给模型看
        // 一串原始 id。
        let agents = db::list_agents_including_deleted(&conn, workspace_id).unwrap_or_default();
        (messages, agents)
    };

    let name_of = |id: &str| -> String {
        if id == "user" {
            return "用户".to_string();
        }
        if id == "all" {
            return "所有人".to_string();
        }
        if id == "system" {
            return "系统".to_string();
        }
        agents.iter().find(|a| a.id == id).map(|a| a.name.clone()).unwrap_or_else(|| id.to_string())
    };

    messages
        .into_iter()
        .map(|m| {
            let is_own = m.from_agent_id == agent.id;
            let content = if is_own { m.content } else { format!("[来自 {}]: {}", name_of(&m.from_agent_id), m.content) };
            ChatMessage {
                id: m.id,
                role: if is_own { "assistant".to_string() } else { "user".to_string() },
                content,
                timestamp: m.created_at,
                error: None,
                // 用户消息可能带图片附件，回放给支持视觉的模型
                // （build_native_messages 只对 user 角色构造多模态块）
                images: m.images,
                videos: vec![],
                // 消息对应的思考一起回放：开关关着时它只是跟着历史走、不会
                // 被发出去（build_native_messages 会按 include_thinking 过滤），
                // 打开开关后上一轮的推理立刻就能接上
                thinking: m.thinking,
                thinking_blocks: m.thinking_blocks,
                token_usage: None,
                tool_calls: None,
            }
        })
        .collect()
}

/// 把 Agent 自己的系统提示词，跟它启用的 Skill 的说明合并；如果它配置了
/// 知识库，还会为最新收到的消息检索 RAG 上下文并合并进来——这里直接复用
/// 普通聊天模式的 `search_knowledge_base`/`build_context`，而不是在这里
/// 重新实现一套检索逻辑。
async fn build_agent_system_prompt(app_handle: &AppHandle, agent: &WorkspaceAgent, latest_query: &str) -> String {
    let mut sections = vec![agent.system_prompt.clone()];
    let context = crate::memory::Context::agent(&agent.workspace_id,&agent.id);
    let memory_prompt = crate::memory::prompt(app_handle,&context,latest_query).await;
    if !memory_prompt.is_empty() { sections.push(memory_prompt); }

    // 工作记忆：每次唤醒的上下文只由最近 40 条消息重建，工具调用轮次的中间
    // 结果醒来就丢——scratchpad 是这个空白之外唯一跨唤醒保留的私有存储，靠
    // workspace_scratchpad 工具自己读写维护，内容原样拼进系统提示词。
    if !agent.scratchpad.trim().is_empty() {
        sections.push(format!(
            "【你的工作备忘（可用 workspace_scratchpad 工具更新）】\n{}",
            agent.scratchpad
        ));
    }

    {
        let db_state = app_handle.state::<DbState>();
        let db = db_state.0.lock().await;
        if let Ok(conn) = db::open_conn(&db.path) {
            if let Ok(tasks) = db::list_tasks(&conn, &agent.id) {
                if !tasks.is_empty() {
                    let lines: Vec<String> = tasks
                        .iter()
                        .map(|t| format!("- [{}] {} (id: {})", if t.done { "x" } else { " " }, t.content, t.id))
                        .collect();
                    sections.push(format!(
                        "【你的任务清单（可用 workspace_task_list 工具更新）】\n{}",
                        lines.join("\n")
                    ));
                }
            }
        }
    }

    if !agent.active_skill_ids.is_empty() {
        let db_state = app_handle.state::<DbState>();
        let all_skills = {
            let db = db_state.0.lock().await;
            match db.get_skills() {
                Ok(skills) => skills,
                Err(e) => {
                    log::warn!("Workspace agent {} 读取 Skill 列表失败: {}", agent.id, e);
                    vec![]
                }
            }
        };
        let active: Vec<_> = all_skills.into_iter().filter(|s| agent.active_skill_ids.contains(&s.id)).collect();
        if !active.is_empty() {
            sections.push(build_skill_context(&active, app_handle).await);
        }
    }

    if !agent.knowledge_base_ids.is_empty() && !latest_query.is_empty() {
        let kb_state = app_handle.state::<KbState>();
        for kb_id in &agent.knowledge_base_ids {
            let request = RetrievalRequest {
                kb_id: kb_id.clone(),
                query: latest_query.to_string(),
                top_k: agent.rag_top_k,
                retrieval_mode: match agent.rag_retrieval_mode.as_str() {
                    "vector" => RetrievalMode::Vector,
                    "keyword" => RetrievalMode::Keyword,
                    _ => RetrievalMode::Hybrid,
                },
                similarity_threshold: 0.0,
                window_size: 1,
                reranker_config_id: agent.rag_reranker_config_id.clone(),
                reranker_base_url: agent.rag_reranker_base_url.clone(),
                reranker_model: agent.rag_reranker_model.clone(),
                rerank_top_n: agent.rag_rerank_top_n,
            };
            match search_knowledge_base(request, kb_state.clone()).await {
                Ok(result) if !result.chunks.is_empty() => {
                    sections.push(build_rag_context(&result.chunks, &result.query));
                }
                Ok(_) => {}
                Err(e) => log::warn!("Workspace agent {} 知识库 {} 检索失败: {}", agent.id, kb_id, e),
            }
        }
    }

    sections.join("\n\n---\n\n")
}

/// 始终可用的 Workspace 工具集。`workspace_create_agent`/
/// `workspace_approve_sleep`/`workspace_reject_sleep` 只有主 Agent 能用；
/// `workspace_sleep` 只有子 Agent 能用（主 Agent 是负责监督全局的那个，让
/// 它去休眠没有意义）；`workspace_message`/`workspace_agent_list`/
/// `workspace_asks` 所有人都能用。
fn workspace_tool_defs(workspace: &Workspace, agent: &WorkspaceAgent) -> Vec<MCPTool> {
    let mut tools = vec![
        MCPTool {
            server_id: "workspace".to_string(),
            server_name: "workspace".to_string(),
            name: "workspace_message".to_string(),
            description: "向工作组内的其他 Agent 或用户发送一条消息。to_agent_id 填具体 Agent 的 id（推荐，用 workspace_agent_list 获取），也可以直接填它的名字；或填 \"all\" 广播给所有人。"
                .to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "to_agent_id": { "type": "string", "description": "目标 Agent 的 id 或名字，或 \"all\" 广播给所有人" },
                    "content": { "type": "string", "description": "消息内容" }
                },
                "required": ["to_agent_id", "content"]
            }),
        },
        MCPTool {
            server_id: "workspace".to_string(),
            server_name: "workspace".to_string(),
            name: "workspace_agent_list".to_string(),
            description: "查看当前工作组内已有哪些 Agent，包括它们的角色、provider/model 和当前状态。".to_string(),
            input_schema: serde_json::json!({ "type": "object", "properties": {} }),
        },
        MCPTool {
            server_id: "workspace".to_string(),
            server_name: "workspace".to_string(),
            name: "workspace_asks".to_string(),
            description: "向用户提一个问题并等待回答（用户会在前端看到弹出的提问卡片）。如果用户在限定时间内没有回答，会收到一个表示\"未回答\"的结果。"
                .to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": { "question": { "type": "string", "description": "要问用户的问题" } },
                "required": ["question"]
            }),
        },
    ];

    tools.push(MCPTool {
        server_id: "workspace".to_string(),
        server_name: "workspace".to_string(),
        name: "workspace_scratchpad".to_string(),
        description: "读写你的私人自由文本备忘。这是跨越「唤醒」持续保留的私有存储之一（普通对话历史只保留\
            最近几十条消息，工具调用的中间结果醒来就丢）——用它记录已查到的资料、当前想法、下一步打算做什么。\
            如果是可勾选完成的具体待办事项，优先用 workspace_task_list 而不是这里。\
            action 为 replace 时整体覆盖，append 时追加一行，clear 清空；省略 content 直接读出当前内容。"
            .to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["read", "replace", "append", "clear"], "description": "read 只读取；replace 整体覆盖；append 追加一行；clear 清空" },
                "content": { "type": "string", "description": "replace/append 时要写入的内容" }
            },
            "required": ["action"]
        }),
    });
    tools.push(MCPTool {
        server_id: "workspace".to_string(),
        server_name: "workspace".to_string(),
        name: "workspace_task_list".to_string(),
        description: "管理你的结构化任务清单，跨「唤醒」持续保留。add 新增一条待办；complete 把某条标记完成；\
            reopen 取消完成标记；remove 删除一条；list 列出全部（含已完成）。清单内容也会自动拼进你的系统提示词，\
            不用每次都手动 list 来提醒自己。"
            .to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["add", "complete", "reopen", "remove", "list"], "description": "要执行的操作" },
                "content": { "type": "string", "description": "action=add 时新任务的内容" },
                "task_id": { "type": "string", "description": "action=complete/reopen/remove 时目标任务的 id" }
            },
            "required": ["action"]
        }),
    });
    tools.push(MCPTool {
        server_id: "workspace".to_string(),
        server_name: "workspace".to_string(),
        name: "workspace_log".to_string(),
        description: "向工作组的共享活动日志写入一条记录（所有 Agent 和用户都能在活动时间线里看到）。".to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": { "content": { "type": "string", "description": "要写入日志的内容" } },
            "required": ["content"]
        }),
    });
    tools.push(MCPTool {
        server_id: "workspace".to_string(),
        server_name: "workspace".to_string(),
        name: "workspace_schedule".to_string(),
        description: "管理定时任务：到点后会给指定 Agent 发一条消息把它唤醒。create 创建（需要用户在界面上批准，\
            只能创建时间类任务：once 单次 / interval 间隔 / daily 每天 / weekly 每周；interval 最短 5 分钟）；\
            list 列出本工作组的定时任务；delete / toggle 只能操作由 Agent 创建的任务。\
            时间一律用用户本地时间。创建前先想清楚触发时要对方做什么，message 要写成对方单独看也能执行的完整指令。"
            .to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["create", "list", "delete", "toggle"], "description": "要执行的操作" },
                "name": { "type": "string", "description": "create：任务名称" },
                "message": { "type": "string", "description": "create：触发时发给目标 Agent 的消息" },
                "kind": { "type": "string", "enum": ["once", "interval", "daily", "weekly"], "description": "create：任务类型" },
                "once_at": { "type": "string", "description": "kind=once：触发时间，本地时间，格式 YYYY-MM-DD HH:MM，必须在未来" },
                "interval_minutes": { "type": "integer", "description": "kind=interval：间隔分钟数（≥5）" },
                "at_time": { "type": "string", "description": "kind=daily/weekly：本地时间，格式 HH:MM" },
                "weekday": { "type": "integer", "description": "kind=weekly：0=周一 … 6=周日" },
                "target_agent_id": { "type": "string", "description": "create：触发时发给谁，Agent 的 id 或名字，\"all\" 表示所有人；省略则发给你自己" },
                "schedule_id": { "type": "string", "description": "delete/toggle：目标任务的 id（用 list 获取）" }
            },
            "required": ["action"]
        }),
    });
    tools.push(MCPTool {
        server_id: "workspace".to_string(),
        server_name: "workspace".to_string(),
        name: "workspace_meeting".to_string(),
        description: "发起一次工作组会议（每个工作组同时只能有一场）。组内其他 Agent 会被邀请参会，\
            大家轮流发言；轮到某位与会者发言时，它会一次性收到此前错过的全部发言。你是本场会议的\
            主持人：想散会时，在签到（workspace_meeting_checkin）时把 end_meeting 设为 true。"
            .to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "topic": { "type": "string", "description": "会议议题" },
                "content": { "type": "string", "description": "你的开场发言" },
                "max_speeches": { "type": "integer", "description": "发言总数上限（可选，默认 30，最大 200），达到后主持人须总结散会" }
            },
            "required": ["topic", "content"]
        }),
    });
    tools.push(MCPTool {
        server_id: "workspace".to_string(),
        server_name: "workspace".to_string(),
        name: "workspace_meeting_checkin".to_string(),
        description: "会议签到/发言工具。收到会议邀请后立即调用它签到（content 留空）；签到后工具会\
            挂起等待，轮到你发言或会议结束时才返回结果（附上你错过的全部发言）。每次收到本工具的结果，\
            都按结果里的 instruction 再次调用：轮到你发言时把发言写进 content。\
            主持人可以在任意一次签到时把 end_meeting 设为 true 结束会议。"
            .to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "meeting_id": { "type": "string", "description": "会议 id（会议邀请里给出）" },
                "content": { "type": "string", "description": "轮到你发言时的发言内容；未轮到时留空" },
                "end_meeting": { "type": "boolean", "description": "仅主持人有效：结束会议" }
            },
            "required": ["meeting_id"]
        }),
    });

    if agent.role == AgentRole::Main {
        tools.push(MCPTool {
            server_id: "workspace".to_string(),
            server_name: "workspace".to_string(),
            name: "workspace_create_agent".to_string(),
            description: "提议创建一个新的子 Agent 来协助完成任务。这个提议会先展示给用户确认，用户同意后才会真正创建，不会自动生效。"
                .to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "新 Agent 的名字" },
                    "provider": { "type": "string", "description": "openai / anthropic / google 等" },
                    "model": { "type": "string", "description": "模型名称" },
                    "system_prompt": { "type": "string", "description": "这个新 Agent 的职责说明/系统提示词" },
                    "max_tool_rounds": { "type": "integer", "description": "该 Agent 单次唤醒最多可执行的工具调用轮数，不填默认 20；需要大量抓取/查询的任务可适当调高" }
                },
                "required": ["name", "provider", "model", "system_prompt"]
            }),
        });
        for (name, verb) in [("workspace_approve_sleep", "批准"), ("workspace_reject_sleep", "拒绝")] {
            tools.push(MCPTool {
                server_id: "workspace".to_string(),
                server_name: "workspace".to_string(),
                name: name.to_string(),
                description: format!(
                    "{}一个子 Agent 的休眠申请。request_id 填该子 Agent 申请休眠时系统消息里给出的请求 id。",
                    verb
                ),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": { "request_id": { "type": "string", "description": "休眠请求的 id" } },
                    "required": ["request_id"]
                }),
            });
        }
        for (name, verb) in [("workspace_approve_more_rounds", "批准"), ("workspace_reject_more_rounds", "拒绝")] {
            tools.push(MCPTool {
                server_id: "workspace".to_string(),
                server_name: "workspace".to_string(),
                name: name.to_string(),
                description: format!(
                    "{}一个子 Agent 追加工具调用轮数的申请。request_id 填该子 Agent 申请时系统消息里给出的请求 id。\
                     批准前评估它的理由是否充分、追加量是否合理（会产生额外的 API 消耗）。",
                    verb
                ),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": { "request_id": { "type": "string", "description": "轮数申请的 id" } },
                    "required": ["request_id"]
                }),
            });
        }
    } else {
        tools.push(MCPTool {
            server_id: "workspace".to_string(),
            server_name: "workspace".to_string(),
            name: "workspace_request_more_rounds".to_string(),
            description: "当本次唤醒的工具调用轮数配额不足以完成当前任务时，向主 Agent 申请追加轮数。\
                需说明理由；获批后追加的轮数只对本次唤醒有效。不要滥用——申请会打断你的工作等待审批，\
                且可能被拒绝。"
                .to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "rounds": { "type": "integer", "description": "申请追加的工具调用轮数（1-50）" },
                    "reason": { "type": "string", "description": "为什么需要追加，以及大概要用来做什么" }
                },
                "required": ["rounds", "reason"]
            }),
        });
        tools.push(MCPTool {
            server_id: "workspace".to_string(),
            server_name: "workspace".to_string(),
            name: "workspace_sleep".to_string(),
            description: "在当前任务阶段没有更多事情可做时，申请进入休眠状态（默认需要主 Agent 批准，用户也可以直接代为批准/拒绝）。\
                之后如果有新消息发给你，会自动把你叫醒。"
                .to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": { "reason": { "type": "string", "description": "申请休眠的原因，比如已完成的工作内容" } }
            }),
        });
    }

    let mut rules = Vec::new();
    if agent.file_access_mode != "none" {
        if let Some(root) = &workspace.working_directory {
            rules.push(FileAccessRule { root: PathBuf::from(root), write: agent.role == AgentRole::Main && agent.file_access_mode == "write" });
        }
        if let Some(private) = &agent.private_working_directory {
            rules.push(FileAccessRule { root: PathBuf::from(private), write: true });
        }
    }
    tools.extend(file_tools::tool_defs(&rules));
    tools
}

/// 执行模型发起的一次工具调用，始终返回一个 JSON 值（出错时变成
/// `{"error": ...}` 而不是往外传播异常），因为这个结果会直接原样喂回给
/// 模型，作为这次工具调用的输出。
async fn dispatch_tool_call(
    app_handle: &AppHandle,
    workspace: &Workspace,
    agent: &WorkspaceAgent,
    call: &PendingToolCall,
    cancel: &CancellationToken,
    // 产出这次工具调用的那一轮推理的思考：Agent 用 workspace_message 工具发的
    // 消息要带上它，否则这条消息在历史里就没有思考可回传
    round_thinking: &TurnThinking,
) -> serde_json::Value {
    if call.name.starts_with("memory_") {
        return crate::memory::execute(app_handle,&crate::memory::Context::agent(&workspace.id,&agent.id),&call.name,&call.arguments).await;
    }
    if call.name.starts_with("baiyu_file_") {
        let mut rules = Vec::new();
        if agent.file_access_mode != "none" {
            if let Some(root) = &workspace.working_directory {
                rules.push(FileAccessRule { root: PathBuf::from(root), write: agent.role == AgentRole::Main && agent.file_access_mode == "write" });
            }
            if let Some(private) = &agent.private_working_directory { rules.push(FileAccessRule { root: PathBuf::from(private), write: true }); }
        }
        let result = file_tools::execute(&rules, &call.name, &call.arguments);
        let content = if result.get("error").is_some() {
            format!("{} 文件操作失败：{}", agent.name, result.get("error").and_then(|v| v.as_str()).unwrap_or("未知错误"))
        } else {
            let target = result.get("path").or_else(|| result.get("to")).or_else(|| result.get("original"))
                .and_then(|v| v.as_str()).unwrap_or("授权目录中的文件");
            let action = match call.name.as_str() {
                "baiyu_file_read" => "读取了",
                "baiyu_file_write" | "baiyu_file_edit" => "修改了",
                "baiyu_file_move" => "移动了",
                "baiyu_file_delete" => "移入回收目录：",
                "baiyu_file_create_directory" => "创建了目录：",
                "baiyu_file_search" => "搜索了",
                _ => "查看了",
            };
            format!("{} {} {}", agent.name, action, target)
        };
        insert_workspace_log(app_handle, &workspace.id, Some(agent.id.clone()), "file_operation", content).await;
        return result;
    }
    match call.name.as_str() {
        "workspace_message" => {
            let raw_to = call.arguments.get("to_agent_id").and_then(|v| v.as_str()).unwrap_or("all").to_string();
            let content = call.arguments.get("content").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if content.trim().is_empty() {
                return serde_json::json!({ "error": "content 不能为空" });
            }
            // 模型经常记不住创建时拿到的 UUID，只记得自己给 Agent 起的名字，
            // 于是拿名字当 id 传进来——如果不在这里兜底解析，消息会带着一个
            // 谁都不认的 to_agent_id 静默落库：唤醒查不到 handle、历史回放也
            // 按真实 id 过滤不出这条消息，目标 Agent 永远收不到，模型却拿到
            // 一个 "sent" 的假成功，会一直误以为对方在处理。
            let to_agent_id = if raw_to == "all" {
                raw_to
            } else {
                let members = list_agents_for_workspace(app_handle, &workspace.id).await;
                if members.iter().any(|a| a.id == raw_to) {
                    raw_to
                } else if let Some(matched) = members.iter().find(|a| a.name == raw_to) {
                    matched.id.clone()
                } else {
                    return serde_json::json!({
                        "error": format!(
                            "找不到 id 或名字为「{}」的 Agent，请先调用 workspace_agent_list 确认目标 Agent 的真实 id",
                            raw_to
                        )
                    });
                }
            };
            if to_agent_id == agent.id {
                return serde_json::json!({ "error": "不能给自己发消息，请使用 workspace_agent_list 查看其他 Agent 的 id" });
            }
            send_workspace_message_with_thinking(app_handle, &workspace.id, &agent.id, &to_agent_id, &content, round_thinking).await;
            serde_json::json!({ "status": "sent", "to": to_agent_id })
        }
        "workspace_agent_list" => {
            let db_state = app_handle.state::<DbState>();
            let agents = {
                let db = db_state.0.lock().await;
                match db::open_conn(&db.path) {
                    Ok(conn) => db::list_agents(&conn, &workspace.id).unwrap_or_default(),
                    Err(_) => vec![],
                }
            };
            let summary: Vec<_> = agents
                .iter()
                .map(|a| {
                    serde_json::json!({
                        "id": a.id, "name": a.name, "role": a.role.as_str(),
                        "provider": a.provider, "model": a.model, "status": a.status.as_str(),
                        "is_self": a.id == agent.id,
                    })
                })
                .collect();
            serde_json::json!(summary)
        }
        "workspace_create_agent" => {
            if agent.role != AgentRole::Main {
                return serde_json::json!({ "error": "只有主 Agent 才能提议创建新的子 Agent" });
            }

            let current_count = {
                let db_state = app_handle.state::<DbState>();
                let db = db_state.0.lock().await;
                db::open_conn(&db.path)
                    .ok()
                    .and_then(|conn| db::count_agents(&conn, &workspace.id).ok())
                    .unwrap_or(0)
            };
            if current_count >= workspace.max_agents as i64 {
                return serde_json::json!({
                    "error": format!("工作组 Agent 数量已达上限 ({})，不能再创建新的 Agent", workspace.max_agents)
                });
            }

            let draft = CreateAgentRequest {
                workspace_id: workspace.id.clone(),
                name: call.arguments.get("name").and_then(|v| v.as_str()).unwrap_or("新 Agent").to_string(),
                role: AgentRole::Sub,
                provider: call.arguments.get("provider").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                model: call.arguments.get("model").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                base_url: String::new(),
                api_config_id: String::new(),
                system_prompt: call.arguments.get("system_prompt").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                mcp_server_ids: vec![],
                knowledge_base_ids: vec![],
                active_skill_ids: vec![],
                rag_top_k: default_rag_top_k(),
                rag_retrieval_mode: default_rag_retrieval_mode(),
                rag_reranker_config_id: None,
                rag_reranker_base_url: None,
                rag_reranker_model: None,
                rag_rerank_top_n: None,
                require_tool_approval: default_require_tool_approval(),
                enable_thinking: false,
                include_thinking_history: false,
                max_tool_rounds: call
                    .arguments
                    .get("max_tool_rounds")
                    .and_then(|v| v.as_i64())
                    .map(|v| (v as i32).max(1))
                    .unwrap_or_else(default_max_tool_rounds),
                history_limit: default_history_limit(),
                max_tokens: None,
                tool_whitelist: vec![],
                file_access_mode: None,
                isolation_mode: None,
            };

            let pending = app_handle.state::<PendingProposals>();
            propose_agent_creation(app_handle, &pending, &workspace.id, agent, draft, cancel).await
        }
        "workspace_sleep" => {
            if agent.role == AgentRole::Main {
                return serde_json::json!({ "error": "主 Agent 不能申请休眠" });
            }
            let reason = call.arguments.get("reason").and_then(|v| v.as_str()).unwrap_or("未说明").to_string();

            set_agent_status(app_handle, &agent.id, AgentStatus::WaitingApproval).await;
            let approved = request_sleep_approval(app_handle, &workspace.id, agent, &reason, cancel).await;
            if approved {
                set_agent_status(app_handle, &agent.id, AgentStatus::Sleeping).await;
                maybe_trigger_main_agent_review(app_handle, &workspace.id).await;
                serde_json::json!({ "status": "approved" })
            } else {
                set_agent_status(app_handle, &agent.id, AgentStatus::Running).await;
                serde_json::json!({ "status": "rejected", "message": "休眠申请被拒绝，请继续当前任务" })
            }
        }
        "workspace_approve_sleep" | "workspace_reject_sleep" => {
            if agent.role != AgentRole::Main {
                return serde_json::json!({ "error": "只有主 Agent 才能审批休眠申请" });
            }
            let request_id = match call.arguments.get("request_id").and_then(|v| v.as_str()) {
                Some(id) => id.to_string(),
                None => return serde_json::json!({ "error": "缺少 request_id" }),
            };
            let approved = call.name == "workspace_approve_sleep";
            let pending = app_handle.state::<PendingSleepRequests>();
            let sender = pending.0.lock().unwrap().remove(&request_id);
            match sender {
                Some(tx) => {
                    let _ = tx.send(approved);
                    mark_pending_event_resolved(app_handle, &request_id).await;
                    serde_json::json!({ "status": "ok" })
                }
                None => serde_json::json!({ "error": format!("休眠请求 {} 不存在或已被处理/超时", request_id) }),
            }
        }
        "workspace_request_more_rounds" => {
            if agent.role == AgentRole::Main {
                return serde_json::json!({
                    "error": "主 Agent 的工具轮上限由用户在 Agent 配置里调整，不走申请流程"
                });
            }
            let rounds = call.arguments.get("rounds").and_then(|v| v.as_i64()).unwrap_or(0);
            if rounds < 1 {
                return serde_json::json!({ "error": "rounds 必须是正整数" });
            }
            // 单次申请封顶，防止一句话要走天文数字的配额
            let rounds = rounds.min(50) as u32;
            let reason = call.arguments.get("reason").and_then(|v| v.as_str()).unwrap_or("未说明").to_string();

            set_agent_status(app_handle, &agent.id, AgentStatus::WaitingApproval).await;
            let approved =
                request_more_rounds_approval(app_handle, &workspace.id, agent, rounds, &reason, cancel).await;
            set_agent_status(app_handle, &agent.id, AgentStatus::Running).await;
            if approved {
                // `extra_rounds` 字段是唤醒循环识别"扩容已获批"的信号，
                // 它会据此当场提高本次唤醒的剩余配额
                serde_json::json!({
                    "status": "approved",
                    "extra_rounds": rounds,
                    "message": format!("已获批为本次唤醒追加 {} 轮工具调用", rounds)
                })
            } else {
                serde_json::json!({
                    "status": "rejected",
                    "message": "申请被拒绝或无人处理，请基于已有信息尽快给出最终回复"
                })
            }
        }
        "workspace_approve_more_rounds" | "workspace_reject_more_rounds" => {
            if agent.role != AgentRole::Main {
                return serde_json::json!({ "error": "只有主 Agent 才能审批轮数申请" });
            }
            let request_id = match call.arguments.get("request_id").and_then(|v| v.as_str()) {
                Some(id) => id.to_string(),
                None => return serde_json::json!({ "error": "缺少 request_id" }),
            };
            let approved = call.name == "workspace_approve_more_rounds";
            let pending = app_handle.state::<PendingRoundsRequests>();
            let sender = pending.0.lock().unwrap().remove(&request_id);
            match sender {
                Some(tx) => {
                    let _ = tx.send(approved);
                    mark_pending_event_resolved(app_handle, &request_id).await;
                    serde_json::json!({ "status": "ok" })
                }
                None => serde_json::json!({ "error": format!("轮数申请 {} 不存在或已被处理/超时", request_id) }),
            }
        }
        "workspace_asks" => {
            let question = call.arguments.get("question").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if question.trim().is_empty() {
                return serde_json::json!({ "error": "question 不能为空" });
            }
            set_agent_status(app_handle, &agent.id, AgentStatus::WaitingAnswer).await;
            let answer = request_user_answer(app_handle, &workspace.id, agent, &question, cancel).await;
            set_agent_status(app_handle, &agent.id, AgentStatus::Running).await;
            serde_json::json!({ "answer": answer })
        }
        "workspace_scratchpad" => {
            let action = call.arguments.get("action").and_then(|v| v.as_str()).unwrap_or("read");
            let db_state = app_handle.state::<DbState>();
            let new_content = match action {
                "clear" => Some(String::new()),
                "replace" => Some(call.arguments.get("content").and_then(|v| v.as_str()).unwrap_or("").to_string()),
                "append" => {
                    let line = call.arguments.get("content").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                    if line.is_empty() {
                        return serde_json::json!({ "error": "append 需要非空 content" });
                    }
                    let current = agent.scratchpad.clone();
                    Some(if current.is_empty() { line } else { format!("{}\n{}", current, line) })
                }
                "read" => None,
                other => return serde_json::json!({ "error": format!("未知 action: {}", other) }),
            };
            if let Some(content) = &new_content {
                let db = db_state.0.lock().await;
                match db::open_conn(&db.path) {
                    Ok(conn) => {
                        if let Err(e) = db::set_scratchpad(&conn, &agent.id, content) {
                            return serde_json::json!({ "error": format!("写入失败: {}", e) });
                        }
                    }
                    Err(e) => return serde_json::json!({ "error": format!("打开数据库连接失败: {}", e) }),
                }
            }
            let current = match &new_content {
                Some(c) => c.clone(),
                None => {
                    // 读操作现查一次库，而不是用调用这个工具时已经在内存里的
                    // agent 快照——万一同一次唤醒里工具轮之间有过其他写入
                    // （目前不会，但语义上"读"就该读最新值）。
                    let db = db_state.0.lock().await;
                    match db::open_conn(&db.path) {
                        Ok(conn) => db::get_scratchpad(&conn, &agent.id).unwrap_or_else(|_| agent.scratchpad.clone()),
                        Err(_) => agent.scratchpad.clone(),
                    }
                }
            };
            serde_json::json!({ "scratchpad": current })
        }
        "workspace_task_list" => {
            let action = call.arguments.get("action").and_then(|v| v.as_str()).unwrap_or("list");
            let db_state = app_handle.state::<DbState>();
            let db = db_state.0.lock().await;
            let conn = match db::open_conn(&db.path) {
                Ok(c) => c,
                Err(e) => return serde_json::json!({ "error": format!("打开数据库连接失败: {}", e) }),
            };
            match action {
                "add" => {
                    let content = call.arguments.get("content").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                    if content.is_empty() {
                        return serde_json::json!({ "error": "add 需要非空 content" });
                    }
                    let now = Utc::now().timestamp_millis();
                    let task = WorkspaceAgentTask { id: Uuid::new_v4().to_string(), agent_id: agent.id.clone(), content, done: false, created_at: now, updated_at: now };
                    if let Err(e) = db::insert_task(&conn, &task) {
                        return serde_json::json!({ "error": format!("新增任务失败: {}", e) });
                    }
                    // 告诉前端这个 Agent 的任务清单变了——否则用户面板上看到的
                    // 一直是旧清单，只能靠手动刷新按钮兜底。
                    let _ = app_handle.emit("workspace://tasks-updated", serde_json::json!({ "agentId": agent.id }));
                    serde_json::json!({ "status": "added", "taskId": task.id })
                }
                "complete" | "reopen" => {
                    let Some(task_id) = call.arguments.get("task_id").and_then(|v| v.as_str()) else {
                        return serde_json::json!({ "error": "缺少 task_id" });
                    };
                    if let Err(e) = db::set_task_done(&conn, task_id, action == "complete") {
                        return serde_json::json!({ "error": e.to_string() });
                    }
                    let _ = app_handle.emit("workspace://tasks-updated", serde_json::json!({ "agentId": agent.id }));
                    serde_json::json!({ "status": "ok" })
                }
                "remove" => {
                    let Some(task_id) = call.arguments.get("task_id").and_then(|v| v.as_str()) else {
                        return serde_json::json!({ "error": "缺少 task_id" });
                    };
                    if let Err(e) = db::delete_task(&conn, task_id) {
                        return serde_json::json!({ "error": format!("删除任务失败: {}", e) });
                    }
                    let _ = app_handle.emit("workspace://tasks-updated", serde_json::json!({ "agentId": agent.id }));
                    serde_json::json!({ "status": "removed" })
                }
                "list" => match db::list_tasks(&conn, &agent.id) {
                    Ok(tasks) => serde_json::json!(tasks),
                    Err(e) => serde_json::json!({ "error": format!("读取任务清单失败: {}", e) }),
                },
                other => serde_json::json!({ "error": format!("未知 action: {}", other) }),
            }
        }
        "workspace_log" => {
            let content = call.arguments.get("content").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if content.trim().is_empty() {
                return serde_json::json!({ "error": "content 不能为空" });
            }
            insert_workspace_log(app_handle, &workspace.id, Some(agent.id.clone()), "agent_note", content).await;
            serde_json::json!({ "status": "logged" })
        }
        "workspace_schedule" => {
            use crate::scheduler::{agent_tool, db as sched_db};
            let action = call.arguments.get("action").and_then(|v| v.as_str()).unwrap_or("list");
            let db_state = app_handle.state::<DbState>();
            let changed = |what: &str| {
                let _ = app_handle.emit("scheduler://changed", serde_json::json!({ "workspaceId": workspace.id, "action": what }));
            };
            match action {
                "create" => {
                    let agents: Vec<(String, String)> = {
                        let db = db_state.0.lock().await;
                        match db::open_conn(&db.path) {
                            Ok(conn) => db::list_agents(&conn, &workspace.id)
                                .unwrap_or_default()
                                .into_iter()
                                .map(|a| (a.id, a.name))
                                .collect(),
                            Err(e) => return serde_json::json!({ "error": format!("打开数据库连接失败: {}", e) }),
                        }
                    };
                    let request = match agent_tool::build_create_request(
                        &call.arguments, &workspace.id, &agent.id, &agents, Utc::now().timestamp_millis(),
                    ) {
                        Ok(r) => r,
                        Err(e) => return serde_json::json!({ "error": e }),
                    };
                    let existing = {
                        let db = db_state.0.lock().await;
                        rusqlite::Connection::open(&db.path)
                            .map_err(|e| e.to_string())
                            .and_then(|conn| sched_db::count_agent_schedules(&conn, &workspace.id).map_err(|e| e.to_string()))
                    };
                    match existing {
                        Ok(n) if n >= agent_tool::MAX_AGENT_SCHEDULES_PER_WORKSPACE => {
                            return serde_json::json!({
                                "error": format!("本工作组里 Agent 创建的定时任务已达上限 {} 个，请先 delete 不用的", agent_tool::MAX_AGENT_SCHEDULES_PER_WORKSPACE)
                            })
                        }
                        Ok(_) => {}
                        Err(e) => return serde_json::json!({ "error": format!("读取定时任务失败: {}", e) }),
                    }

                    let target_label = match &request.target_agent_id {
                        None => "工作组内所有 Agent".to_string(),
                        Some(id) => agents.iter().find(|(aid, _)| aid == id).map(|(_, n)| n.clone()).unwrap_or_else(|| id.clone()),
                    };
                    let summary = agent_tool::approval_summary(&request, &target_label);

                    set_agent_status(app_handle, &agent.id, AgentStatus::WaitingApproval).await;
                    let approved = request_tool_approval(app_handle, &workspace.id, agent, "workspace_schedule", &summary, cancel).await;
                    set_agent_status(app_handle, &agent.id, AgentStatus::Running).await;
                    if !approved {
                        return serde_json::json!({ "status": "rejected", "message": "用户没有批准创建这个定时任务" });
                    }

                    if let Err(e) = agent_tool::ensure_still_in_future(&request, Utc::now().timestamp_millis()) {
                        return serde_json::json!({ "error": e });
                    }
                    let created_by = Some(agent_tool::created_by_agent(&agent.id, &agent.name));
                    match crate::scheduler::commands::create_schedule_record(
                        request, created_by, Some(agent_tool::MAX_AGENT_SCHEDULES_PER_WORKSPACE), &db_state,
                    ).await {
                        Ok(schedule) => {
                            insert_workspace_log(
                                app_handle, &workspace.id, Some(agent.id.clone()), "schedule_created",
                                format!("{} 创建了定时任务「{}」（{}）", agent.name, schedule.name, summary["触发时间"].as_str().unwrap_or("")),
                            ).await;
                            changed("create");
                            serde_json::json!({ "status": "created", "schedule": agent_tool::schedule_summary(&schedule) })
                        }
                        Err(e) => serde_json::json!({ "error": e }),
                    }
                }
                "list" => {
                    let db = db_state.0.lock().await;
                    match rusqlite::Connection::open(&db.path)
                        .map_err(|e| e.to_string())
                        .and_then(|conn| sched_db::list_schedules(&conn, Some(&workspace.id)).map_err(|e| e.to_string()))
                    {
                        Ok(list) => serde_json::json!(list.iter().map(agent_tool::schedule_summary).collect::<Vec<_>>()),
                        Err(e) => serde_json::json!({ "error": format!("读取定时任务失败: {}", e) }),
                    }
                }
                "delete" | "toggle" => {
                    let Some(id) = call.arguments.get("schedule_id").and_then(|v| v.as_str()) else {
                        return serde_json::json!({ "error": "缺少 schedule_id" });
                    };
                    let db = db_state.0.lock().await;
                    let conn = match rusqlite::Connection::open(&db.path) {
                        Ok(c) => c,
                        Err(e) => return serde_json::json!({ "error": format!("打开数据库连接失败: {}", e) }),
                    };
                    let target = match sched_db::get_schedule(&conn, id) {
                        Ok(Some(s)) if s.workspace_id.as_deref() == Some(workspace.id.as_str()) => s,
                        Ok(_) => return serde_json::json!({ "error": "找不到这个定时任务" }),
                        Err(e) => return serde_json::json!({ "error": format!("读取定时任务失败: {}", e) }),
                    };
                    if !agent_tool::is_agent_created(target.created_by.as_deref()) {
                        return serde_json::json!({ "error": "这个任务是用户自己创建的，Agent 不能修改或删除" });
                    }
                    if action == "delete" {
                        if let Err(e) = sched_db::delete_schedule(&conn, id) {
                            return serde_json::json!({ "error": format!("删除失败: {}", e) });
                        }
                        drop(conn);
                        drop(db);
                        changed("delete");
                        serde_json::json!({ "status": "deleted" })
                    } else {
                        match sched_db::toggle_schedule(&conn, id) {
                            Ok(Some(s)) => {
                                drop(conn);
                                drop(db);
                                changed("toggle");
                                serde_json::json!({ "status": "ok", "enabled": s.enabled })
                            }
                            Ok(None) => serde_json::json!({ "error": "找不到这个定时任务" }),
                            Err(e) => serde_json::json!({ "error": format!("切换失败: {}", e) }),
                        }
                    }
                }
                other => serde_json::json!({ "error": format!("未知 action: {}", other) }),
            }
        }
        "workspace_meeting" => {
            let topic = call.arguments.get("topic").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if topic.is_empty() {
                return serde_json::json!({ "error": "topic 不能为空" });
            }
            let opening = call.arguments.get("content").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if opening.is_empty() {
                return serde_json::json!({ "error": "content（开场发言）不能为空" });
            }
            let max_speeches = call
                .arguments
                .get("max_speeches")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32)
                .unwrap_or(meeting::DEFAULT_MAX_SPEECHES)
                .clamp(1, meeting::MAX_MAX_SPEECHES);

            let all_agents = list_agents_for_workspace(app_handle, &workspace.id).await;
            // 暂停中的 Agent 不拉进会议 -- 暂停是用户明确要求它别再干活，会议邀请
            // 不应该把它绕过去。
            let others: Vec<_> = all_agents.iter().filter(|a| a.id != agent.id && a.status != AgentStatus::Paused).collect();
            if others.is_empty() {
                return serde_json::json!({ "error": "工作组内没有其他可参会的 Agent（可能都已暂停），无法召开会议" });
            }

            let meeting_id = Uuid::new_v4().to_string();
            let (tx, event_rx) = mpsc::channel::<MeetingCheckIn>(64);
            {
                let meetings = app_handle.state::<MeetingsState>();
                let mut map = meetings.0.lock().unwrap();
                if map.contains_key(&workspace.id) {
                    return serde_json::json!({ "error": "本工作组已有一场会议正在进行，请等它结束后再发起" });
                }
                map.insert(workspace.id.clone(), MeetingHandle { meeting_id: meeting_id.clone(), tx: tx.clone() });
            }

            // 发言顺序：主持人在前，其余按创建顺序（list_agents 已按 created_at 排序）。
            let participants: Vec<(String, String)> = std::iter::once((agent.id.clone(), agent.name.clone()))
                .chain(others.iter().map(|a| (a.id.clone(), a.name.clone())))
                .collect();
            let order_display = participants.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>().join(" → ");
            // 记住入场前正在休眠的与会者：散会时它们会收到专门的指示——会上
            // 派了新活就先干完、没派就重新申请休眠。刻意不做"自动还原休眠"：
            // Sleeping 是需要主 Agent 批准的完工声明，系统代填会把会上刚派的
            // 新活揣着睡死。
            let sleeping_before: std::collections::HashSet<String> = others
                .iter()
                .filter(|a| a.status == AgentStatus::Sleeping)
                .map(|a| a.id.clone())
                .collect();

            for (id, _) in &participants {
                set_agent_status(app_handle, id, AgentStatus::Meeting).await;
            }
            insert_workspace_log(
                app_handle,
                &workspace.id,
                Some(agent.id.clone()),
                "meeting",
                format!(
                    "会议开始，议题：「{}」，主持人：{}，发言顺序：{}，发言上限 {} 条",
                    topic, agent.name, order_display, max_speeches
                ),
            )
            .await;

            for a in &others {
                send_workspace_message(
                    app_handle,
                    &workspace.id,
                    "system",
                    &a.id,
                    &format!(
                        "【会议邀请】「{}」发起了会议，议题：「{}」。请立即调用 workspace_meeting_checkin \
                         工具签到参会：meeting_id 填 \"{}\"，content 留空。签到后工具会挂起等待，轮到你\
                         发言或会议结束时才会返回结果（结果里会附上你错过的全部发言）；返回后按结果里的 \
                         instruction 继续。",
                        agent.name, topic, meeting_id
                    ),
                )
                .await;
            }

            let cfg = MeetingConfig {
                meeting_id: meeting_id.clone(),
                workspace_id: workspace.id.clone(),
                topic,
                initiator_id: agent.id.clone(),
                participants,
                max_speeches,
                sleeping_before,
            };
            let coordinator_app = app_handle.clone();
            tauri::async_runtime::spawn(async move {
                meeting::run_coordinator(coordinator_app, cfg, event_rx).await;
            });

            // 主持人自己的首次签到，开场发言随之入场。
            let (reply_tx, reply_rx) = oneshot::channel();
            if tx
                .send(MeetingCheckIn { agent_id: agent.id.clone(), content: Some(opening), end_meeting: false, reply: reply_tx })
                .await
                .is_err()
            {
                return serde_json::json!({ "error": "会议协调器启动失败" });
            }
            tokio::select! {
                _ = cancel.cancelled() => serde_json::json!({ "error": "工作组已被删除" }),
                result = reply_rx => match result {
                    Ok(v) => v,
                    Err(_) => serde_json::json!({ "error": "会议已终止" }),
                },
            }
        }
        "workspace_meeting_checkin" => {
            let meeting_id = match call.arguments.get("meeting_id").and_then(|v| v.as_str()).map(str::trim) {
                Some(id) if !id.is_empty() => id.to_string(),
                _ => return serde_json::json!({ "error": "缺少 meeting_id" }),
            };
            let tx = {
                let meetings = app_handle.state::<MeetingsState>();
                let map = meetings.0.lock().unwrap();
                match map.get(&workspace.id) {
                    Some(h) if h.meeting_id == meeting_id => h.tx.clone(),
                    Some(_) => return serde_json::json!({ "error": "meeting_id 不匹配，这场会议可能已经结束" }),
                    None => return serde_json::json!({ "error": "当前没有正在进行的会议" }),
                }
            };
            let content = call
                .arguments
                .get("content")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let end_meeting = call.arguments.get("end_meeting").and_then(|v| v.as_bool()).unwrap_or(false);
            let (reply_tx, reply_rx) = oneshot::channel();
            if tx
                .send(MeetingCheckIn { agent_id: agent.id.clone(), content, end_meeting, reply: reply_tx })
                .await
                .is_err()
            {
                return serde_json::json!({ "error": "会议已结束" });
            }
            tokio::select! {
                _ = cancel.cancelled() => serde_json::json!({ "error": "工作组已被删除" }),
                result = reply_rx => match result {
                    Ok(v) => v,
                    Err(_) => serde_json::json!({ "error": "会议已终止" }),
                },
            }
        }
        _ => {
            // 权限校验：只允许调用这个 Agent 的 mcp_server_ids 白名单里的服务器
            // 暴露出来的工具，外加 server_id "builtin" 的内置工具（网络搜索/
            // 网页抓取）——它不占用 mcp_server_ids 名额，因为不是外部服务器，
            // 设计上和聊天页一样开箱即用，不需要显式授权。以前这里直接传
            // server_id=None，call_mcp_tool 会在全部已启用服务器里搜同名工具
            // 再执行——只要提示注入诱导模型说出一个未授权服务器的工具名就能
            // 绕过 Agent 的工具授权范围，所以非内置工具仍必须命中白名单。
            let db_state = app_handle.state::<DbState>();
            let owning_tool = match get_all_mcp_tools(db_state.clone()).await {
                Ok(all_tools) => all_tools
                    .into_iter()
                    .find(|t| t.name == call.name && (t.server_id == "builtin" || agent.mcp_server_ids.contains(&t.server_id))),
                Err(e) => {
                    return serde_json::json!({ "error": format!("获取 MCP 工具列表失败: {}", e) });
                }
            };
            let Some(tool) = owning_tool else {
                return serde_json::json!({ "error": format!("工具 {} 不存在，或不在该 Agent 被授权使用的 MCP 服务器范围内", call.name) });
            };
            // 无人值守缺口的另一半：权限旁路堵死了不代表安全。但给每一次工具
            // 调用都要求批准会把"自主运行"变成"事事都要盯着"，反而没人真的
            // 会去审批——只挑名字/描述命中危险关键词（删除、写入、执行命令等）
            // 的工具走审批，其余照常自动放行；用户也可以直接关掉这个开关，
            // 全部自动放行（自担风险）。
            // 白名单内的工具对该 Agent 永久放行（审批卡片上勾选"记住选择"
            // 后写入，编辑表单可撤销），不再反复弹审批
            if agent.require_tool_approval
                && is_dangerous_tool(&tool.name, &tool.description)
                && !agent.tool_whitelist.contains(&call.name)
            {
                let approved = request_tool_approval(app_handle, &workspace.id, agent, &call.name, &call.arguments, cancel).await;
                if !approved {
                    return serde_json::json!({ "error": format!("用户未批准执行工具 {}", call.name) });
                }
            }
            match call_mcp_tool(db_state, Some(tool.server_id), call.name.clone(), call.arguments.clone()).await {
                Ok(v) => v,
                Err(e) => serde_json::json!({ "error": e.to_string() }),
            }
        }
    }
}

/// 注册一条待处理的提议，通知前端，然后阻塞等待（只阻塞这一次工具调用的
/// 处理流程，不影响应用其他部分），直到用户通过 `workspace_resolve_proposal`
/// 批准/拒绝、10 分钟无响应超时、或者工作组/Agent 在此期间被删除
/// （`cancel` 触发）。如果不跟 `cancel` 做 race，这个等待原本会一直占着这个
/// 任务，最长撑满整整 10 分钟超时，删除之后还在往一个已经不存在的工作组
/// 里写日志。
async fn propose_agent_creation(
    app_handle: &AppHandle,
    pending: &PendingProposals,
    workspace_id: &str,
    proposing_agent: &WorkspaceAgent,
    draft: CreateAgentRequest,
    cancel: &CancellationToken,
) -> serde_json::Value {
    let proposal_id = Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();
    {
        let mut map = pending.0.lock().unwrap();
        map.insert(proposal_id.clone(), tx);
    }

    let _ = app_handle.emit(
        "workspace://agent-proposal",
        serde_json::json!({
            "proposalId": proposal_id,
            "workspaceId": workspace_id,
            "proposedByAgentId": proposing_agent.id,
            "proposedByAgentName": proposing_agent.name,
            "draft": draft,
            "createdAt": Utc::now().timestamp_millis(),
        }),
    );

    record_pending_event(
        app_handle,
        workspace_id,
        &proposing_agent.id,
        &proposing_agent.name,
        "proposal",
        serde_json::json!({ "draft": draft, "proposalId": proposal_id }),
        &proposal_id,
    )
    .await;

    insert_workspace_log(
        app_handle,
        workspace_id,
        Some(proposing_agent.id.clone()),
        "agent_proposal",
        format!(
            "{} 提议创建新 Agent「{}」（{} / {}），等待用户确认",
            proposing_agent.name, draft.name, draft.provider, draft.model
        ),
    )
    .await;

    let outcome = tokio::select! {
        _ = cancel.cancelled() => {
            pending.0.lock().unwrap().remove(&proposal_id);
            None
        }
        result = tokio::time::timeout(Duration::from_secs(PROPOSAL_TIMEOUT_SECS), rx) => Some(result),
    };

    let response = match outcome {
        None => {
            mark_pending_event_resolved(app_handle, &proposal_id).await;
            return serde_json::json!({ "status": "cancelled", "message": "工作组已被删除" });
        }
        Some(Ok(Ok(ProposalDecision::Approved(final_request)))) => {
            let agent_handles = app_handle.state::<WorkspaceState>().0.clone();
            match spawn_agent_internal(app_handle, agent_handles, *final_request).await {
                Ok(agent) => serde_json::json!({ "status": "approved", "agentId": agent.id, "name": agent.name }),
                Err(e) => serde_json::json!({ "status": "error", "message": e.to_string() }),
            }
        }
        Some(Ok(Ok(ProposalDecision::Rejected))) => serde_json::json!({ "status": "rejected_by_user" }),
        Some(Ok(Err(_))) => serde_json::json!({ "status": "rejected_by_user" }),
        Some(Err(_)) => {
            pending.0.lock().unwrap().remove(&proposal_id);
            serde_json::json!({ "status": "timed_out", "message": "用户在 10 分钟内没有响应，提议已取消" })
        }
    };
    mark_pending_event_resolved(app_handle, &proposal_id).await;
    response
}

/// 注册一条待处理的休眠请求，告知主 Agent（同时唤醒它），然后阻塞等待，
/// 直到主 Agent 调用 `workspace_approve_sleep`/`workspace_reject_sleep`、
/// 用户通过 `workspace_resolve_sleep_request` 越权处理、10 分钟无响应超时
/// （保持清醒是比悄无声息地让 Agent 沉默下去更安全的默认行为），或者
/// `cancel` 因工作组/Agent 被删除而触发。
async fn request_sleep_approval(
    app_handle: &AppHandle,
    workspace_id: &str,
    agent: &WorkspaceAgent,
    reason: &str,
    cancel: &CancellationToken,
) -> bool {
    let request_id = Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();
    {
        let pending = app_handle.state::<PendingSleepRequests>();
        pending.0.lock().unwrap().insert(request_id.clone(), tx);
    }

    let _ = app_handle.emit(
        "workspace://sleep-request",
        serde_json::json!({
            "requestId": request_id, "workspaceId": workspace_id,
            "agentId": agent.id, "agentName": agent.name, "reason": reason,
            "createdAt": Utc::now().timestamp_millis(),
        }),
    );

    record_pending_event(
        app_handle,
        workspace_id,
        &agent.id,
        &agent.name,
        "sleep",
        serde_json::json!({ "reason": reason, "requestId": request_id }),
        &request_id,
    )
    .await;

    if let Some(main_id) = find_main_agent_id(app_handle, workspace_id).await {
        send_workspace_message(
            app_handle,
            workspace_id,
            "system",
            &main_id,
            &format!(
                "Agent「{}」请求进入休眠状态（request_id={}），原因：{}。如果同意，调用 workspace_approve_sleep \
                 工具并填入这个 request_id；如果不同意，调用 workspace_reject_sleep。",
                agent.name, request_id, reason
            ),
        )
        .await;
    }
    insert_workspace_log(app_handle, workspace_id, Some(agent.id.clone()), "sleep_request", format!("{} 申请休眠：{}", agent.name, reason))
        .await;

    let outcome = tokio::select! {
        _ = cancel.cancelled() => {
            app_handle.state::<PendingSleepRequests>().0.lock().unwrap().remove(&request_id);
            None
        }
        result = tokio::time::timeout(Duration::from_secs(PROPOSAL_TIMEOUT_SECS), rx) => Some(result),
    };

    let approved = match outcome {
        None => {
            mark_pending_event_resolved(app_handle, &request_id).await;
            return false;
        }
        Some(Ok(Ok(approved))) => approved,
        Some(Ok(Err(_))) => false,
        Some(Err(_)) => {
            app_handle.state::<PendingSleepRequests>().0.lock().unwrap().remove(&request_id);
            false
        }
    };
    mark_pending_event_resolved(app_handle, &request_id).await;
    approved
}

/// 注册一条"追加工具轮数"申请并阻塞等待裁决（主 Agent 的审批工具 / 用户
/// 越权 / 超时或取消视为拒绝），流程与 `request_sleep_approval` 同款。
async fn request_more_rounds_approval(
    app_handle: &AppHandle,
    workspace_id: &str,
    agent: &WorkspaceAgent,
    rounds: u32,
    reason: &str,
    cancel: &CancellationToken,
) -> bool {
    let request_id = Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();
    {
        let pending = app_handle.state::<PendingRoundsRequests>();
        pending.0.lock().unwrap().insert(request_id.clone(), tx);
    }

    let _ = app_handle.emit(
        "workspace://rounds-request",
        serde_json::json!({
            "requestId": request_id, "workspaceId": workspace_id,
            "agentId": agent.id, "agentName": agent.name,
            "rounds": rounds, "reason": reason,
            "createdAt": Utc::now().timestamp_millis(),
        }),
    );

    record_pending_event(
        app_handle,
        workspace_id,
        &agent.id,
        &agent.name,
        "more_rounds",
        serde_json::json!({ "rounds": rounds, "reason": reason, "requestId": request_id }),
        &request_id,
    )
    .await;

    if let Some(main_id) = find_main_agent_id(app_handle, workspace_id).await {
        send_workspace_message(
            app_handle,
            workspace_id,
            "system",
            &main_id,
            &format!(
                "Agent「{}」申请为本次唤醒追加 {} 轮工具调用（request_id={}），理由：{}。如果同意，\
                 调用 workspace_approve_more_rounds 工具并填入这个 request_id；如果不同意，调用 \
                 workspace_reject_more_rounds。",
                agent.name, rounds, request_id, reason
            ),
        )
        .await;
    }
    insert_workspace_log(
        app_handle,
        workspace_id,
        Some(agent.id.clone()),
        "rounds_request",
        format!("{} 申请追加 {} 轮工具调用：{}", agent.name, rounds, reason),
    )
    .await;

    let outcome = tokio::select! {
        _ = cancel.cancelled() => {
            app_handle.state::<PendingRoundsRequests>().0.lock().unwrap().remove(&request_id);
            None
        }
        result = tokio::time::timeout(Duration::from_secs(PROPOSAL_TIMEOUT_SECS), rx) => Some(result),
    };

    let approved = match outcome {
        None => {
            mark_pending_event_resolved(app_handle, &request_id).await;
            return false;
        }
        Some(Ok(Ok(approved))) => approved,
        Some(Ok(Err(_))) => false,
        Some(Err(_)) => {
            app_handle.state::<PendingRoundsRequests>().0.lock().unwrap().remove(&request_id);
            false
        }
    };
    mark_pending_event_resolved(app_handle, &request_id).await;
    approved
}

/// 注册一条待处理的问题，通知前端弹出答题卡片，然后阻塞等待，直到用户
/// 通过 `workspace_resolve_question` 回答、10 分钟无响应超时、或者
/// `cancel` 因工作组/Agent 被删除而触发。
async fn request_user_answer(
    app_handle: &AppHandle,
    workspace_id: &str,
    agent: &WorkspaceAgent,
    question: &str,
    cancel: &CancellationToken,
) -> String {
    let question_id = Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();
    {
        let pending = app_handle.state::<PendingQuestions>();
        pending.0.lock().unwrap().insert(question_id.clone(), tx);
    }

    let _ = app_handle.emit(
        "workspace://question",
        serde_json::json!({
            "questionId": question_id, "workspaceId": workspace_id,
            "agentId": agent.id, "agentName": agent.name, "question": question,
            "createdAt": Utc::now().timestamp_millis(),
        }),
    );
    record_pending_event(
        app_handle,
        workspace_id,
        &agent.id,
        &agent.name,
        "question",
        serde_json::json!({ "question": question, "questionId": question_id }),
        &question_id,
    )
    .await;
    insert_workspace_log(app_handle, workspace_id, Some(agent.id.clone()), "question", format!("{} 提问：{}", agent.name, question)).await;

    let outcome = tokio::select! {
        _ = cancel.cancelled() => {
            app_handle.state::<PendingQuestions>().0.lock().unwrap().remove(&question_id);
            None
        }
        result = tokio::time::timeout(Duration::from_secs(PROPOSAL_TIMEOUT_SECS), rx) => Some(result),
    };

    let answer = match outcome {
        None => {
            mark_pending_event_resolved(app_handle, &question_id).await;
            return "（工作组已被删除）".to_string();
        }
        Some(Ok(Ok(answer))) => {
            // 把回答落库成一条静默消息（不触发唤醒——回答已经通过工具结果送进
            // 当前这次唤醒了）：时间线上问答俱全，Agent 之后的唤醒按消息表重建
            // 历史时，用户说过的话也不会凭空消失。
            let brief: String = question.chars().take(40).collect();
            let ellipsis = if question.chars().count() > 40 { "…" } else { "" };
            send_workspace_message_silent(
                app_handle,
                workspace_id,
                "user",
                &agent.id,
                &format!("（回答提问「{}{}」）{}", brief, ellipsis, answer),
            )
            .await;
            answer
        }
        Some(Ok(Err(_))) => "（用户没有回答）".to_string(),
        Some(Err(_)) => {
            app_handle.state::<PendingQuestions>().0.lock().unwrap().remove(&question_id);
            insert_workspace_log(
                app_handle,
                workspace_id,
                Some(agent.id.clone()),
                "question",
                format!("{} 的提问超时未获回答", agent.name),
            )
            .await;
            "（用户在限定时间内没有回答）".to_string()
        }
    };
    mark_pending_event_resolved(app_handle, &question_id).await;
    answer
}

/// "这个 MCP 工具一旦用错真的会造成实质损害"的关键词启发式判断——对工具的
/// 名字和描述做匹配（不区分大小写，子串匹配）。刻意只覆盖破坏性/修改性/
/// 执行类动词，不包括只读的（list/get/search/query/read/fetch 之类）——
/// 那些继续自动放行，不然审批门就会变成一堆没人真的会看、只会无脑点"同意"
/// 的噪音。中英文动词都收录了，因为 MCP 工具描述两种语言都可能出现。
const DANGEROUS_TOOL_KEYWORDS: &[&str] = &[
    "delete", "remove", "drop", "truncate", "wipe", "format", "destroy", "purge",
    "kill", "terminate", "uninstall", "shutdown", "reboot",
    "exec", "execute", "eval", "shell", "command", "spawn", "subprocess", "run_code", "runcode",
    "write", "overwrite", "modify", "move", "rename", "chmod", "chown",
    "删除", "移除", "清空", "格式化", "销毁", "卸载", "关机", "重启",
    "执行命令", "执行代码", "运行命令", "运行代码", "写入", "覆盖", "修改文件", "移动文件", "重命名",
];

fn is_dangerous_tool(name: &str, description: &str) -> bool {
    let haystack = format!("{} {}", name, description).to_lowercase();
    DANGEROUS_TOOL_KEYWORDS.iter().any(|kw| {
        if kw.is_ascii() {
            // 英文关键词要求整词命中："skill" 不该因为包含 "kill" 被拦下，
            // "commands" 也不该被 "command" 误伤。下划线/连字符/空格/中文
            // 字符都算词边界，所以 "kill_process"、"write_file" 照常命中。
            contains_ascii_word(&haystack, kw)
        } else {
            // 中文没有词边界可言，维持子串匹配。
            haystack.contains(kw)
        }
    })
}

fn contains_ascii_word(haystack: &str, word: &str) -> bool {
    let bytes = haystack.as_bytes();
    haystack.match_indices(word).any(|(pos, _)| {
        let before_ok = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric();
        let end = pos + word.len();
        let after_ok = end >= bytes.len() || !bytes[end].is_ascii_alphanumeric();
        before_ok && after_ok
    })
}

/// 注册一条待处理的 MCP 工具调用审批，通知前端，然后阻塞等待，直到用户
/// 批准/拒绝、10 分钟无响应超时、或者 `cancel` 触发。跟休眠审批的默认行为
/// （保持清醒是安全的）不同，这里超时/取消时默认是**拒绝**——一次真实的
/// 工具调用（可能涉及有文件系统/shell 能力的 MCP 服务器）如果没人处理，
/// 绝不能悄悄放行。
async fn request_tool_approval(
    app_handle: &AppHandle,
    workspace_id: &str,
    agent: &WorkspaceAgent,
    tool_name: &str,
    arguments: &serde_json::Value,
    cancel: &CancellationToken,
) -> bool {
    let approval_id = Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();
    {
        let pending = app_handle.state::<PendingToolApprovals>();
        pending.0.lock().unwrap().insert(approval_id.clone(), tx);
    }

    let _ = app_handle.emit(
        "workspace://tool-approval",
        serde_json::json!({
            "approvalId": approval_id, "workspaceId": workspace_id,
            "agentId": agent.id, "agentName": agent.name,
            "toolName": tool_name, "arguments": arguments,
            "createdAt": Utc::now().timestamp_millis(),
        }),
    );
    record_pending_event(
        app_handle,
        workspace_id,
        &agent.id,
        &agent.name,
        "tool_approval",
        serde_json::json!({ "toolName": tool_name, "arguments": arguments, "approvalId": approval_id }),
        &approval_id,
    )
    .await;
    insert_workspace_log(
        app_handle,
        workspace_id,
        Some(agent.id.clone()),
        "tool_approval",
        format!("{} 请求执行工具「{}」，等待用户批准", agent.name, tool_name),
    )
    .await;

    let outcome = tokio::select! {
        _ = cancel.cancelled() => {
            app_handle.state::<PendingToolApprovals>().0.lock().unwrap().remove(&approval_id);
            None
        }
        result = tokio::time::timeout(Duration::from_secs(PROPOSAL_TIMEOUT_SECS), rx) => Some(result),
    };

    let approved = match outcome {
        None => {
            mark_pending_event_resolved(app_handle, &approval_id).await;
            return false;
        }
        Some(Ok(Ok(approved))) => approved,
        Some(Ok(Err(_))) => false,
        Some(Err(_)) => {
            app_handle.state::<PendingToolApprovals>().0.lock().unwrap().remove(&approval_id);
            false
        }
    };
    mark_pending_event_resolved(app_handle, &approval_id).await;
    approved
}

#[cfg(test)]
mod danger_classifier_tests {
    use super::is_dangerous_tool;

    #[test]
    fn flags_destructive_and_execution_tools() {
        assert!(is_dangerous_tool("delete_file", "Delete a file from disk"));
        assert!(is_dangerous_tool("shell_exec", "Run an arbitrary shell command"));
        assert!(is_dangerous_tool("write_file", "写入文件内容"));
        assert!(is_dangerous_tool("rm_dir", "递归删除目录"));
        assert!(is_dangerous_tool("format_disk", "格式化磁盘分区"));
    }

    #[test]
    fn leaves_read_only_tools_unflagged() {
        assert!(!is_dangerous_tool("list_files", "列出目录下的文件"));
        assert!(!is_dangerous_tool("search_web", "Search the web for a query"));
        assert!(!is_dangerous_tool("get_weather", "查询天气预报"));
        assert!(!is_dangerous_tool("read_file", "读取文件内容"));
    }

    #[test]
    fn word_boundary_avoids_substring_false_positives() {
        // "skill" 里包含 "kill"、"commands" 里包含 "command"——整词匹配后
        // 这些不该再被误判成危险工具。
        assert!(!is_dangerous_tool("list_skills", "List all available skills"));
        assert!(!is_dangerous_tool("get_commands_help", "Show available commands reference"));
        // 但下划线/空格分隔的真实危险动词照常命中。
        assert!(is_dangerous_tool("kill_process", "Kill a running process by pid"));
        assert!(is_dangerous_tool("run_command", "Run a shell command"));
    }
}

#[cfg(test)]
mod forced_finalization_tests {
    use super::{raw_blocks_to_replay, require_forced_final_text};
    use crate::commands::llm::{PendingToolCall, TurnOutcome, TurnResult, TurnThinking};

    #[test]
    fn accepts_non_empty_forced_final_text() {
        let result = require_forced_final_text(Ok(TurnResult { outcome: TurnOutcome::Text("完成".to_string()), thinking: TurnThinking::default(), stop_reason: None }));
        let (text, thinking) = result.expect("非空文字应该通过");
        assert_eq!(text, "完成");
        assert!(thinking.is_empty());
    }

    #[test]
    fn rejects_silent_or_invalid_forced_final_results() {
        assert!(require_forced_final_text(Ok(TurnResult { outcome: TurnOutcome::Text("  ".to_string()), thinking: TurnThinking::default(), stop_reason: None })).is_err());
        assert!(require_forced_final_text(Ok(TurnResult { outcome: TurnOutcome::ToolCalls(vec![PendingToolCall {
            id: "unexpected".to_string(),
            name: "unused".to_string(),
            arguments: serde_json::json!({}),
        }]), thinking: TurnThinking::default(), stop_reason: None }))
        .is_err());
        assert!(require_forced_final_text(Err("timeout".to_string())).is_err());
    }

    #[test]
    fn agent_tool_round_only_replays_raw_blocks_when_the_switch_is_on() {
        // 开关关着时不能把模型原始 content 块（含思考块）回放回去：思考照常
        // 落库，但不该进请求——否则开关就形同虚设。
        let thinking = TurnThinking {
            text: Some("想过".to_string()),
            blocks: vec![serde_json::json!({"type": "thinking", "thinking": "想过", "signature": "s"})],
            raw_blocks: Some(vec![
                serde_json::json!({"type": "thinking", "thinking": "想过", "signature": "s"}),
                serde_json::json!({"type": "tool_use", "id": "call_1", "name": "t", "input": {}}),
            ]),
        };
        assert!(raw_blocks_to_replay(&thinking, true).is_some(), "开关开着才回放原始块");
        assert!(raw_blocks_to_replay(&thinking, false).is_none(), "开关关着必须回放 None");

        // 拿不到原始块（比如非 Anthropic 服务商）时也是 None
        let no_raw = TurnThinking { raw_blocks: None, ..thinking.clone() };
        assert!(raw_blocks_to_replay(&no_raw, true).is_none());

        // 空数组等同于没有
        let empty_raw = TurnThinking { raw_blocks: Some(vec![]), ..thinking };
        assert!(raw_blocks_to_replay(&empty_raw, true).is_none());
    }
}
