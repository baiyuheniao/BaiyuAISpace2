// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

/**
 * 订阅连接模块
 *
 * 功能说明:
 * - 复用各家官方 CLI 的 OAuth 凭证（OpenAI Codex / Claude Code / Kimi Code），
 *   把 access token 导入系统密钥链统一管理，避免用户重复登录。
 * - 连接后可直接在设置页查询各家订阅额度（5 小时 / 7 天 / 月度窗口）。
 * - 只读 + 委托刷新：绝不自己用 refresh_token 交换新 token；
 *   token 过期后提示用户运行对应官方 CLI 完成刷新，再重新导入。
 *
 * 凭证来源（与 Pi Coding Agent 生态的 auth.json 约定保持一致）:
 * - OpenAI:  ~/.codex/auth.json（codex CLI），或 ~/.pi/agent/auth.json 的 openai-codex 条目
 * - Anthropic: ~/.claude/.credentials.json（Claude Code）
 * - Kimi:    ~/.kimi/config.toml（Kimi Code CLI），或 ~/.pi/agent/auth.json 的 kimi-coding 条目
 */

use std::path::{Path, PathBuf};

use keyring::Entry as KeyringEntry;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::constants::{LLM_CONNECT_TIMEOUT, LLM_REQUEST_TIMEOUT};

/// 密钥链中的应用名（与 secure_storage.rs 保持一致）
const KEYRING_APP: &str = "BaiyuAISpace";
/// 订阅凭证在密钥链中的前缀
const KEYRING_PREFIX: &str = "subscription_";

// ==================== 数据类型 ====================

/// 统一后的订阅凭证结构（对齐 Pi auth.json 的 schema：access / accountId / expires）
///
/// 注意：Windows Credential Manager 单条凭据有 2560 字符上限，存不下
/// access + refresh + id token 的完整组合；加上「委托刷新」原则（本应用
/// 从不自己刷新 token，过期交给官方 CLI），这里只持久化 access token。
#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionCredential {
    /// OAuth access token
    pub access: String,
    /// 账号标识（OpenAI Codex 查额度时必需；其余厂商可选）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// 过期时间，毫秒时间戳
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<i64>,
    /// 凭证来源：codex_cli / claude_cli / kimi_cli / pi_agent / manual
    pub source: String,
}

/// 检测到的可导入凭证来源
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionSourceInfo {
    /// 目标提供商标识：openai / anthropic / kimi
    pub provider: String,
    /// 来源类型（codex_cli / claude_cli / kimi_cli / pi_agent）
    pub source: String,
    /// 凭证文件路径
    pub path: String,
    /// 凭证里的账号标识（如有）
    pub account_id: Option<String>,
    /// 过期时间（毫秒时间戳，如能解析出）
    pub expires: Option<i64>,
}

/// 前端展示的连接状态
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionStatus {
    pub provider: String,
    /// 显示名（OpenAI / Anthropic / Kimi）
    pub name: String,
    pub connected: bool,
    pub source: Option<String>,
    pub account_id: Option<String>,
    /// 过期时间（毫秒时间戳）
    pub expires: Option<i64>,
    /// 已连接且过期时间已过
    pub expired: bool,
    /// 脱敏后的 token（只显示末尾 4 位）
    pub masked_access: Option<String>,
}

/// 一个额度窗口（如 5 小时 / 7 天）
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaWindow {
    /// 窗口显示名
    pub label: String,
    /// 已用百分比 0-100（未知为 null）
    pub percent: Option<f64>,
    /// 重置时间（ISO 字符串或毫秒时间戳字符串，按厂商原样透传）
    pub resets_at: Option<String>,
}

/// 某家订阅的额度查询结果
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionQuota {
    pub provider: String,
    /// 套餐类型（如 pro / max，厂商有返回才带）
    pub plan: Option<String>,
    pub windows: Vec<QuotaWindow>,
}

// ==================== 提供商元数据 ====================

