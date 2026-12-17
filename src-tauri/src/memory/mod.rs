// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//! 场景无关的分层记忆。原始聊天仍由原数据库保存；这里仅存脱敏副本、提炼和审计。

use crate::mcp::MCPTool;
use crate::llm;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::Path,
    sync::{
        atomic::{AtomicI64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
};
use tauri::{AppHandle, Manager};

#[derive(Clone, Serialize, Deserialize, Default)]
pub struct ModelConfig {
    pub provider: String,
    pub model: String,
    pub api_config_id: String,
    pub base_url: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub enabled: bool,
    pub capture: bool,
    pub inject: bool,
    pub auto_compact: bool,
    pub context_tokens: usize,
    pub injection_tokens: usize,
    pub stale_days: i64,
    pub dreaming: bool,
    pub embedding: Option<ModelConfig>,
    pub dream_model: Option<ModelConfig>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            capture: true,
            inject: true,
            auto_compact: true,
            context_tokens: 1024000,
            injection_tokens: 2000,
            stale_days: 7,
            dreaming: false,
            embedding: None,
            dream_model: None,
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub scope: String,
    pub owner: String,
    pub kind: String,
    pub content: String,
    pub source: String,
    pub updated_at: i64,
    pub confirmed: bool,
}
#[derive(Clone, Serialize)]
pub struct Hit {
    #[serde(flatten)]
    pub entry: Entry,
    pub score: f64,
    pub stale: bool,
}

/// 作用域来自宿主会话/Agent，工具参数不能指定其他场景的 owner。
#[derive(Clone)]
pub struct Context {
    pub session: String,
    pub workspace: String,
}
impl Context {
    pub fn chat(session: &str, directory: Option<&str>) -> Self {
        let workspace = directory
            .and_then(|p| Path::new(p).canonicalize().ok())
            .map(|p| {
                let mut name = p.to_string_lossy().to_string();
                if cfg!(windows) {
                    name = name.to_lowercase();
                }
                format!("directory:{:x}", Sha256::digest(name.as_bytes()))
            })
            .unwrap_or_else(|| format!("chat:{session}"));
        Self {
            session: format!("chat:{session}"),
            workspace,
        }
    }
    pub fn agent(workspace: &str, agent: &str) -> Self {
        Self {
            session: format!("agent:{agent}"),
            workspace: format!("workspace:{workspace}"),
        }
    }
    fn owner(&self, scope: &str) -> Result<&str, String> {
        match scope {
            "user" => Ok("global"),
            "workspace" => Ok(&self.workspace),
            "session" => Ok(&self.session),
            _ => Err("记忆范围必须是 user、workspace 或 session".into()),
        }
    }
    fn permits(&self, e: &Entry) -> bool {
        self.owner(&e.scope).map(|o| o == e.owner).unwrap_or(false)
    }
}

pub struct MemoryState {
    db: Mutex<Connection>,
    pub active: Arc<AtomicUsize>,
    pub last_activity: Arc<AtomicI64>,
    dream_cancel: Mutex<Option<tokio_util::sync::CancellationToken>>,
}
pub struct Activity {
    active: Arc<AtomicUsize>,
    last: Arc<AtomicI64>,
}
impl Drop for Activity {
    fn drop(&mut self) {
        self.last.store(now(), Ordering::Relaxed);
        self.active.fetch_sub(1, Ordering::Relaxed);
    }
}
fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
pub fn estimate_tokens(s: &str) -> usize {
    s.chars()
        .map(|c| if c.is_ascii() { 1 } else { 4 })
        .sum::<usize>()
        .div_ceil(4)
}
fn cap(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// 宁可漏记含敏感字段的一行，也不把其值写进记忆/向量/审计或后台请求。
/// 这是常见凭据过滤器，不宣称能够识别所有个人信息。
pub fn redact(text: &str) -> String {
    if text.contains("PRIVATE KEY-----") {
        return "[已移除私钥内容]".into();
    }
    text.lines()
        .map(|line| {
            let lower = line.to_lowercase();
            if [
                "api_key",
                "apikey",
                "api-key",
                "password",
                "passwd",
                "secret",
                "access_token",
                "refresh_token",
                "authorization",
                "bearer ",
                "密码",
                "密钥",
                "口令",
                "sk-",
                "ghp_",
                "github_pat_",
            ]
            .iter()
            .any(|key| lower.contains(key))
            {
                "[已移除可能包含凭据的行]".to_string()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ============ 子模块 ============
//
// - store: MemoryState 的存储实现
// - retrieval: 中文分词 + BM25 + 向量检索
// - prompt: 检索结果拼进系统提示
// - tools: 暴露给模型的记忆工具
// - commands: Tauri 命令与后台整理

mod commands;
mod prompt;
mod retrieval;
mod store;
mod tools;

#[cfg(test)]
mod tests;

pub use commands::*;
pub use prompt::*;
pub use retrieval::*;
pub use tools::*;
