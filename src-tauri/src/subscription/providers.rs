// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ???? CLI ??????????????????????

use super::*;

// ==================== 提供商元数据 ====================

pub(super) fn provider_name(provider: &str) -> &'static str {
    match provider {
        "openai" => "OpenAI",
        "anthropic" => "Anthropic",
        "kimi" => "Kimi",
        _ => "未知",
    }
}

pub(super) fn supported_providers() -> [&'static str; 3] {
    ["openai", "anthropic", "kimi"]
}

/// 各家官方额度查询端点（各家 CLI 自用的内部 API，Pi 生态已验证）
pub(super) fn usage_endpoint(provider: &str) -> Option<&'static str> {
    match provider {
        "anthropic" => Some("https://api.anthropic.com/api/oauth/usage"),
        "openai" => Some("https://chatgpt.com/backend-api/wham/usage"),
        "kimi" => Some("https://api.kimi.com/coding/v1/usages"),
        _ => None,
    }
}

/// 官方 CLI 刷新凭证的最小操作提示（token 过期时展示给用户）
pub(super) fn refresh_hint(provider: &str) -> &'static str {
    match provider {
        "openai" => "请运行 codex CLI 任意命令（如 codex --version）完成刷新后重新导入",
        "anthropic" => "请运行 Claude Code 任意命令完成刷新后重新导入",
        "kimi" => "请运行 Kimi Code CLI 任意命令完成刷新后重新导入",
        _ => "请重新登录对应官方 CLI 后重新导入",
    }
}

pub(super) fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// 某提供商的全部候选凭证来源（路径 + 解析器类型）
pub(super) fn candidate_sources(provider: &str, home: &Path) -> Vec<(PathBuf, &'static str)> {
    match provider {
        "openai" => vec![
            (home.join(".codex").join("auth.json"), "codex_cli"),
            (home.join(".pi").join("agent").join("auth.json"), "pi_agent:openai-codex"),
        ],
        "anthropic" => vec![(
            home.join(".claude").join(".credentials.json"),
            "claude_cli",
        )],
        "kimi" => vec![
            (home.join(".kimi").join("config.toml"), "kimi_cli"),
            (home.join(".pi").join("agent").join("auth.json"), "pi_agent:kimi-coding"),
        ],
        _ => vec![],
    }
}

// ==================== 凭证解析 ====================

/// 解析出的原始凭证字段（refresh token 只解析不持久化，见 SubscriptionCredential 注释）
pub(super) struct RawCredential {
    pub(super) access: String,
    pub(super) account_id: Option<String>,
    pub(super) expires: Option<i64>,
    /// 来源类型（去掉 pi_agent 的条目后缀）
    pub(super) source: String,
}

/// Pi auth.json 的严格校验：拒绝 $ 开头或 ! 开头的值，防止 shell 展开/命令注入
pub(super) fn validate_literal(value: &str) -> Result<String, String> {
    let v = value.trim();
    if v.is_empty() {
        return Err("凭证字段为空".to_string());
    }
    if v.starts_with('$') || v.starts_with('!') {
        return Err("凭证格式不合法（疑似引用或命令注入，已拒绝）".to_string());
    }
    Ok(v.to_string())
}

/// 把各种格式的过期时间统一转成毫秒时间戳：
/// 数字 >= 1e12 视为毫秒；>= 1e9 视为秒；字符串尝试 RFC3339 / 数字
pub(super) fn parse_expires_ms(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => {
            let f = n.as_f64()?;
            if f >= 1e12 {
                Some(f as i64)
            } else if f >= 1e9 {
                Some((f * 1000.0) as i64)
            } else {
                None
            }
        }
        Value::String(s) => {
            let s = s.trim();
            if let Ok(f) = s.parse::<f64>() {
                return parse_expires_ms(&Value::Number(
                    serde_json::Number::from_f64(f).unwrap_or(serde_json::Number::from(0)),
                ));
            }
            chrono::DateTime::parse_from_rfc3339(s)
                .ok()
                .map(|dt| dt.timestamp_millis())
        }
        _ => None,
    }
}

pub(super) fn json_string(value: Option<&Value>) -> Option<String> {
    value.and_then(|v| v.as_str()).map(|s| s.to_string())
}

/// 解析 codex CLI 的 ~/.codex/auth.json
/// 结构: {"tokens": {"access_token", "refresh_token", "account_id"}, "expires_at": ISO8601 或秒级数字}
pub(super) fn parse_codex_cli(path: &Path) -> Result<RawCredential, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("读取 {} 失败: {}", path.display(), e))?;
    let json: Value = serde_json::from_str(&text)
        .map_err(|e| format!("解析 {} 失败（不是合法 JSON）: {}", path.display(), e))?;
    let tokens = json
        .get("tokens")
        .ok_or_else(|| format!("{} 中没有 tokens 字段", path.display()))?;
    let access = validate_literal(
        tokens
            .get("access_token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("{} 中没有 tokens.access_token", path.display()))?,
    )?;
    let expires = json
        .get("expires_at")
        .and_then(parse_expires_ms)
        .or_else(|| tokens.get("expires_at").and_then(parse_expires_ms));
    Ok(RawCredential {
        access,
        account_id: json_string(tokens.get("account_id")),
        expires,
        source: "codex_cli".to_string(),
    })
}

