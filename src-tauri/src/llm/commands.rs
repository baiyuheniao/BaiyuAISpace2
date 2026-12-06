// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

pub(crate) static ACTIVE_STREAMS: Lazy<Arc<Mutex<HashMap<String, CancellationToken>>>> =
    Lazy::new(|| Arc::new(Mutex::new(HashMap::new())));

// 错误类型

#[tauri::command]
pub async fn stream_message(
    request: SendMessageRequest,
    state: tauri::State<'_, DbState>,
    app_handle: AppHandle,
) -> Result<(), LLMError> {
    log::info!(
        "[LLM] stream_message: session={} provider={} model={} messages={} mcp={}",
        request.session_id, request.provider, request.model,
        request.messages.len(), request.enable_mcp
    );
    
    let api_key = get_api_key(&request)?;
    let memory_state = app_handle.state::<crate::memory::MemoryState>();
    let _memory_activity = memory_state.activity();
    let memory_context = crate::memory::Context::chat(&request.session_id, request.working_directory.as_deref());
    let message_id = Uuid::new_v4().to_string();
    let session_id = request.session_id.clone();

    // 创建一个取消令牌并注册，这样 `cancel_stream` 就能通知这个正在进行
    // 的请求提前停止。
    let cancel_token = CancellationToken::new();
    {
        let mut streams = ACTIVE_STREAMS.lock().await;
        streams.insert(session_id.clone(), cancel_token.clone());
    }

    // 无论函数从哪条路径返回，都要把这个令牌注销掉——用 spawn 是因为 Drop
    // 里没法直接执行异步的加锁操作。
    let _cleanup = scopeguard::guard(session_id.clone(), |sid| {
        tauri::async_runtime::spawn(async move {
            let mut streams = ACTIVE_STREAMS.lock().await;
            streams.remove(&sid);
        });
    });
    
    // 提前把所有已启用 MCP 服务器的工具都取出来——不管 `enable_mcp` 是什么值
    // 都需要，因为哪怕全局 MCP 开关是关的，手动激活的 Skill 仍然可能带上它
    // 自己绑定的服务器的工具进入对话。
    let all_mcp_tools = match get_all_mcp_tools(state.clone()).await {
        Ok(tools) => tools,
        Err(e) => {
            log::warn!("Failed to get MCP tools: {}", e);
            vec![]
        }
    };

    // 加载 skill 列表，并拆分成"本轮手动激活的"和"已启用但交给模型自己
    // 判断要不要调用的"两组。
    let all_skills = {
        let db = state.0.lock().await;
        db.get_skills().unwrap_or_else(|e| {
            log::warn!("Failed to load skills: {}", e);
            vec![]
        })
    };
    let active_skills: Vec<Skill> = all_skills
        .iter()
        .filter(|s| s.enabled && request.active_skill_ids.contains(&s.id))
        .cloned()
        .collect();
    let autonomous_skills: Vec<Skill> = if request.enable_skill_autonomy {
        all_skills
            .iter()
            .filter(|s| s.enabled && !request.active_skill_ids.contains(&s.id))
            .cloned()
            .collect()
    } else {
        vec![]
    };

    // 本轮实际暴露出去的工具：全局 MCP 集合（如果启用了）加上手动激活的
    // skill 各自绑定的工具，去重后的结果。
    let mut mcp_tools: Vec<MCPTool> = if request.enable_mcp { all_mcp_tools.clone() } else { vec![] };
    for skill in &active_skills {
        for tool in &all_mcp_tools {
            if skill.bound_mcp_server_ids.contains(&tool.server_id)
                && !mcp_tools.iter().any(|t| t.server_id == tool.server_id && t.name == tool.name)
            {
                mcp_tools.push(tool.clone());
            }
        }
    }
    // 内置文件工具独立于 MCP 总开关，只由当前 Chat 的持久化授权决定。
    let file_rules = file_tools::rules_for_directory(request.working_directory.as_deref(), &request.file_access_mode);
    mcp_tools.extend(file_tools::tool_defs(&file_rules));
    if memory_state.settings().enabled { mcp_tools.extend(crate::memory::tool_defs()); }

    // 把手动激活的 skill 的 instructions（加上可读资源文件的内容）作为一段
    // system prompt 注入进去，是和已有的 system 消息合并，而不是替换掉它。
    let mut effective_messages = request.messages.clone();

    // 压缩不会删掉历史消息；它只改变这一轮实际送入模型的“活动上下文”。
    // 系统消息继续完整保留，较早对话由最新摘要替代，最近几轮仍原样保留。
    let context_compaction = {
        let db = state.0.lock().await;
        db.get_context_compaction(&request.session_id)
            .map_err(|e| LLMError::ApiError(format!("读取上下文摘要失败: {e}")))?
    };
    if let Some(compaction) = context_compaction {
        effective_messages = apply_context_compaction(effective_messages, &compaction);
    }
    let memory_settings = memory_state.settings();
    if memory_settings.enabled {
        append_memory_prompt(&mut effective_messages,format!("【当前会话环境（由应用提供）】{}",serde_json::json!({"session_id":request.session_id,"working_directory":request.working_directory,"file_access":request.file_access_mode,"date":chrono::Local::now().format("%Y-%m-%d").to_string()})));
    }
    if memory_settings.enabled && memory_settings.auto_compact {
        if let Some(compaction) = auto_compact_messages(&request.provider, &request.model, &api_key, &request.base_url, &effective_messages, memory_settings.context_tokens, &cancel_token).await? {
            state.0.lock().await.save_context_compaction(&request.session_id, &compaction)
                .map_err(|e| LLMError::ApiError(format!("保存自动摘要失败：{e}")))?;
            effective_messages = apply_context_compaction(effective_messages, &compaction);
        }
    }
    if let Some(latest) = request.messages.iter().rev().find(|m|m.role=="user") {
        let memory_prompt = crate::memory::prompt(&app_handle, &memory_context, &latest.content).await;
        if !memory_prompt.is_empty() {
            append_memory_prompt(&mut effective_messages, memory_prompt);
        }
    }
    if !active_skills.is_empty() {
        let skill_context = build_skill_context(&active_skills, &app_handle).await;
        if !skill_context.is_empty() {
            if !effective_messages.is_empty() && effective_messages[0].role == "system" {
                effective_messages[0].content =
                    format!("{}\n\n{}", effective_messages[0].content, skill_context);
            } else {
                effective_messages.insert(0, ChatMessage {
                    id: Uuid::new_v4().to_string(),
                    role: "system".to_string(),
                    thinking: None,
                    thinking_blocks: None,
                    content: skill_context,
                    timestamp: chrono::Utc::now().timestamp_millis(),
                    error: None,
                    images: vec![],
                    videos: vec![],
                    token_usage: None,
                    tool_calls: None,
                });
            }
        }
    }

    let url = build_url(&request.provider, &request.base_url, &request.model, true);
    // 记录 provider/base/model 便于调试（不要记录 API key）
    log::debug!(
        "LLM request details: provider={} base_url='{}' model='{}'",
        request.provider,
        request.base_url,
        request.model
    );

    if url.trim().is_empty() {
        log::error!(
            "Invalid URL constructed for provider={} base_url='{}' model='{}'",
            request.provider,
            request.base_url,
            request.model
        );
        return Err(LLMError::ApiError("Invalid target URL".to_string()));
    }

    let mut body = build_stream_request_body(&request.provider, &request.model, &effective_messages, &mcp_tools, request.enable_thinking, request.max_tokens, request.include_thinking_history);
    append_skill_tools(&mut body, &request.provider, &autonomous_skills);
    // OpenAI 的缓存路由键 + 各家的思考强度：都只对官方支持的服务商生效
    apply_prompt_cache_key(&mut body, &request.provider, &request.session_id);
    apply_reasoning_effort(
        &mut body,
        &request.provider,
        &request.model,
        request.enable_thinking,
        request.thinking_effort.as_deref(),
    );
    let mut headers = build_headers(&request.provider, &api_key);
    // 思考块回传必须带上对应的 Anthropic beta 头（见 apply_anthropic_thinking_beta）
    apply_anthropic_thinking_beta(
        &request.provider,
        &mut headers,
        request.include_thinking_history && supports_thinking_passthrough(&request.provider),
    );

    log::debug!("Constructed URL for provider {}: {}", request.provider, url);

    let masked_auth = if let Some(h) = headers.get(reqwest::header::AUTHORIZATION) {
        match h.to_str() {
            Ok(s) => mask_auth_header_value(s),
            Err(_) => "<non-utf8>".to_string(),
        }
    } else if let Some(h) = headers.get("x-api-key") {
        match h.to_str() {
            Ok(s) => mask_auth_header_value(s),
            Err(_) => "<non-utf8>".to_string(),
        }
    } else {
        "<none>".to_string()
    };

    log::debug!("Auth header (masked): {}", masked_auth);

    let first_turn = match stream_turn(
        &app_handle,
        &request,
        &message_id,
        &url,
        &body,
        &api_key,
        &cancel_token,
        false,
    )
    .await
    {
        Ok(StreamedTurnEnd::Finished(turn)) => turn,
        Ok(StreamedTurnEnd::Cancelled) => {
            log::info!("Stream cancelled for session: {}", session_id);
            emit_stream_chunk(&app_handle, &request, &message_id, String::new(), false, true);
            return Ok(());
        }
        Err(e) => {
            log::error!("LLM request failed for url '{}': {:?}", url, e);
            return Err(e);
        }
    };

    finalize_turn(
        &app_handle,
        state.clone(),
        &request,
        &message_id,
        &effective_messages,
        &mcp_tools,
        &all_skills,
        &autonomous_skills,
        first_turn,
        request.max_tokens,
        &file_rules,
        &api_key,
        &cancel_token,
    )
    .await
}

