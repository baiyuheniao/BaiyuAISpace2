// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 工具结果裁剪、展示文本与轮次预算

use super::*;

/// 执行一轮工具调用（可能是自主的 Skill 调用，也可能是真正的 MCP 工具调用），
/// 按 `tool_calls` 原来的顺序返回它们各自的结果。
pub(crate) fn truncate_text(value: &str, limit: usize) -> (String, bool) {
    if value.chars().count() <= limit { return (value.to_string(), false); }
    (format!("{}…[已截断]", value.chars().take(limit).collect::<String>()), true)
}

pub(crate) fn find_text_field(value: &serde_json::Value, keys: &[&str]) -> Option<String> {
    let object = value.as_object()?;
    keys.iter().find_map(|key| object.get(*key).and_then(|v| v.as_str()).map(str::to_string))
}

pub(crate) fn is_web_tool(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.contains("search") || name.contains("web") || name.contains("browser") || name.contains("fetch")
}

/// 供模型继续推理的确定性压缩结果。小结果保持原样；大结果限制字符串、数组和嵌套，
/// 并附带明确标记，避免模型误以为它看到了完整原始资料。
pub(crate) fn compact_tool_result(value: &serde_json::Value, tool_name: &str) -> serde_json::Value {
    let original = value.to_string();
    if original.len() <= TOOL_RESULT_CHAR_BUDGET && !is_web_tool(tool_name) { return value.clone(); }

    fn compact(value: &serde_json::Value, depth: usize) -> serde_json::Value {
        if depth >= 4 { return serde_json::json!("[嵌套内容已省略]"); }
        match value {
            serde_json::Value::String(s) => {
                if s.len() > 12_000 || s.starts_with("data:") || s.len() > 512 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '-' | '_')) {
                    serde_json::json!(truncate_text(s, 4_000).0)
                } else { value.clone() }
            }
            serde_json::Value::Array(items) => serde_json::Value::Array(items.iter().take(12).map(|item| compact(item, depth + 1)).collect()),
            serde_json::Value::Object(map) => {
                let mut result = serde_json::Map::new();
                for (key, item) in map.iter().take(24) {
                    if matches!(key.as_str(), "html" | "rawHtml" | "base64" | "binary" | "data") && item.is_string() { continue; }
                    result.insert(key.clone(), compact(item, depth + 1));
                }
                serde_json::Value::Object(result)
            }
            _ => value.clone(),
        }
    }

    let mut compacted = compact(value, 0);
    if is_web_tool(tool_name) {
        // 搜索结果是一个数组，不能只在顶层找标题/URL，否则会把对模型最有用的
        // 定位信息压成“网页结果”。抓取则保留 URL 与有限正文节选。
        if tool_name.to_ascii_lowercase().contains("search") {
            let results: Vec<_> = value.get("results").and_then(|v| v.as_array()).into_iter().flatten().take(10)
                .map(|item| serde_json::json!({
                    "title": find_text_field(item, &["title", "name"]).unwrap_or_else(|| "未命名结果".to_string()),
                    "url": find_text_field(item, &["url", "link", "href"]).unwrap_or_default(),
                    "snippet": find_text_field(item, &["snippet", "description", "content"]).map(|s| truncate_text(&s, 500).0).unwrap_or_default(),
                }))
                .collect();
            compacted = serde_json::json!({ "query": value.get("query").cloned().unwrap_or_default(), "results": results, "truncated": true });
        } else {
            let title = find_text_field(value, &["title", "name"]).unwrap_or_else(|| "网页结果".to_string());
            let url = find_text_field(value, &["url", "link", "href"]).unwrap_or_default();
            let excerpt = find_text_field(value, &["snippet", "description", "content", "text", "body"])
                .map(|s| truncate_text(&s, 2_000).0).unwrap_or_default();
            compacted = serde_json::json!({ "title": title, "url": url, "excerpt": excerpt, "truncated": true });
        }
    }
    let before = original.len();
    let (serialized, truncated) = truncate_text(&compacted.to_string(), TOOL_RESULT_CHAR_BUDGET);
    let mut output = serde_json::from_str(&serialized).unwrap_or_else(|_| serde_json::json!({ "content": serialized }));
    if truncated || before > output.to_string().len() {
        if let Some(object) = output.as_object_mut() { object.insert("_truncated".to_string(), serde_json::json!(true)); }
    }
    output
}

/// 仅用于界面，绝不影响模型上下文。网页工具显示黑白卡片所需的元数据，不透传正文。
pub(crate) fn tool_display_result(value: &serde_json::Value, tool_name: &str) -> serde_json::Value {
    if is_web_tool(tool_name) {
        let search_results = value.get("results").and_then(|v| v.as_array());
        let first_result = search_results.and_then(|results| results.first());
        let title = first_result.and_then(|item| find_text_field(item, &["title", "name"]))
            .or_else(|| find_text_field(value, &["title", "name"]))
            .unwrap_or_else(|| "网页结果".to_string());
        let url = first_result.and_then(|item| find_text_field(item, &["url", "link", "href"]))
            .or_else(|| find_text_field(value, &["url", "link", "href"]))
            .unwrap_or_default();
        let count = search_results.map(|v| v.len());
        return serde_json::json!({ "display_type": if tool_name.to_ascii_lowercase().contains("search") { "web_search" } else { "web_fetch" }, "title": title, "url": url, "result_count": count, "truncated": true });
    }
    let (preview, truncated) = truncate_text(&value.to_string(), 1_500);
    serde_json::json!({ "display_type": "preview", "preview": preview, "truncated": truncated })
}

