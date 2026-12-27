// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 一次 Agent 唤醒的完整处理流程

use super::*;
// ============ 子模块 ============
//
// - guardrail: 唤醒频率护栏
// - rounds: 一轮推理的两种结果（最终正文 / 工具调用）
// - finalize: 轮数上限内的无工具强制收尾
// - aftermath: 收尾善后（scratchpad 落盘、状态复位）

mod aftermath;
mod finalize;
mod guardrail;
mod rounds;

use aftermath::*;
use finalize::*;
use guardrail::*;
use rounds::*;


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

    if enforce_wake_rate_guardrail(app_handle, workspace_id, &agent, agent_id).await {
        return Ok(());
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
                if deliver_final_text(
                    app_handle,
                    &agent,
                    workspace_id,
                    agent_id,
                    pass_thinking,
                    &round_thinking,
                    stop_reason,
                    &mut native_messages,
                    text,
                )
                .await
                {
                    produced_final_text = true;
                }
                break;
            }
            TurnOutcome::ToolCalls(calls) => {
                handle_tool_call_round(
                    app_handle,
                    &workspace,
                    &agent,
                    workspace_id,
                    agent_id,
                    cancel,
                    calls,
                    &round_thinking,
                    pass_thinking,
                    &mut native_messages,
                    &mut wake_tool_notes,
                    &mut max_tool_rounds,
                    &mut counted_rounds,
                )
                .await;
            }
        }
    }

    if !produced_final_text && !cancel.is_cancelled() {
        if let Err(error) = run_forced_final_round(
            app_handle,
            &agent,
            workspace_id,
            agent_id,
            cancel,
            &system_prompt,
            &api_key,
            pass_thinking,
            &mut native_messages,
            counted_rounds,
            total_rounds,
        )
        .await
        {
            finalization_failure = Some(error);
        }
    }

    if !wake_tool_notes.is_empty() && !cancel.is_cancelled() {
        flush_tool_notes_to_scratchpad(app_handle, &agent, agent_id, &wake_tool_notes).await;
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
    restore_idle_status_unless_blocked(app_handle, agent_id).await;
    Ok(())
}
