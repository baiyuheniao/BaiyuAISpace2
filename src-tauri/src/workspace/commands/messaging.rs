// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

pub(crate) async fn load_agent(app_handle: &AppHandle, agent_id: &str) -> Result<Option<WorkspaceAgent>, WorkspaceError> {
    let db_state = app_handle.state::<DbState>();
    let db = db_state.0.lock().await;
    let conn = db::open_conn(&db.path)?;
    db::get_agent(&conn, agent_id)
}

pub(crate) async fn load_workspace(app_handle: &AppHandle, workspace_id: &str) -> Result<Option<Workspace>, WorkspaceError> {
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

pub(crate) async fn send_workspace_message_impl(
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

pub(crate) async fn list_agents_for_workspace(app_handle: &AppHandle, workspace_id: &str) -> Vec<WorkspaceAgent> {
    let db_state = app_handle.state::<DbState>();
    let db = db_state.0.lock().await;
    match db::open_conn(&db.path) {
        Ok(conn) => db::list_agents(&conn, workspace_id).unwrap_or_default(),
        Err(_) => vec![],
    }
}

pub(crate) async fn find_main_agent_id(app_handle: &AppHandle, workspace_id: &str) -> Option<String> {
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
pub(crate) async fn maybe_trigger_main_agent_review(app_handle: &AppHandle, workspace_id: &str) {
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
pub(crate) async fn notify_main_agent_of_error(app_handle: &AppHandle, workspace_id: &str, agent_id: &str, error: &str) {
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
pub(crate) async fn notify_main_agent_of_guardrail_escalation(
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