fn provider_name(provider: &str) -> &'static str {
    match provider {
        "openai" => "OpenAI",
        "anthropic" => "Anthropic",
        "kimi" => "Kimi",
        _ => "未知",
    }
}

fn supported_providers() -> [&'static str; 3] {
    ["openai", "anthropic", "kimi"]
}

/// 各家官方额度查询端点（各家 CLI 自用的内部 API，Pi 生态已验证）
fn usage_endpoint(provider: &str) -> Option<&'static str> {
    match provider {
        "anthropic" => Some("https://api.anthropic.com/api/oauth/usage"),
        "openai" => Some("https://chatgpt.com/backend-api/wham/usage"),
        "kimi" => Some("https://api.kimi.com/coding/v1/usages"),
        _ => None,
    }
}

/// 官方 CLI 刷新凭证的最小操作提示（token 过期时展示给用户）
fn refresh_hint(provider: &str) -> &'static str {
    match provider {
        "openai" => "请运行 codex CLI 任意命令（如 codex --version）完成刷新后重新导入",
        "anthropic" => "请运行 Claude Code 任意命令完成刷新后重新导入",
        "kimi" => "请运行 Kimi Code CLI 任意命令完成刷新后重新导入",
        _ => "请重新登录对应官方 CLI 后重新导入",
    }
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// 某提供商的全部候选凭证来源（路径 + 解析器类型）
fn candidate_sources(provider: &str, home: &Path) -> Vec<(PathBuf, &'static str)> {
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
struct RawCredential {
    access: String,
    account_id: Option<String>,
    expires: Option<i64>,
    /// 来源类型（去掉 pi_agent 的条目后缀）
    source: String,
}

/// Pi auth.json 的严格校验：拒绝 $ 开头或 ! 开头的值，防止 shell 展开/命令注入
fn validate_literal(value: &str) -> Result<String, String> {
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
fn parse_expires_ms(value: &Value) -> Option<i64> {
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

fn json_string(value: Option<&Value>) -> Option<String> {
    value.and_then(|v| v.as_str()).map(|s| s.to_string())
}

/// 解析 codex CLI 的 ~/.codex/auth.json
/// 结构: {"tokens": {"access_token", "refresh_token", "account_id"}, "expires_at": ISO8601 或秒级数字}
fn parse_codex_cli(path: &Path) -> Result<RawCredential, String> {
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
fn parse_claude_cli(path: &Path) -> Result<RawCredential, String> {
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
fn parse_pi_agent(path: &Path, entry_key: &str) -> Result<RawCredential, String> {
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
fn parse_simple_toml(text: &str) -> Vec<(String, Value)> {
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
fn parse_kimi_cli(path: &Path) -> Result<RawCredential, String> {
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

fn parse_source(path: &Path, source_kind: &str) -> Result<RawCredential, String> {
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

// ==================== 密钥链读写 ====================

fn keyring_label(provider: &str) -> String {
    format!("{}{}", KEYRING_PREFIX, provider)
}

// Windows Credential Manager 单条凭据上限 2560 字节（UTF-16 编码后），
// OpenAI 的 access token 就有 ~1750 字符，单条存不下。这里把序列化后的
// 凭证按固定字符数切片，分散存到多个条目中：`<label>__meta` 记分片数，
// `<label>__part0..N` 存内容。读取方只认 __meta，写一半不会产生假状态。
const CHUNK_CHARS: usize = 600;
// 防御性上限：分片清理/读取时最多追到这个序号，防止异常状态下死循环
const MAX_CHUNKS: usize = 64;

fn keyring_get(label: &str) -> Result<Option<String>, String> {
    let entry = KeyringEntry::new(KEYRING_APP, label)
        .map_err(|e| format!("打开系统密钥链失败: {}", e))?;
    match entry.get_password() {
        Ok(text) => Ok(Some(text)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("读取系统密钥链失败: {}", e)),
    }
}

fn keyring_set(label: &str, value: &str) -> Result<(), String> {
    let entry = KeyringEntry::new(KEYRING_APP, label)
        .map_err(|e| format!("打开系统密钥链失败: {}", e))?;
    entry
        .set_password(value)
        .map_err(|e| format!("写入系统密钥链失败: {}", e))
}

fn keyring_delete(label: &str) -> Result<bool, String> {
    let entry = KeyringEntry::new(KEYRING_APP, label)
        .map_err(|e| format!("打开系统密钥链失败: {}", e))?;
    match entry.delete_credential() {
        Ok(()) => Ok(true),
        Err(keyring::Error::NoEntry) => Ok(false),
        Err(e) => Err(format!("删除系统密钥链条目失败: {}", e)),
    }
}

fn load_credential(provider: &str) -> Result<Option<SubscriptionCredential>, String> {
    let label = keyring_label(provider);
    // 没有 __meta 就是没有连接过（旧版单条格式也不再兼容读取）
    let Some(meta_text) = keyring_get(&format!("{}__meta", label))? else {
        return Ok(None);
    };
    let meta: Value = serde_json::from_str(&meta_text)
        .map_err(|e| format!("订阅凭证元数据解析失败: {}", e))?;
    let parts = meta
        .get("parts")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| "订阅凭证元数据缺少 parts 字段".to_string())? as usize;
    if parts == 0 || parts > MAX_CHUNKS {
        return Err("订阅凭证分片数异常".to_string());
    }
    let mut text = String::new();
    for i in 0..parts {
        let chunk = keyring_get(&format!("{}__part{}", label, i))?
            .ok_or_else(|| format!("订阅凭证分片 {} 缺失", i))?;
        text.push_str(&chunk);
    }
    let cred: SubscriptionCredential = serde_json::from_str(&text)
        .map_err(|e| format!("订阅凭证解析失败: {}", e))?;
    Ok(Some(cred))
}

fn save_credential(provider: &str, cred: &SubscriptionCredential) -> Result<(), String> {
    let text = serde_json::to_string(cred).map_err(|e| format!("序列化凭证失败: {}", e))?;
    let label = keyring_label(provider);
    // 按字符切片（不按字节），任何 Unicode 内容都不会被切断
    let chunks: Vec<String> = text
        .chars()
        .collect::<Vec<_>>()
        .chunks(CHUNK_CHARS)
        .map(|c| c.iter().collect::<String>())
        .collect();
    // 先写分片、再写 __meta：读取方只认 __meta，中途失败不会留下可读假状态
    for (i, chunk) in chunks.iter().enumerate() {
        keyring_set(&format!("{}__part{}", label, i), chunk)?;
    }
    keyring_set(
        &format!("{}__meta", label),
        &serde_json::json!({ "v": 1, "parts": chunks.len() }).to_string(),
    )?;
    // 旧数据若分片更多，把多出来的分片清掉
    for i in chunks.len()..MAX_CHUNKS {
        if !keyring_delete(&format!("{}__part{}", label, i))? {
            break;
        }
    }
    Ok(())
}

/// 删除密钥链中的凭证（__meta + 全部分片）
fn delete_credential(provider: &str) -> Result<(), String> {
    let label = keyring_label(provider);
    keyring_delete(&format!("{}__meta", label))?;
    for i in 0..MAX_CHUNKS {
        if !keyring_delete(&format!("{}__part{}", label, i))? {
            break;
        }
    }
    Ok(())
}

fn mask_access(access: &str) -> String {
    if access.len() <= 4 {
        "****".to_string()
    } else {
        format!("…{}", &access[access.len() - 4..])
    }
}

fn build_status(provider: &str, cred: Option<SubscriptionCredential>) -> SubscriptionStatus {
    let now = chrono::Utc::now().timestamp_millis();
    let expired = cred
        .as_ref()
        .and_then(|c| c.expires)
        .map_or(false, |e| e < now);
    SubscriptionStatus {
        provider: provider.to_string(),
        name: provider_name(provider).to_string(),
        connected: cred.is_some(),
        source: cred.as_ref().map(|c| c.source.clone()),
        account_id: cred.as_ref().and_then(|c| c.account_id.clone()),
        expires: cred.as_ref().and_then(|c| c.expires),
        expired,
        masked_access: cred.as_ref().map(|c| mask_access(&c.access)),
    }
}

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

// ==================== 额度响应解析 ====================

/// 把各家不同的 usage 响应归一化成窗口列表
fn parse_quota(provider: &str, json: &Value) -> Result<SubscriptionQuota, String> {
    let mut windows = Vec::new();
    let mut plan = None;

    match provider {
        "anthropic" => {
            // {"five_hour": {"utilization": 0..1, "resets_at": ...}, "seven_day": ..., ...}
            let labels = [
                ("five_hour", "5 小时窗口"),
                ("seven_day", "7 天窗口"),
                ("seven_day_sonnet", "7 天（Sonnet）"),
                ("seven_day_opus", "7 天（Opus）"),
                ("seven_day_coder", "7 天（Coder）"),
                ("primary", "主要窗口"),
            ];
            for (key, label) in labels {
                if let Some(w) = json.get(key).and_then(|v| v.as_object()) {
                    let percent = w
                        .get("utilization")
                        .and_then(|v| v.as_f64())
                        .map(|u| (u * 100.0 * 10.0).round() / 10.0);
                    windows.push(QuotaWindow {
                        label: label.to_string(),
                        percent,
                        resets_at: w
                            .get("resets_at")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string()),
                    });
                }
            }
        }
        "openai" => {
            // {"plan_type": "pro", "rate_limit": {"primary_window": {"used_percent", "limit_window_seconds"}, "secondary_window": ...}}
            plan = json.get("plan_type").and_then(|v| v.as_str()).map(|s| s.to_string());
            if let Some(rate_limit) = json.get("rate_limit").and_then(|v| v.as_object()) {
                for (key, default_label) in
                    [("primary_window", "5 小时窗口"), ("secondary_window", "7 天窗口")]
                {
                    if let Some(w) = rate_limit.get(key).and_then(|v| v.as_object()) {
                        let label = match w.get("limit_window_seconds").and_then(|v| v.as_i64()) {
                            Some(18_000) => "5 小时窗口".to_string(),
                            Some(604_800) => "7 天窗口".to_string(),
                            _ => default_label.to_string(),
                        };
                        windows.push(QuotaWindow {
                            label,
                            percent: w
                                .get("used_percent")
                                .and_then(|v| v.as_f64())
                                .map(|p| (p * 10.0).round() / 10.0),
                            resets_at: w
                                .get("reset_at")
                                .or_else(|| w.get("resets_at"))
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string()),
                        });
                    }
                }
            }
        }
        "kimi" => {
            // plan 相关结构随套餐变化，做防御式解析：凡是含 percent/utilization 的对象都算一个窗口
            for (key, value) in json.as_object().cloned().unwrap_or_default() {
                let Some(w) = value.as_object() else { continue };
                let percent = w
                    .get("percent")
                    .and_then(|v| v.as_f64())
                    .or_else(|| {
                        w.get("utilization")
                            .and_then(|v| v.as_f64())
                            .map(|u| u * 100.0)
                    })
                    .map(|p| (p * 10.0).round() / 10.0);
                if percent.is_none() {
                    continue;
                }
                windows.push(QuotaWindow {
                    label: key.clone(),
                    percent,
                    resets_at: w
                        .get("reset_at")
                        .or_else(|| w.get("resets_at"))
                        .and_then(|v| {
                            v.as_str()
                                .map(|s| s.to_string())
                                .or_else(|| v.as_i64().map(|n| n.to_string()))
                        }),
                });
            }
        }
        _ => {}
    }

    if windows.is_empty() {
        return Err("额度响应中没有可识别的窗口数据".to_string());
    }
    Ok(SubscriptionQuota {
        provider: provider.to_string(),
        plan,
        windows,
    })
}
