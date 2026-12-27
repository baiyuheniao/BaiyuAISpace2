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

// ============ ??? ============
//
// - providers: ???? CLI ????????? / ??????????
// - keychain: ????????????????
// - quota: ????????????
// - commands: ?????? Tauri ??

mod commands;
mod keychain;
mod providers;
mod quota;

pub use commands::*;

use keychain::*;
use providers::*;
use quota::*;
