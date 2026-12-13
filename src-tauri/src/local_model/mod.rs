// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 本地模型部署：Ollama 与 LM Studio。
//!
//! - `types`：前后端交换的数据结构
//! - `common`：Ollama HTTP 客户端、URL 拼装、版本解析
//! - `ollama_models`：模型源、模型列表/拉取/删除、在线模型搜索
//! - `ollama_service`：Ollama 安装、下载、服务启停与状态
//! - `lmstudio`：LM Studio 的连接状态、模型加载/卸载

use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter};
use tokio::process::Child;

pub(crate) mod common;
pub(crate) mod lmstudio;
pub(crate) mod ollama_models;
pub(crate) mod ollama_service;
pub(crate) mod types;

pub(crate) use common::*;
pub(crate) use crate::util::{friendly_err, hide_console_window};
pub(crate) use types::*;
pub(crate) use ollama_models::*;
pub(crate) use ollama_service::*;
pub(crate) use lmstudio::*;

pub use types::{DeleteModelRequest, DownloadProgress, LocalModelInfo, ModelSearchResult, ModelSource, OllamaDownloadMirror, OllamaInstallInfo, OllamaInstallProgress, OllamaServiceStatus, PullModelRequest};
pub use ollama_models::{
    delete_local_model, get_model_sources_cmd, get_ollama_version, list_local_models, pull_local_model,
    search_ollama_models,
};
pub use ollama_service::{
    detect_ollama_installation, download_ollama, get_ollama_download_mirrors_cmd, get_ollama_service_status,
    install_ollama, start_ollama_service, stop_ollama_service,
};
pub use lmstudio::{
    check_lmstudio_status, list_lmstudio_models, load_lmstudio_model, pull_lmstudio_model,
    unload_lmstudio_model,
};
