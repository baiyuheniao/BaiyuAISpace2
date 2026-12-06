// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

/// 图片附件 (base64 编码, 不含 data URL 前缀)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageAttachment {
    /// 原始 base64 数据 (不含 "data:...;base64," 前缀)
    pub data: String,
    /// MIME 类型, 如 "image/jpeg"
    pub media_type: String,
}

/// 视频附件 (base64 编码, 不含 data URL 前缀, 仅 Gemini provider 支持)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoAttachment {
    pub data: String,
    pub media_type: String,
}

/// 聊天消息结构
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    /// 消息 ID
    pub id: String,
    /// 消息角色 (user/assistant/system)
    pub role: String,
    /// 消息内容
    pub content: String,
    /// 时间戳 (毫秒)
    pub timestamp: i64,
    /// 错误信息 (如果有)
    pub error: Option<String>,
    /// 图片附件 (仅 user 消息有效)
    #[serde(default)]
    pub images: Vec<ImageAttachment>,
    /// 视频附件 (仅 Gemini provider 有效, 其他 provider 忽略)
    #[serde(default)]
    pub videos: Vec<VideoAttachment>,
    /// 思考过程（思考型模型流式返回的 reasoning 增量累积，仅 assistant 消息）。
    /// 默认不入库、只随请求从前端内存传入；开启「回传历史思考内容」后，
    /// 对支持的服务商会在后续请求里把它回传给模型（Preserved Thinking）。
    #[serde(default)]
    pub thinking: Option<String>,
    /// Anthropic 思考块的原文（thinking / redacted_thinking，含 signature），
    /// 顺序与模型返回时一致，回传时逐块原样送回。Anthropic 要求回传的思考块
    /// 「完整且未修改」，缺 signature、被重排、或被中间截断都会被判为非法；
    /// 所以这里存的是原始 JSON 而不是从 `thinking` 文本重新拼出来的块。
    /// 同上：仅内存态，重启后历史消息没有它，于是整段不回传——这是 Anthropic
    /// 明确允许的（可以整段省略历史思考块，只是模型拿不到之前的推理）。
    #[serde(default)]
    pub thinking_blocks: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    pub token_usage: Option<TokenUsage>,
    /// 本条助手回复触发的工具调用记录（前端 `ToolCallInfo[]` 的 JSON）。后端
    /// 不解析其内部结构，只负责原样落库、原样返回，这样界面展示字段以后增减
    /// 都不用改后端。用户消息和历史上的旧消息没有这个字段。
    #[serde(default)]
    pub tool_calls: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
}

/// 聊天会话结构
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatSession {
    /// 会话 ID
    pub id: String,
    /// 会话标题
    pub title: String,
    /// 消息列表
    pub messages: Vec<ChatMessage>,
    /// 创建时间戳
    pub created_at: i64,
    /// 最后更新时间戳
    pub updated_at: i64,
    /// LLM 提供商
    pub provider: String,
    /// 模型名称
    pub model: String,
    /// API 配置 ID
    pub api_config_id: String,
    #[serde(default)]
    pub working_directory: Option<String>,
    #[serde(default)]
    pub file_access_mode: String,
}

/// 发送消息请求结构
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendMessageRequest {
    /// 会话 ID
    pub session_id: String,
    /// 消息历史
    pub messages: Vec<ChatMessage>,
    /// LLM 提供商
    pub provider: String,
    /// 模型名称
    pub model: String,
    /// API 密钥。必须有 default：settings 持久化时会把 apiKey 字段剥掉（密钥
    /// 只进系统 keyring），重启后本地 provider 的配置在 keyring 里没有条目可
    /// 回填，前端会发出不带 apiKey 的请求——没有 default 时 serde 直接以
    /// "missing field `apiKey`" 拒收整个请求，本地模型重启后就全用不了。
    /// 空串对本地 provider 本来就是合法值（不鉴权），对其他 provider 则会
    /// 走 get_api_key 的 keyring 兜底查找。
    /// 仅传递配置 ID；明文密钥只由 Rust 从系统 keyring 读取。
    #[serde(default)]
    pub api_config_id: String,
    /// API 基础 URL
    pub base_url: String,
    /// 是否启用 MCP
    pub enable_mcp: bool,
    /// 手动激活的 Skill ID 列表
    #[serde(default)]
    pub active_skill_ids: Vec<String>,
    /// 是否允许模型自主判断调用其它已启用的 Skill
    #[serde(default)]
    pub enable_skill_autonomy: bool,
    /// 是否启用思考模式 (Extended Thinking)
    #[serde(default)]
    pub enable_thinking: bool,
    /// 是否把历史 assistant 消息的思考内容回传给模型（设置页开关，默认关）。
    /// 只对官方支持思考回传的服务商生效（见 supports_thinking_passthrough）。
    #[serde(default)]
    pub include_thinking_history: bool,
    /// 思考强度（"low" / "medium" / "high"）。None = 不指定，沿用服务商默认档位。
    /// 只有各家官方文档明确提供强度字段的服务商才会用到它（见 apply_reasoning_effort）。
    #[serde(default)]
    pub thinking_effort: Option<String>,
    /// 最大输出 token 数（None 时使用默认值: 普通模式 4096, 思考模式 16000）
    #[serde(default)]
    pub max_tokens: Option<u32>,
    /// 遇到限流/过载类错误时的自动重试次数（None 时用 DEFAULT_LLM_RETRY_COUNT）
    #[serde(default)]
    pub retry_count: Option<u32>,
    /// 每次重试之间的等待秒数（None 时用 DEFAULT_LLM_RETRY_INTERVAL_SECS）
    #[serde(default)]
    pub retry_interval_secs: Option<u32>,
    /// 普通 Chat 每次回答允许连续调用工具的最大轮数。前端设置缺失或异常时后端仍兜底。
    #[serde(default)]
    pub max_tool_rounds: Option<u32>,
    /// 当前会话的文件授权由会话配置持久化；请求携带副本用于本轮工具调用。
    #[serde(default)]
    pub working_directory: Option<String>,
    #[serde(default)]
    pub file_access_mode: String,
    #[serde(default)]
    pub terminal_shell: String,
}

