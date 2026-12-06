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

/// 一次"唤醒"：重新加载 Agent 当前配置，回放跟它相关的消息历史，然后
/// 在模型调用和工具执行之间反复交替（受 `MAX_ROUNDS_PER_WAKE` 约束），
/// 直到模型给出一段纯文本回复而不是又一次工具调用为止。
pub(crate) async fn process_agent_wake(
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
        if let Some(summary)=memory_state.compaction(&memory_context.session) { chat_history=crate::llm::apply_context_compaction(chat_history,&summary); }
        let budget=if chat_history.len()>agent.history_limit.max(8) as usize {0} else {memory_settings.context_tokens};
        if let Some(summary)=crate::llm::auto_compact_messages(&agent.provider,&agent.model,&api_key,&agent.base_url,&chat_history,budget,cancel).await.map_err(|e|WorkspaceError::InvalidConfig(e.to_string()))? {
            memory_state.save_compaction(&memory_context.session,&summary).map_err(WorkspaceError::InvalidConfig)?;
            chat_history=crate::llm::apply_context_compaction(chat_history,&summary);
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
                    Some(reason) if crate::llm::stop_reason_is_incomplete(Some(reason)) => {
                        log::warn!(
                            "[workspace] Agent「{}」回复未正常结束: {}",
                            agent.name, reason
                        );
                        format!(
                            "{}\n\n（本轮回复未完整结束：{}）",
                            text.trim_end(),
                            crate::llm::stop_reason_notice(reason)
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

/// 唤醒频率护栏自动暂停后，冷却计时器到点时调用：确认这次暂停仍是"最新"
/// 的（`token` 没被更新的自动暂停或用户手动操作超越），且状态仍是 Paused，
/// 才把它恢复成 Idle 并重新唤醒一次（冷却期间积压的消息此时才会被处理）。
pub(crate) async fn auto_resume_after_cooldown(app_handle: &AppHandle, workspace_id: &str, agent_id: &str, token: u64) {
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

/// 本轮工具轮回放时要不要带上模型原始 content 块（含思考块）：只有开关打开、
/// 服务商支持、且确实拿到了原始块时才带。关着时必须传 None——否则即使关掉了
/// 开关，思考块仍会随工具轮发出去，开关就成了摆设。
pub(crate) fn raw_blocks_to_replay<'a>(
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
pub(crate) fn require_forced_final_text(outcome: Result<TurnResult, String>) -> Result<(String, TurnThinking), String> {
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
pub(crate) async fn build_chat_history(app_handle: &AppHandle, workspace_id: &str, agent: &WorkspaceAgent) -> Vec<ChatMessage> {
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
pub(crate) async fn build_agent_system_prompt(app_handle: &AppHandle, agent: &WorkspaceAgent, latest_query: &str) -> String {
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
