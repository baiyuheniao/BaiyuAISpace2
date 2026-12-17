// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

/// 手动创建命令和一个被批准的 `workspace_create_agent` 提议共用这个函数：
/// 校验 Agent 数量安全上限、插入数据库行、启动 Agent 的后台循环。
pub(crate) async fn spawn_agent_internal(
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
pub(crate) fn prepare_agent_private_directory(workspace: &Workspace, agent_id: &str, isolation_mode: &str) -> Result<Option<String>, WorkspaceError> {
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
pub(crate) async fn run_agent_loop(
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

// ============ 子模块 ============
//
// - wake: 一次唤醒的处理流程（工具循环、审批、产出）
// - resume: 停用冷却结束后的自动恢复
// - history: 历史消息与会话系统提示的拼装

mod history;
mod resume;
mod wake;

pub(crate) use history::*;
pub(crate) use resume::*;
pub(crate) use wake::*;
