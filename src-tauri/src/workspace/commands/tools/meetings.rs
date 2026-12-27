// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 圆桌会议工具：发起会议与会议签到

use super::*;

pub(super) async fn tool_workspace_meeting(app_handle: &AppHandle, workspace: &Workspace, agent: &WorkspaceAgent, call: &PendingToolCall, cancel: &CancellationToken) -> serde_json::Value {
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

pub(super) async fn tool_workspace_meeting_checkin(app_handle: &AppHandle, workspace: &Workspace, agent: &WorkspaceAgent, call: &PendingToolCall, cancel: &CancellationToken) -> serde_json::Value {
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
