// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 一轮推理产出的两种结果：最终正文、或一批工具调用

use super::*;

/// 处理一轮推理交出的正文：空文本不算交卷（留给下面的强制收尾轮再逼一次），
/// 截断/被安全策略拦截的回复会把原因写进消息里。返回 true 表示这次算一次
/// 成功的最终回复。
pub(super) async fn deliver_final_text(
    app_handle: &AppHandle,
    agent: &WorkspaceAgent,
    workspace_id: &str,
    agent_id: &str,
    pass_thinking: bool,
    round_thinking: &TurnThinking,
    stop_reason: Option<String>,
    native_messages: &mut Vec<serde_json::Value>,
    text: String,
) -> bool {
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
        return false;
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
    append_text_reply(&agent.provider, native_messages, &text, Some(round_thinking), pass_thinking);
    send_workspace_message_with_thinking(app_handle, workspace_id, agent_id, "user", &text, round_thinking).await;
    true
}

/// 一轮工具调用的执行：逐个派发、记录摘要、回放进原生消息、扣配额，并在
/// 配额将尽时插入提醒。
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_tool_call_round(
    app_handle: &AppHandle,
    workspace: &Workspace,
    agent: &WorkspaceAgent,
    workspace_id: &str,
    agent_id: &str,
    cancel: &CancellationToken,
    calls: Vec<PendingToolCall>,
    round_thinking: &TurnThinking,
    pass_thinking: bool,
    native_messages: &mut Vec<serde_json::Value>,
    wake_tool_notes: &mut Vec<String>,
    max_tool_rounds: &mut u32,
    counted_rounds: &mut u32,
) {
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
        let result = dispatch_tool_call(app_handle, &workspace, &agent, call, cancel, round_thinking).await;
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
                *max_tool_rounds += extra as u32;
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
        *counted_rounds += 1;
    }
    append_tool_round(&agent.provider, native_messages, &calls, &results, raw_blocks_to_replay(round_thinking, pass_thinking));

    // 配额将尽提醒：模型自己感知不到还剩几轮，没有这个提示，
    // workspace_request_more_rounds 工具就永远不会在最需要的时刻
    // 被想起。只在"恰好还剩 1 轮"时插入——获批扩容后上限变大，
    // 下次逼近新上限时会再触发一次，语义正好。
    if *counted_rounds + 1 == *max_tool_rounds {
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