/// 手动创建上下文摘要并持久化活动上下文边界。该操作不删除任何历史消息。
#[tauri::command]
pub async fn compact_chat_context(
    request: CompactChatContextRequest,
    state: tauri::State<'_, DbState>,
) -> Result<CompactChatContextResult, LLMError> {
    let non_system: Vec<&ChatMessage> = request
        .messages
        .iter()
        .filter(|message| message.role != "system" && !message.content.trim().is_empty())
        .collect();
    if non_system.len() < 4 {
        return Err(LLMError::ApiError("至少需要两轮完整对话才能压缩上下文".to_string()));
    }

    let preserve_from_timestamp = non_system
        .iter()
        .rev()
        .take(6)
        .last()
        .map(|message| message.timestamp)
        .unwrap_or(0);
    let focus = request.focus.trim();
    let source = build_compaction_source(&request.messages);
    let prompt = if focus.is_empty() {
        format!("请压缩下面的完整历史。\n{source}")
    } else {
        format!("压缩重点：{focus}\n\n请压缩下面的完整历史。\n{source}")
    };
    let api_key = get_api_key_for_config(&request.provider, &request.api_config_id)?;
    let native_messages = vec![serde_json::json!({ "role": "user", "content": prompt })];
    let outcome = run_turn(
        &request.provider,
        &request.model,
        &api_key,
        &request.base_url,
        Some(COMPACTION_SYSTEM_PROMPT),
        &native_messages,
        &[],
        Some(request.max_tokens.unwrap_or(16_000).clamp(1_000, 256_000)),
        false,
        true,
        false,
    )
    .await?;
    let summary = match outcome.outcome {
        TurnOutcome::Text(text) if !text.trim().is_empty() => text,
        TurnOutcome::Text(_) => return Err(LLMError::ApiError("模型没有返回可用的上下文摘要".to_string())),
        TurnOutcome::ToolCalls(_) => return Err(LLMError::ApiError("压缩模型意外请求了工具调用".to_string())),
    };
    let compaction = ContextCompaction {
        summary: summary.clone(),
        preserve_from_timestamp,
        created_at: chrono::Utc::now().timestamp_millis(),
    };
    {
        let db = state.0.lock().await;
        db.save_context_compaction(&request.session_id, &compaction)
            .map_err(|e| LLMError::ApiError(format!("保存上下文摘要失败: {e}")))?;
    }
    log::info!("[LLM] Context compacted: session={} preserve_from={}", request.session_id, preserve_from_timestamp);
    Ok(CompactChatContextResult { summary, preserve_from_timestamp })
}

/// 取消某个会话正在进行的流
#[tauri::command]
pub async fn cancel_stream(session_id: String) -> Result<(), String> {
    let streams = ACTIVE_STREAMS.lock().await;
    if let Some(token) = streams.get(&session_id) {
        token.cancel();
        log::info!("Cancelled stream for session: {}", session_id);
    } else {
        // 用户点击停止到这条命令实际执行之间，流可能已经自然结束了——
        // 这不算错误情况。
        log::info!("No active stream found for session: {} (already finished?)", session_id);
    }
    Ok(())
}
