// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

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
