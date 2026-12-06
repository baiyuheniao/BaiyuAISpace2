# Google Gemini API 官方文档

## 官方文档地址

- **主文档**: https://ai.google.dev/gemini-api/docs
- **快速开始**: https://ai.google.dev/gemini-api/docs/quickstart
- **API 参考**: https://ai.google.dev/api
- **模型列表**: https://ai.google.dev/models/gemini

## API 端点

```
https://generativelanguage.googleapis.com/v1beta/models/{model}:streamGenerateContent
```

## 认证方式

```http
x-goog-api-key: YOUR_API_KEY
```

## 请求示例

```bash
curl "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.0-flash:generateContent?key=$GOOGLE_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "contents": [{
      "parts": [{"text": "Hello!"}]
    }]
  }'
```

## 流式请求

```bash
curl "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.0-flash:streamGenerateContent?alt=sse&key=$GOOGLE_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "contents": [{
      "parts": [{"text": "Hello!"}]
    }],
    "generationConfig": {
      "maxOutputTokens": 1024
    }
  }'
```

## 图片/视频输入格式 (Vision)

图片和视频用同一种 `inline_data` part，`mime_type` + 纯 base64（不带 data URI 前缀）：

```json
{
  "contents": [{
    "role": "user",
    "parts": [
      {"text": "这段内容里有什么？"},
      {"inline_data": {"mime_type": "image/jpeg", "data": "<BASE64_无前缀>"}},
      {"inline_data": {"mime_type": "video/mp4", "data": "<BASE64_无前缀>"}}
    ]
  }]
}
```

Gemini 是本表里目前唯一同时支持图片和视频输入的服务商（代码里 `ChatMessage.videos` 字段目前也只有 google 分支会消费；其余 provider 会忽略视频附件，详见 `src-tauri/src/llm/types.rs` 顶部的字段注释）。

## Context Caching (上下文缓存)

Gemini 2.5+ 模型的**隐式缓存 (implicit caching)** 是服务端默认自动开启的，重复的历史前缀会自动打 9 折左右，**不需要客户端做任何代码改动**。显式缓存 (`cachedContent` 字段) 需要额外调用独立的缓存管理 API 创建/维护缓存对象，且门槛是 32768 tokens 起，对常规聊天历史场景用不上，目前没有适配，也没有必要适配。

## 思考（Thinking）

来源：https://ai.google.dev/gemini-api/docs/thinking 、`v1beta` Discovery 文档（2026-12-06 核对）。

- **Gemini 2.5 及更早**：`generationConfig.thinkingConfig.thinkingBudget`（整数 token 预算）。
- **Gemini 3 及之后（含 4.x）**：`generationConfig.thinkingConfig.thinkingLevel`，REST 里是大写枚举 `MINIMAL / LOW / MEDIUM / HIGH / XHIGH`。官方明确写明「把 `thinkingLevel` 发给更早的模型会直接报错」，所以这两套配置**不能混发**，必须按模型代际分流。
- `thinkingConfig.includeThoughts: true` 才会把思考摘要作为 `{"text": ..., "thought": true}` 的 part 返回；不打开就只能看到最终答案。
- 代码实现见 `src-tauri/src/llm/provider.rs` 的 `google_thinking_config`：模型名含 `gemini-3` / `gemini-4` 用 `thinkingLevel`，其余用 `thinkingBudget`，两套都带 `includeThoughts`；流式解析把 `thought: true` 的 part 当思考转发，不混进正文。
- 用户选「思考强度」时：3+/4 映射到 `thinkingLevel` 的 `LOW/MEDIUM/HIGH`；2.5 及更早映射到 `thinkingBudget` 的 2048 / 8192 / 24576（未选则沿用 HIGH / 8000，保持旧行为）。

## 结束原因（finishReason）

`candidates[].finishReason` 现在会被读取（流式每次 chunk 都可能带）。`MAX_TOKENS` / `CONTINUATION` 会提示回答被截断，`SAFETY` / `RECITATION` / `BLOCKLIST` / `PROHIBITED_CONTENT` / `SPII` 等会提示被安全策略拦截。

⚠️ **尚未适配**：Gemini 3 的函数调用会带 `thoughtSignature`，续写/多轮工具调用时需要原样回传（漏了会得到 `MISSING_THOUGHT_SIGNATURE`）。当前代码在解析流式工具调用时丢弃了该字段，Gemini 3 上的多轮工具调用可能因此被拒。

## Token 用量

流式响应每个 chunk 都可能带 `usageMetadata`（累计值），最后一块是总量：

- `promptTokenCount`（输入）、`candidatesTokenCount`（输出）、`totalTokenCount`（总量）
- 另有 `thoughtsTokenCount`（思考 token，计入 total）、`cachedContentTokenCount`

代码在 `parse_usage_event` 里读取这三个字段；`usageMetadata` 常常和最后一段正文同帧，所以用量解析走旁路，不能抢占内容解析。

## 字段命名

Gemini 的 REST 接口是 protobuf JSON，**同时接受 camelCase（`inlineData` / `mimeType`）和原始 snake_case（`inline_data` / `mime_type`）**。代码沿用 snake_case（历史上验证过可用），两种写法都合法。

## 常用模型

（模型名是用户自由填写的字符串，代码不做硬编码校验，以下为 2026-07 时点的当前情况，会持续变化）

- gemini-3.1-pro（当前旗舰）
- gemini-2.5-pro（GA 稳定版，官方计划支持到 2026-10-16）
- gemini-2.0 系列已下线，不要再作为默认推荐

## 更新日志

- 2026-12-06: 补充思考配置（2.5 用 thinkingBudget、3/4 用 thinkingLevel，不能混发）、includeThoughts 与 `thought: true` part、usageMetadata 字段；记录 Gemini 3 的 thoughtSignature 尚未适配
- 2026-07-20: 更新常用模型列表，标注 2.0 系列已下线、2.5 GA 支持截止日期
- 2026-07-02: 补充图片/视频输入格式，以及 Context Caching (隐式缓存自动生效，无需适配) 说明
- 2026-04-25: 初始文档
