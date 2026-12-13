// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

/// Ollama 提供的本地可用模型信息
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalModelInfo {
    pub name: String,
    /// 模型显示名称（如 "llama3:latest"）
    pub model: String,
    /// 修改时间戳
    pub modified_at: String,
    /// 模型大小（字节）
    pub size: u64,
    /// 模型摘要哈希
    pub digest: String,
    /// 模型详情（family、参数量、量化等级）
    pub details: Option<ModelDetails>,
}

/// 模型详细信息
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDetails {
    pub parent_model: Option<String>,
    pub format: Option<String>,
    pub family: Option<String>,
    pub families: Option<Vec<String>>,
    pub parameter_size: Option<String>,
    pub quantization_level: Option<String>,
}

/// Ollama 列出模型接口的响应
#[derive(Debug, Deserialize)]
pub(crate) struct OllamaListResponse {
    pub models: Vec<OllamaModelEntry>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct OllamaModelEntry {
    pub name: String,
    pub model: String,
    pub modified_at: String,
    pub size: u64,
    pub digest: String,
    pub details: Option<ModelDetails>,
}

/// 模型源配置
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSource {
    /// 模型源的唯一标识
    pub id: String,
    /// 显示名称
    pub name: String,
    /// 模型仓库的 base URL
    pub base_url: String,
    /// 描述
    pub description: String,
}

/// 下发给前端的下载进度事件
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadProgress {
    pub model_name: String,
    pub status: String,
    pub digest: String,
    pub total: Option<u64>,
    pub completed: Option<u64>,
}

/// 拉取模型请求的参数
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullModelRequest {
    /// 模型名称（如 "llama3:latest" 或 "huggingface/user/model:tag"）
    pub model_name: String,
    /// 从哪个源拉取（可选，不填则用已配置的默认源）
    pub source_id: Option<String>,
    /// 是否使用非安全连接
    pub insecure: Option<bool>,
}

/// 删除请求的参数
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteModelRequest {
    /// 要删除的模型名称
    pub model_name: String,
}

/// 本地模型服务的配置
#[allow(dead_code)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalModelConfig {
    /// Ollama 服务的 base URL
    pub ollama_base_url: String,
    /// 默认模型源 ID
    pub default_source_id: String,
}

/// Ollama 安装检测结果
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OllamaInstallInfo {
    /// 系统上是否已安装 Ollama
    pub installed: bool,
    /// Ollama 可执行文件路径（如果找到）
    pub install_path: Option<String>,
    /// Ollama 版本（如果能检测到）
    pub version: Option<String>,
}

/// Ollama 服务状态
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OllamaServiceStatus {
    /// Ollama 服务当前是否在运行
    pub running: bool,
    /// 该服务是否是本应用启动的
    pub managed_by_app: bool,
}

/// 来自 Ollama 库的模型搜索结果
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSearchResult {
    /// 模型名称（如 "llama3.2"）
    pub name: String,
    /// 展示用的描述
    pub description: String,
    /// 可用标签（如 ["1b", "3b", "7b", "70b"]）
    pub tags: Vec<String>,
    /// 模型体积信息字符串
    pub size_info: String,
}

/// Ollama 安装包下载进度事件
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OllamaInstallProgress {
    /// 当前阶段："downloading" | "installing" | "completed" | "error"
    pub stage: String,
    /// 下载进度百分比 (0-100)
    pub progress_percent: u64,
    /// 已下载字节数
    pub downloaded_bytes: u64,
    /// 总字节数（如果已知）
    pub total_bytes: Option<u64>,
    /// 状态消息
    pub message: String,
}

/// Ollama 下载镜像源
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OllamaDownloadMirror {
    pub id: String,
    pub name: String,
    pub url: String,
    pub description: String,
}
