// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 历史消息回放与系统提示拼装

use super::*;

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