pub(crate) fn enforce_round_tool_budget(rounds: &mut [ToolRound]) {
    let mut used = 0usize;
    let mut seen = std::collections::HashMap::new();
    // 倒序优先保留最近工具结果；较早结果退化为可追溯元信息。
    for round in rounds.iter_mut().rev() {
        for (call, result) in round.calls.iter().zip(round.results.iter_mut()).rev() {
            // 只合并完全相同的只读调用结果，保留每次调用 ID 和最近一份正文。
            if ["search","read","list","fetch"].iter().any(|word|call.function.name.contains(word)) {
                let key=(call.function.name.clone(),call.function.arguments.clone(),result.to_string());
                if let Some(latest_id)=seen.get(&key) {
                    *result=serde_json::json!({"status":"completed","duplicate_of":latest_id,"note":"结果与该次调用完全相同，请参考其正文"});
                } else { seen.insert(key,call.id.clone()); }
            }
            let size = result.to_string().len();
            if used + size <= TOOL_ROUND_TOKEN_BUDGET * 4 {
                used += size;
                continue;
            }
            let title = find_text_field(result, &["title", "name"]).unwrap_or_default();
            let url = find_text_field(result, &["url", "link", "href"]).unwrap_or_default();
            *result = serde_json::json!({
                "tool": call.function.name,
                "status": "completed",
                "title": title,
                "url": url,
                "_truncated": true,
                "note": "较早工具结果因本轮上下文预算已省略；如有必要请缩小查询范围后重新调用工具。"
            });
            used += result.to_string().len();
        }
    }
}

pub(crate) async fn execute_tool_calls(
    app_handle: &AppHandle,
    state: tauri::State<'_, DbState>,
    session_id: &str,
    message_id: &str,
    tool_calls: &[ToolCall],
    mcp_tools: &[MCPTool],
    all_skills: &[Skill],
    file_rules: &[FileAccessRule],
    working_directory: Option<&str>,
    terminal_shell: &str,
) -> Vec<serde_json::Value> {
    let mut tool_results = Vec::with_capacity(tool_calls.len());
    for tool_call in tool_calls {
        let _ = app_handle.emit("tool-call-status", ToolCallEvent {
            session_id: session_id.to_string(),
            message_id: message_id.to_string(),
            call_id: tool_call.id.clone(),
            tool_name: tool_call.function.name.clone(),
            arguments: tool_call.function.arguments.clone(),
            status: "calling".to_string(),
            result: None,
        });

        let result = if let Some(skill_id) = tool_call.function.name.strip_prefix("skill__") {
            // 模型自主调用的 Skill：这里的"工具结果"其实是该 skill 自己的
            // instructions/资源内容，而不是一次真正的 MCP 调用。
            if let Some(skill) = all_skills.iter().find(|s| s.id == skill_id) {
                log::info!("Model invoked skill: {}", skill.name);
                let content = build_skill_context(std::slice::from_ref(skill), app_handle).await;
                serde_json::json!({ "skill": skill.name, "content": content })
            } else {
                log::warn!("Skill not found for autonomous call: {}", skill_id);
                serde_json::json!({ "error": format!("skill '{}' not found", skill_id) })
            }
        } else if tool_call.function.name.starts_with("memory_") && mcp_tools.iter().any(|t|t.name==tool_call.function.name) {
            let context = crate::memory::Context::chat(session_id,working_directory);
            crate::memory::execute(app_handle,&context,&tool_call.function.name,&serde_json::from_str(&tool_call.function.arguments).unwrap_or(serde_json::Value::Null)).await
        } else if tool_call.function.name.starts_with("baiyu_file_") {
            file_tools::execute(file_rules, &tool_call.function.name, &serde_json::from_str(&tool_call.function.arguments).unwrap_or(serde_json::Value::Null))
        } else if let Some(tool) = mcp_tools.iter().find(|t| t.name == tool_call.function.name) {
            log::info!("Executing MCP tool: {}", tool.name);
            match call_mcp_tool_with_context(
                state.clone(),
                Some(tool.server_id.clone()),
                tool.name.clone(),
                serde_json::from_str(&tool_call.function.arguments).unwrap_or(serde_json::Value::Null),
                BuiltinToolContext {
                    app_handle: Some(app_handle.clone()),
                    session_id: Some(session_id.to_string()),
                    working_directory: working_directory.map(str::to_string),
                    terminal_shell: terminal_shell.to_string(),
                },
            ).await {
                Ok(result) => {
                    log::info!("Tool execution result: tool={} original_bytes={}", tool.name, result.to_string().len());
                    result
                }
                Err(e) => {
                    log::error!("Tool execution failed: {}", e);
                    serde_json::json!({ "error": e.to_string() })
                }
            }
        } else {
            log::warn!("MCP tool not found: {}", tool_call.function.name);
            serde_json::json!({ "error": format!("tool '{}' not found", tool_call.function.name) })
        };

        let is_error = result.get("error").is_some();
        let original_size = result.to_string().len();
        let display_result = tool_display_result(&result, &tool_call.function.name);
        let compact_result = compact_tool_result(&result, &tool_call.function.name);
        log::info!("Tool result compacted: tool={} original_bytes={} kept_bytes={} truncated={}", tool_call.function.name, original_size, compact_result.to_string().len(), original_size > compact_result.to_string().len());
        let _ = app_handle.emit("tool-call-status", ToolCallEvent {
            session_id: session_id.to_string(),
            message_id: message_id.to_string(),
            call_id: tool_call.id.clone(),
            tool_name: tool_call.function.name.clone(),
            arguments: tool_call.function.arguments.clone(),
            status: if is_error { "error".to_string() } else { "done".to_string() },
            result: Some(display_result.to_string()),
        });

        tool_results.push(compact_result);
    }
    tool_results
}
