// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ?????? Tauri ??

use super::*;

// ==================== Tauri 命令 ====================

/// 扫描各家官方 CLI 的凭证文件，返回可导入的来源列表
#[tauri::command]
pub fn detect_subscription_sources() -> Result<Vec<SubscriptionSourceInfo>, String> {
    let home = user_home_dir().ok_or_else(|| "无法确定用户主目录".to_string())?;
    let mut out = Vec::new();
    for provider in supported_providers() {
        // 已连接的直接跳过，避免用户重复导入同一份凭证
        if let Ok(Some(_)) = load_credential(provider) {
            continue;
        }
        for (path, kind) in candidate_sources(provider, &home) {
            if !path.is_file() {
                continue;
            }
            if let Ok(raw) = parse_source(&path, kind) {
                out.push(SubscriptionSourceInfo {
                    provider: provider.to_string(),
                    source: raw.source.clone(),
                    path: path.to_string_lossy().to_string(),
                    account_id: raw.account_id,
                    expires: raw.expires,
                });
            }
        }
    }
    Ok(out)
}

/// 从指定来源文件导入凭证到系统密钥链
#[tauri::command]
pub fn connect_subscription(provider: String, path: String) -> Result<SubscriptionStatus, String> {
    if !supported_providers().contains(&provider.as_str()) {
        return Err(format!("不支持的提供商: {}", provider));
    }
    // 路径比较时统一分隔符（前端可能传正斜杠，候选路径是平台原生分隔符）
    let normalize = |p: &str| p.replace('\\', "/");
    let kind = user_home_dir()
        .map(|home| candidate_sources(&provider, &home))
        .unwrap_or_default()
        .iter()
        .find(|(p, _)| normalize(&p.to_string_lossy()) == normalize(&path))
        .map(|(_, k)| *k);
    // 路径不在候选列表时按文件内容/文件名推断解析器，保证命令对任意路径可用
    let raw = match kind {
        Some(k) => parse_source(Path::new(&path), k)?,
        None => {
            let file = Path::new(&path)
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_default();
            if file == "auth.json" {
                // auth.json 既可能是 codex CLI 的（含 tokens 字段），
                // 也可能是 Pi 的（按 provider 取 openai-codex / kimi-coding 条目），
                // 两种格式都试一下
                parse_codex_cli(Path::new(&path)).or_else(|_| match provider.as_str() {
                    "openai" => parse_pi_agent(Path::new(&path), "openai-codex"),
                    "kimi" => parse_pi_agent(Path::new(&path), "kimi-coding"),
                    _ => Err(format!("{} 不是可识别的订阅凭证文件", path)),
                })?
            } else if file == ".credentials.json" {
                parse_claude_cli(Path::new(&path))?
            } else if file.ends_with(".toml") {
                parse_kimi_cli(Path::new(&path))?
            } else {
                return Err(format!("无法识别的凭证文件: {}", path));
            }
        }
    };
    let cred = SubscriptionCredential {
        access: raw.access,
        account_id: raw.account_id,
        expires: raw.expires,
        source: raw.source,
    };
    save_credential(&provider, &cred)?;
    log::info!("[Subscription] {} 订阅凭证已导入（来源: {}）", provider, cred.source);
    Ok(build_status(&provider, Some(cred)))
}

/// 手动粘贴 access token 保存（无官方 CLI 时使用）
#[tauri::command]
pub fn save_subscription_token(
    provider: String,
    access: String,
    account_id: Option<String>,
    expires_ms: Option<i64>,
) -> Result<SubscriptionStatus, String> {
    if !supported_providers().contains(&provider.as_str()) {
        return Err(format!("不支持的提供商: {}", provider));
    }
    let cred = SubscriptionCredential {
        access: validate_literal(&access)?,
        account_id,
        expires: expires_ms,
        source: "manual".to_string(),
    };
    save_credential(&provider, &cred)?;
    Ok(build_status(&provider, Some(cred)))
}

/// 返回全部三家提供商的连接状态
#[tauri::command]
pub fn get_subscription_statuses() -> Vec<SubscriptionStatus> {
    supported_providers()
        .iter()
        .map(|p| {
            let cred = load_credential(p).unwrap_or(None);
            build_status(p, cred)
        })
        .collect()
}

/// 断开订阅连接：删除密钥链中的凭证（不影响来源 CLI 自己的凭证文件）
#[tauri::command]
pub fn disconnect_subscription(provider: String) -> Result<(), String> {
    delete_credential(&provider)?;
    log::info!("[Subscription] {} 订阅凭证已断开", provider);
    Ok(())
}

/// 调用各家官方 usage 端点查询订阅额度
#[tauri::command]
pub async fn query_subscription_quota(provider: String) -> Result<SubscriptionQuota, String> {
    let endpoint = usage_endpoint(&provider)
        .ok_or_else(|| format!("不支持的提供商: {}", provider))?;
    let cred = load_credential(&provider)?
        .ok_or_else(|| "尚未连接订阅，请先在设置中导入凭证".to_string())?;
    let now = chrono::Utc::now().timestamp_millis();
    if cred.expires.map_or(false, |e| e < now) {
        return Err(format!("订阅凭证已过期。{}", refresh_hint(&provider)));
    }

    let mut request = reqwest::Client::builder()
        .timeout(LLM_REQUEST_TIMEOUT)
        .connect_timeout(LLM_CONNECT_TIMEOUT)
        .build()
        .map_err(|e| format!("创建 HTTP 客户端失败: {}", e))?
        .get(endpoint)
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {}", cred.access))
        .header(reqwest::header::ACCEPT, "application/json");

    // 各家端点的专属要求
    match provider.as_str() {
        "anthropic" => {
            request = request.header("anthropic-beta", "oauth-2025-04-20");
        }
        "openai" => {
            // Codex 的 usage 端点要求 originator 标识，且必须带 chatgpt-account-id
            request = request.header("originator", "codex_cli_rs");
            if let Some(account_id) = cred.account_id {
                request = request.header("chatgpt-account-id", account_id);
            }
        }
        _ => {}
    }

    let response = request
        .send()
        .await
        .map_err(|e| format!("查询额度请求失败: {}", e))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|e| format!("读取额度响应失败: {}", e))?;
    if !status.is_success() {
        // 401 通常是 token 已被吊销；不在这里替用户刷新
        let snippet: String = body.chars().take(200).collect();
        return Err(format!(
            "额度查询被拒（HTTP {}）: {}。{}",
            status.as_u16(),
            snippet,
            refresh_hint(&provider)
        ));
    }
    let json: Value = serde_json::from_str(&body)
        .map_err(|e| format!("额度响应不是合法 JSON: {}", e))?;

    parse_quota(&provider, &json)
}
