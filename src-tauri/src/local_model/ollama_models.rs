// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

/// 预定义的模型源
pub fn get_model_sources() -> Vec<ModelSource> {
    vec![
        ModelSource {
            id: "ollama".to_string(),
            name: "Ollama 官方".to_string(),
            base_url: "https://registry.ollama.ai".to_string(),
            description: "Ollama 官方模型库，包含主流开源模型".to_string(),
        },
        ModelSource {
            id: "huggingface".to_string(),
            name: "HuggingFace".to_string(),
            base_url: "https://huggingface.co".to_string(),
            description: "全球最大的开源模型社区".to_string(),
        },
        ModelSource {
            id: "modelscope".to_string(),
            name: "ModelScope (魔搭)".to_string(),
            base_url: "https://modelscope.cn".to_string(),
            description: "阿里巴巴达摩院开源模型社区".to_string(),
        },
    ]
}


/// 列出 Ollama 上所有本地可用的模型
#[tauri::command]
pub async fn list_local_models(
    ollama_base_url: String,
) -> Result<Vec<LocalModelInfo>, String> {
    let client = create_ollama_client(&ollama_base_url)
        .map_err(|e| friendly_err("创建网络连接失败，请重启应用后重试", e))?;

    let url = build_ollama_url(&ollama_base_url, "/api/tags");

    let response = client
        .get(&url)
        .send()
        .await
        .map_err(|e| friendly_err("无法连接到 Ollama 服务，请确认 Ollama 已启动", e))?;

    if !response.status().is_success() {
        return Err(friendly_err("Ollama 服务返回异常状态，请检查 Ollama 是否正常运行", response.status()));
    }

    let body: OllamaListResponse = response
        .json()
        .await
        .map_err(|e| friendly_err("解析 Ollama 返回的数据失败，请确认 Ollama 版本是否兼容", e))?;

    let models: Vec<LocalModelInfo> = body
        .models
        .into_iter()
        .map(|m| LocalModelInfo {
            name: m.name.clone(),
            model: m.model,
            modified_at: m.modified_at,
            size: m.size,
            digest: m.digest,
            details: m.details,
        })
        .collect();

    Ok(models)
}

/// 从指定源拉取（下载）模型
/// 会向前端下发下载进度事件
#[tauri::command]
pub async fn pull_local_model(
    request: PullModelRequest,
    ollama_base_url: String,
    app_handle: AppHandle,
) -> Result<(), String> {
    let client = create_download_client()
        .map_err(|e| friendly_err("创建网络连接失败，请重启应用后重试", e))?;

    let url = build_ollama_url(&ollama_base_url, "/api/pull");

    // 按需给模型名加上来源前缀
    let model_ref = match request.source_id.as_deref() {
        Some("huggingface") => {
            // HuggingFace 格式：hf.co/user/model:tag 或 hf.co/user/model
            if !request.model_name.starts_with("hf.co/") {
                format!("hf.co/{}", request.model_name)
            } else {
                request.model_name.clone()
            }
        }
        Some("modelscope") => {
            // ModelScope 格式：ms://user/model，或者直接是模型名
            // Ollama 支持直接用模型名从 ModelScope 拉取
            request.model_name.clone()
        }
        _ => {
            // 默认：Ollama 官方仓库
            request.model_name.clone()
        }
    };

    let mut body = serde_json::json!({
        "name": model_ref,
        "stream": true,
    });

    if request.insecure.unwrap_or(false) {
        body["insecure"] = serde_json::json!(true);
    }

    log::info!("Pulling model: {}", model_ref);

    let response = client
        .post(&url)
        .json(&body)
        .send()
        .await
        .map_err(|e| friendly_err("无法开始下载模型，请检查网络连接和 Ollama 服务状态", e))?;

    if !response.status().is_success() {
        let error_text = response.text().await.unwrap_or_default();
        return Err(friendly_err("模型下载失败，请确认模型名称是否正确", error_text));
    }

    // 处理流式响应，持续更新进度
    use futures::StreamExt;
    let mut stream = response.bytes_stream();
    let mut buffer = String::new();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| friendly_err("下载模型时连接中断，请重试", e))?;
        let text = String::from_utf8_lossy(&chunk);
        buffer.push_str(&text);

        while let Some(pos) = buffer.find('\n') {
            let line = buffer[..pos].trim().to_string();
            buffer = buffer[pos + 1..].to_string();

            if line.is_empty() {
                continue;
            }

            if let Ok(progress) = serde_json::from_str::<serde_json::Value>(&line) {
                let status = progress["status"].as_str().unwrap_or("unknown").to_string();
                let digest = progress["digest"].as_str().unwrap_or("").to_string();
                let total = progress["total"].as_u64();
                let completed = progress["completed"].as_u64();

                let _ = app_handle.emit("download-progress", DownloadProgress {
                    model_name: request.model_name.clone(),
                    status,
                    digest,
                    total,
                    completed,
                });
            }
        }
    }

    log::info!("Model pull completed: {}", request.model_name);
    Ok(())
}

