// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 轮数上限内没交出回复时的兜底：无工具强制收尾轮

use super::*;

/// 强制交卷轮：追加一条「预算用完，立即交卷」指令，再跑一轮**不带任何工具**
/// 的推理——请求里没有 tools 字段，模型只能基于已经拿到的结果给出文字回复。
/// 失败时返回错误字符串，由调用方决定怎么收场。
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_forced_final_round(
    app_handle: &AppHandle,
    agent: &WorkspaceAgent,
    workspace_id: &str,
    agent_id: &str,
    cancel: &CancellationToken,
    system_prompt: &str,
    api_key: &str,
    pass_thinking: bool,
    native_messages: &mut Vec<serde_json::Value>,
    counted_rounds: u32,
    total_rounds: u32,
) -> Result<(), String> {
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
        api_key,
        &agent.base_url,
        Some(system_prompt),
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
            append_text_reply(&agent.provider, native_messages, &text, Some(&thinking), pass_thinking);
            send_workspace_message_with_thinking(app_handle, workspace_id, agent_id, "user", &text, &thinking).await;
            Ok(())
        }
        Err(error) => {
            log::warn!("[workspace] Agent「{}」强制收尾失败: {}", agent.name, error);
            Err(error)
        }
    }
}