/// 解析 Claude Code 的 ~/.claude/.credentials.json
/// 结构: {"claudeAiOauth": {"accessToken", "refreshToken", "expiresAt"(毫秒), "scopes"}}
pub(super) fn parse_claude_cli(path: &Path) -> Result<RawCredential, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("读取 {} 失败: {}", path.display(), e))?;
    let json: Value = serde_json::from_str(&text)
        .map_err(|e| format!("解析 {} 失败（不是合法 JSON）: {}", path.display(), e))?;
    let oauth = json
        .get("claudeAiOauth")
        .ok_or_else(|| format!("{} 中没有 claudeAiOauth 字段", path.display()))?;
    let access = validate_literal(
        oauth
            .get("accessToken")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("{} 中没有 claudeAiOauth.accessToken", path.display()))?,
    )?;
    Ok(RawCredential {
        access,
        account_id: json_string(oauth.get("accountId")).or_else(|| json_string(oauth.get("account_id"))),
        expires: oauth.get("expiresAt").and_then(parse_expires_ms),
        source: "claude_cli".to_string(),
    })
}

/// 解析 Pi 的 ~/.pi/agent/auth.json 中指定条目的 schema:
/// {"<key>": {"access", "accountId", "refresh"(忽略), "expires"(毫秒)}}
pub(super) fn parse_pi_agent(path: &Path, entry_key: &str) -> Result<RawCredential, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("读取 {} 失败: {}", path.display(), e))?;
    let json: Value = serde_json::from_str(&text)
        .map_err(|e| format!("解析 {} 失败（不是合法 JSON）: {}", path.display(), e))?;
    let entry = json
        .get(entry_key)
        .ok_or_else(|| format!("{} 中没有 {} 条目", path.display(), entry_key))?;
    let access = validate_literal(
        entry
            .get("access")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("{} 的 {} 条目中缺少 access 字段", path.display(), entry_key))?,
    )?;
    Ok(RawCredential {
        access,
        account_id: json_string(entry.get("accountId")),
        expires: entry.get("expires").and_then(parse_expires_ms),
        source: "pi_agent".to_string(),
    })
}

/// 极简 TOML 子集解析：只处理 `[section]` 头与 `key = "value"` / `key = 数字` 行，
/// 用于读取 Kimi Code CLI 的 config.toml 中的凭证字段。
pub(super) fn parse_simple_toml(text: &str) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        let Some((key, raw)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().to_string();
        let raw = raw.trim();
        // 去掉行尾注释（简单处理：只在值不是引号字符串时才截 #）
        let value = if raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2 {
            Value::String(raw[1..raw.len() - 1].to_string())
        } else if let Ok(n) = raw.parse::<i64>() {
            Value::Number(n.into())
        } else if let Ok(f) = raw.parse::<f64>() {
            serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number)
        } else {
            continue;
        };
        out.push((key, value));
    }
    out
}

/// 解析 Kimi Code CLI 的 ~/.kimi/config.toml：在整个文件里按字段名匹配凭证
/// （access_token / accessToken / token，expires*，account*；refresh_token 只读不存）
pub(super) fn parse_kimi_cli(path: &Path) -> Result<RawCredential, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("读取 {} 失败: {}", path.display(), e))?;
    let entries = parse_simple_toml(&text);
    let find = |names: &[&str]| -> Option<Value> {
        entries
            .iter()
            .find(|(k, _)| names.iter().any(|n| k.eq_ignore_ascii_case(n)))
            .map(|(_, v)| v.clone())
    };
    let access_raw = find(&["access_token", "accessToken", "access", "token"])
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .ok_or_else(|| format!("{} 中没有找到 access_token 字段", path.display()))?;
    let access = validate_literal(&access_raw)?;
    Ok(RawCredential {
        access,
        account_id: find(&["account_id", "accountId", "account"])
            .and_then(|v| v.as_str().map(|s| s.to_string())),
        expires: find(&["expires_at", "expiresAt", "expires", "expire_at"])
            .and_then(|v| parse_expires_ms(&v)),
        source: "kimi_cli".to_string(),
    })
}

pub(super) fn parse_source(path: &Path, source_kind: &str) -> Result<RawCredential, String> {
    if source_kind == "codex_cli" {
        parse_codex_cli(path)
    } else if source_kind == "claude_cli" {
        parse_claude_cli(path)
    } else if let Some(entry) = source_kind.strip_prefix("pi_agent:") {
        parse_pi_agent(path, entry)
    } else if source_kind == "kimi_cli" {
        parse_kimi_cli(path)
    } else {
        Err(format!("未知的凭证来源类型: {}", source_kind))
    }
}