/// 从 Ollama 删除一个本地模型
#[tauri::command]
pub async fn delete_local_model(
    request: DeleteModelRequest,
    ollama_base_url: String,
) -> Result<(), String> {
    let client = create_ollama_client(&ollama_base_url)
        .map_err(|e| friendly_err("创建网络连接失败，请重启应用后重试", e))?;

    let url = build_ollama_url(&ollama_base_url, "/api/delete");

    let response = client
        .delete(&url)
        .json(&serde_json::json!({ "name": request.model_name }))
        .send()
        .await
        .map_err(|e| friendly_err("删除模型失败，请确认 Ollama 服务正在运行", e))?;

    if !response.status().is_success() {
        let error_text = response.text().await.unwrap_or_default();
        return Err(friendly_err("删除模型失败，请稍后重试", error_text));
    }

    log::info!("Model deleted: {}", request.model_name);
    Ok(())
}

/// 获取可用模型源列表
#[tauri::command]
pub async fn get_model_sources_cmd() -> Result<Vec<ModelSource>, String> {
    Ok(get_model_sources())
}

/// 获取 Ollama 版本信息
#[tauri::command]
pub async fn get_ollama_version(
    ollama_base_url: String,
) -> Result<String, String> {
    let client = create_ollama_client(&ollama_base_url)
        .map_err(|e| friendly_err("创建网络连接失败，请重启应用后重试", e))?;

    let url = build_ollama_url(&ollama_base_url, "/api/version");

    let response = client
        .get(&url)
        .send()
        .await
        .map_err(|e| friendly_err("无法连接到 Ollama 服务，请确认 Ollama 已启动", e))?;

    if !response.status().is_success() {
        return Err(friendly_err("Ollama 服务返回异常状态，请检查 Ollama 是否正常运行", response.status()));
    }

    let body: serde_json::Value = response
        .json()
        .await
        .map_err(|e| friendly_err("解析 Ollama 版本信息失败", e))?;

    Ok(body["version"].as_str().unwrap_or("unknown").to_string())
}


/// 在 Ollama 库中搜索模型
/// 使用 Ollama 网站的搜索功能来找匹配关键词的模型
#[tauri::command]
pub async fn search_ollama_models(
    query: String,
) -> Result<Vec<ModelSearchResult>, String> {
    if query.trim().is_empty() {
        return Ok(vec![]);
    }

    let client = std::sync::Arc::new(
        reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .connect_timeout(Duration::from_secs(5))
            .build()
            .map_err(|e| friendly_err("创建网络连接失败，请重启应用后重试", e))?
    );

    // 拉取 Ollama 库的搜索页面
    let search_url = format!("https://ollama.com/library?q={}", urlencoding::encode(&query));

    let response = client.get(&search_url)
        .header("User-Agent", "Mozilla/5.0")
        .send()
        .await
        .map_err(|e| friendly_err("搜索模型失败，请检查网络连接", e))?;

    if !response.status().is_success() {
        return Err(friendly_err("搜索模型失败，请稍后重试", response.status()));
    }

    let html = response.text().await.map_err(|e| friendly_err("读取搜索结果失败，请重试", e))?;

    // 从库链接里收集不重复的模型系列名称
    let mut series_names: Vec<String> = Vec::new();
    let mut seen_names = std::collections::HashSet::new();

    for line in html.lines() {
        if let Some(start) = line.find("href=\"/library/") {
            let rest = &line[start + 15..];
            if let Some(end) = rest.find('"') {
                let model_name = &rest[..end];
                if model_name.contains('/') || model_name.contains('?')
                    || model_name.contains('#') || model_name.contains(':')
                    || model_name.is_empty()
                {
                    continue;
                }
                if seen_names.contains(model_name) {
                    continue;
                }
                seen_names.insert(model_name.to_string());
                series_names.push(model_name.to_string());
                if series_names.len() >= 10 {
                    break;
                }
            }
        }
    }

    // 对每个模型系列，并发拉取它的标签列表
    let html_ref = std::sync::Arc::new(html);
    let tasks: Vec<_> = series_names.into_iter().map(|name| {
        let client = client.clone();
        let html_ref = html_ref.clone();
        tokio::spawn(async move {
            let description = extract_nearby_text(&html_ref, &name);
            let tags = fetch_model_tags(&client, &name).await;
            (name, description, tags)
        })
    }).collect();

    let mut results = Vec::new();
    for task in tasks {
        if let Ok((name, description, tags)) = task.await {
            results.push(ModelSearchResult {
                name,
                description,
                tags,
                size_info: String::new(),
            });
        }
    }

    Ok(results)
}