/// 手动压缩上下文的请求。它不携带明文密钥，仍由 Rust 通过配置 ID 从 keyring 读取。
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactChatContextRequest {
    pub session_id: String,
    pub messages: Vec<ChatMessage>,
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub api_config_id: String,
    pub base_url: String,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    /// 用户可选的压缩重点，例如“保留认证改动和当前报错”。
    #[serde(default)]
    pub focus: String,
}

/// 前端只需要知道摘要和从哪条消息开始仍保留原文；完整聊天记录从不删除。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactChatContextResult {
    pub summary: String,
    pub preserve_from_timestamp: i64,
}

/// 数据库中的“活动上下文”快照；原消息仍保留在 messages 表内供查看和导出。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextCompaction {
    pub summary: String,
    pub preserve_from_timestamp: i64,
    pub created_at: i64,
}

/// 工具调用状态事件结构（前端据此展示"正在调用工具/工具调用结果"）
#[derive(Clone, Serialize)]
pub struct ToolCallEvent {
    /// 会话 ID
    pub session_id: String,
    /// 消息 ID
    pub message_id: String,
    /// 工具调用 ID（同一次调用的 calling/done 事件用它配对）
    pub call_id: String,
    /// 工具名称
    pub tool_name: String,
    /// 调用参数（JSON 字符串）
    pub arguments: String,
    /// 状态："calling" | "done" | "error"
    pub status: String,
    /// 调用结果（仅 done/error 状态携带，JSON 字符串）
    #[serde(default)]
    pub result: Option<String>,
}

/// 流式响应事件结构
#[derive(Clone, Serialize)]
pub struct StreamChunk {
    /// 会话 ID
    pub session_id: String,
    /// 消息 ID
    pub message_id: String,
    /// 增量内容
    pub content: String,
    /// 是否为思考过程增量。思考型模型（DeepSeek R1 系、Ollama 上的 qwen3.5
    /// 等）会把思考内容放在 reasoning_content/reasoning 字段流式返回，前端
    /// 据此把这部分归到"思考过程"折叠区，而不是混进正文。
    pub is_thinking: bool,
    /// 是否完成
    pub done: bool,
    /// 一个已经收齐的 Anthropic 思考块原文（thinking / redacted_thinking，含
    /// signature），在 content_block_stop 时整块发出。`content` 里是该块的思考
    /// 文本增量（用于展示），这里带的是可以原样回传给 Anthropic 的完整块——
    /// 两者缺一不可：Anthropic 要求回传的思考块完整未修改，光有文本没有
    /// signature 会被判为非法块。非 Anthropic 服务商恒为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_block: Option<serde_json::Value>,
    /// 本轮结束原因（`finish_reason` / `stop_reason` / `finishReason` 原文），
    /// 只在终止块上携带。前端据此判断回复是否被截断或拦截。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsageEvent {
    pub session_id: String,
    pub message_id: String,
    pub usage: TokenUsage,
}

// 每个正在进行的流对应一个取消令牌，以 session_id 为键，
// 这样 `cancel_stream` 就能通知 `stream_message` 的读取循环提前停止。

#[allow(dead_code)]
#[derive(Error, Debug)]
pub enum LLMError {
    /// HTTP 请求错误
    #[error("HTTP request failed: {0}")]
    RequestError(#[from] reqwest::Error),
    /// API 返回错误
    #[error("API error: {0}")]
    ApiError(String),
    /// 无效的提供商
    #[error("Invalid provider: {0}")]
    InvalidProvider(String),
    /// 缺少 API 密钥
    #[error("Missing API key")]
    MissingApiKey,
    /// 流式响应错误
    #[error("Stream error: {0}")]
    StreamError(String),
    /// 一次非流式往返（包括全部重试和响应体读取）超过总预算
    #[error("LLM 请求总时长超过限制（{0}）")]
    TotalTimeout(String),
}

impl Serialize for LLMError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::ser::Serializer,
    {
        serializer.serialize_str(self.to_string().as_ref())
    }
}
