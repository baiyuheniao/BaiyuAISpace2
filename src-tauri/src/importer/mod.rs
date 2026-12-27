/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! 外部 Agent 配置迁移。
//!
//! 本模块会在用户主动点击“自动发现”后，仅读取常见 Agent 配置目录中的已知文件；也
//! 支持读取用户在文件选择器中明确选中的路径。MCP 凭证、环境变量值和请求头绝不
//! 导入；所有导入的 MCP 默认禁用，必须由用户检查后再启用。

use crate::mcp::{MCPServer, MCPServerType};
use crate::skills::{skill_resources_dir, Skill};
use crate::db::DbState;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use tauri::AppHandle;
use thiserror::Error;
use uuid::Uuid;

const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
const MAX_SKILL_RESOURCES: usize = 64;
const MAX_SKILL_RESOURCE_BYTES: u64 = 10 * 1024 * 1024;
const MAX_RULE_FILES: usize = 100;
const MAX_RULE_SCAN_DEPTH: usize = 8;
const MAX_DISCOVERED_SOURCES: usize = 100;
const MAX_SKILL_SCAN_DEPTH: usize = 3;

#[derive(Error, Debug)]
pub enum ImportError {
    #[error("无法读取所选文件：{0}")]
    Read(String),
    #[error("配置格式无法识别：{0}")]
    Parse(String),
    #[error("导入内容无效：{0}")]
    Invalid(String),
    #[error("保存导入内容失败：{0}")]
    Save(String),
}

impl Serialize for ImportError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedMcpPreview {
    pub name: String,
    pub server_type: String,
    pub command: String,
    pub args: Vec<String>,
    pub url: Option<String>,
    pub environment_variable_names: Vec<String>,
    pub credential_field_names: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedSkillPreview {
    pub name: String,
    pub description: String,
    pub resource_file_names: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentImportPreview {
    pub source_path: String,
    pub source_kind: String,
    pub mcp_servers: Vec<ImportedMcpPreview>,
    pub skill: Option<ImportedSkillPreview>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub imported_names: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRuleFile {
    pub path: String,
    pub filename: String,
    pub content: String,
}

/// 自动发现只返回来源的路径和种类，不会把配置内容发送到前端。
/// 用户仍需先预览并明确确认，才会写入本应用数据库。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedImportSource {
    pub path: String,
    pub source_kind: String,
    pub import_kind: String,
    pub label: String,
}

trait Pipe: Sized {
    fn pipe<T>(self, f: impl FnOnce(Self) -> T) -> T {
        f(self)
    }
}
impl<T> Pipe for T {}

// ============ 子模块 ============
//
// - mcp_config: MCP 配置解析（JSON / TOML）
// - skill_parse: SKILL.md frontmatter 与资源文件
// - discovery: 本机常见 Agent 配置的自动发现
// - commands: 对前端暴露的 Tauri 命令

mod commands;
mod discovery;
mod mcp_config;
mod skill_parse;

pub use commands::*;

use discovery::*;
use mcp_config::*;
use skill_parse::*;

#[cfg(test)]
mod tests;