/// 从模型在 Ollama 库中的页面获取可用标签。
/// 返回类似 ["1b", "3b", "7b", "70b"] 这样的标签名列表。
pub(crate) async fn fetch_model_tags(client: &reqwest::Client, model_name: &str) -> Vec<String> {
    let url = format!("https://ollama.com/library/{}/tags", model_name);
    let Ok(response) = client.get(&url)
        .header("User-Agent", "Mozilla/5.0")
        .send()
        .await else { return vec![]; };

    if !response.status().is_success() {
        return vec![];
    }

    let Ok(html) = response.text().await else { return vec![]; };

    // 标签页面列出的 href 形如 /library/{model}:{tag}
    // 这里只提取冒号后面的标签部分。
    let prefix = format!("/library/{}:", model_name);
    let mut tags: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    for line in html.lines() {
        let mut search_start = 0;
        while let Some(pos) = line[search_start..].find(&prefix) {
            let abs_pos = search_start + pos + prefix.len();
            let rest = &line[abs_pos..];
            // 标签在遇到下一个 `"` 或 `/` 处结束
            let end = rest.find(|c: char| c == '"' || c == '/' || c == '?').unwrap_or(rest.len());
            let tag = rest[..end].trim();
            if !tag.is_empty() && !seen.contains(tag) {
                seen.insert(tag.to_string());
                tags.push(tag.to_string());
            }
            search_start = abs_pos + end;
            if search_start >= line.len() { break; }
        }
    }

    // 过滤掉底层的量化变体标签（q2_K、q4_K_M、f16 等）。
    // 只保留对大多数用户有意义的顶层体积/类型标签。
    tags.retain(|t| is_top_level_tag(t));

    tags
}

/// 对典型用户想看到的标签返回 true：
///   - 单纯的体积标签："7b"、"72b"、"0.5b"
///   - 不带量化后缀的 instruction / base / vision / code / tool 变体，
///     例如 "7b-instruct"、"3b-base"、"8b-code-instruct"
///   会被过滤掉的：
///     - "latest"（只是个别名，不是真实版本号）
///     - 量化变体：-q2_K、-q4_0、-q4_K_M、-f16、-fp16、-q8_0 等
pub(crate) fn is_top_level_tag(tag: &str) -> bool {
    let lower = tag.to_lowercase();

    // 过滤掉 "latest" —— 它只是个别名，不是真实版本号
    if lower == "latest" {
        return false;
    }

    // Ollama 使用的量化后缀模式
    let quant_suffixes = [
        "-q2_k", "-q3_k_s", "-q3_k_m", "-q3_k_l",
        "-q4_0", "-q4_1", "-q4_k_s", "-q4_k_m",
        "-q5_0", "-q5_1", "-q5_k_s", "-q5_k_m",
        "-q6_k", "-q8_0", "-f16", "-fp16",
        // 以及不带前导横线的裸后缀（正常不该出现，但以防万一）
        "q2_k", "q3_k_s", "q3_k_m", "q3_k_l",
        "q4_0", "q4_1", "q4_k_s", "q4_k_m",
        "q5_0", "q5_1", "q5_k_s", "q5_k_m",
        "q6_k", "q8_0",
    ];
    !quant_suffixes.iter().any(|suffix| lower.ends_with(suffix))
}

/// 从 HTML 中提取模型名称附近的描述文本
pub(crate) fn extract_nearby_text(html: &str, model_name: &str) -> String {
    let search_pattern = format!("/library/{}\"", model_name);
    if let Some(pos) = html.find(&search_pattern) {
        let nearby = &html[pos..std::cmp::min(pos + 500, html.len())];
        if let Some(start) = nearby.find(">") {
            let after_tag = &nearby[start + 1..];
            if let Some(end) = after_tag.find("<") {
                let text = after_tag[..end].trim();
                if !text.is_empty() && text != model_name {
                    return text.to_string();
                }
            }
        }
    }
    String::new()
}
