// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

/// MCP 错误类型
#[derive(Error, Debug)]
pub enum MCPError {
    /// 服务器未找到
    #[error("找不到 MCP 服务器 \"{0}\"，请检查是否已在设置中配置")]
    ServerNotFound(String),
    /// 启动服务器失败
    #[error("启动 MCP 服务器失败：{0}")]
    LaunchError(String),
    /// 通信错误
    #[error("与 MCP 服务器通信失败：{0}")]
    CommunicationError(String),
    /// 配置无效
    #[error("MCP 服务器配置有误：{0}")]
    InvalidConfig(String),
    /// JSON 解析错误
    #[error("解析 MCP 服务器返回的数据失败，请确认服务器版本是否兼容")]
    JsonError(#[from] serde_json::Error),
    /// HTTP 请求错误
    #[error("连接 MCP 服务器失败，请检查网络连接和服务器地址")]
    ReqwestError(#[from] reqwest::Error),
}

/// 实现 Serialize trait 用于 Tauri 命令返回
impl Serialize for MCPError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::ser::Serializer,
    {
        serializer.serialize_str(self.to_string().as_ref())
    }
}

/// MCP 服务器配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MCPServer {
    /// 服务器 ID
    pub id: String,
    /// 服务器名称
    pub name: String,
    /// 服务器描述
    pub description: String,
    /// 服务器类型 (stdio/SSE/HTTP)
    pub server_type: MCPServerType,
    /// 启动命令 (stdio 类型使用)
    pub command: String,
    /// 命令行参数
    pub args: Vec<String>,
    /// 环境变量
    pub env: HashMap<String, String>,
    /// 端口号 (SSE/HTTP 类型使用)
    pub port: Option<u16>,
    /// 服务器 URL (HTTP 类型使用)
    pub url: Option<String>,
    /// API 密钥 (可选)
    pub api_key: Option<String>,
    /// 是否启用
    pub enabled: bool,
    /// 创建时间戳
    pub created_at: i64,
    /// 更新时间戳
    pub updated_at: i64,
}

/// MCP 服务器类型枚举
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum MCPServerType {
    /// 标准输入输出 (本地进程)
    #[serde(rename = "stdio")]
    Stdio,
    /// 服务器发送事件
    #[serde(rename = "sse")]
    SSE,
    /// HTTP API
    #[serde(rename = "http")]
    HTTP,
}

/// MCP 工具定义
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MCPTool {
    /// 所属服务器 ID
    pub server_id: String,
    /// 服务器名称
    pub server_name: String,
    /// 工具名称
    pub name: String,
    /// 工具描述
    pub description: String,
    /// 输入参数 JSON Schema
    pub input_schema: serde_json::Value,
}

/// MCP 工具调用请求
#[allow(dead_code)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MCPToolCall {
    pub server_id: String,
    pub tool_name: String,
    pub input: serde_json::Value,
}

/// MCP 工具调用结果
#[allow(dead_code)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MCPToolResult {
    pub tool_name: String,
    pub result: serde_json::Value,
    pub error: Option<String>,
}

/// MCP tools/call 方法对应的 JSON-RPC 2.0 请求
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolCallRequest {
    pub jsonrpc: String,
    pub method: String,
    pub params: ToolCallParams,
    pub id: String,
}

/// tools/call 方法的参数
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ToolCallParams {
    pub name: String,
    pub arguments: serde_json::Value,
}

/// JSON-RPC 2.0 响应
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct JsonRpcResponse {
    pub jsonrpc: Option<String>,
    pub result: Option<serde_json::Value>,
    pub error: Option<JsonRpcErrorData>,
    pub id: Option<String>,
}

/// JSON-RPC 2.0 错误结构
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct JsonRpcErrorData {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

// Tauri 命令

/// 连接测试的结果 -- 除了成功/失败标志外，还带上真正的失败原因（比如"需要
/// 先安装 uv..."），而不是简化成一个裸的布尔值，让用户自己去翻日志文件找原因。
#[derive(Debug, Clone, Serialize)]
pub struct MCPConnectionTestResult {
    pub success: bool,
    pub error: Option<String>,
}

impl std::fmt::Display for MCPServerType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MCPServerType::Stdio => write!(f, "stdio"),
            MCPServerType::SSE => write!(f, "sse"),
            MCPServerType::HTTP => write!(f, "http"),
        }
    }
}
