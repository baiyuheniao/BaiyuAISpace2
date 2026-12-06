# Anthropic Claude API 官方文档

## 官方文档地址

- **主文档**: https://platform.claude.com/docs/en/home
- **Messages API**: https://platform.claude.com/docs/en/api/messages
- **模型列表**: https://platform.claude.com/docs/en/about-claude/models

## API 端点

```
https://api.anthropic.com/v1/messages
```

## 认证方式

```http
x-api-key: YOUR_API_KEY
anthropic-version: 2023-06-01
```

## 请求示例

```bash
curl https://api.anthropic.com/v1/messages \
  -H "x-api-key: $ANTHROPIC_API_KEY" \
  -H "anthropic-version: 2023-06-01" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "claude-sonnet-4-20250514",
    "max_tokens": 1024,
    "messages": [{"role": "user", "content": "Hello!"}]
  }'
```

## 流式请求

```bash
curl https://api.anthropic.com/v1/messages \
  -H "x-api-key: $ANTHROPIC_API_KEY" \
  -H "anthropic-version: 2023-06-01" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "claude-sonnet-4-20250514",
    "max_tokens": 1024,
    "messages": [{"role": "user", "content": "Hello!"}],
    "stream": true
  }'
```

## 图片输入格式 (Vision)

图片不用 `image_url`，用独立的 `image` content block，`source` 是对象，`data` 字段是**纯 base64**（不带 `data:...;base64,` 前缀，前缀会被当成非法 base64 导致解析失败）：

```json
{
  "role": "user",
  "content": [
    {"type": "text", "text": "这张图片里有什么？"},
    {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "<BASE64_无前缀>"}}
  ]
}
```

## Prompt Caching (提示缓存)

在 content block 上加 `cache_control: {"type": "ephemeral"}` 即可，不需要额外的 beta 请求头（已转正）。最多 4 个显式缓存断点，`system` 和 `messages` 历史都能用。对多轮对话，最佳实践是把断点放在"最新一条消息之前的最后一条"上，这样每轮只需为新增内容重新计费。默认 5 分钟 TTL，`ttl: "1h"` 可选但按 2 倍基础输入价计费。代码实现见 `src-tauri/src/llm/request.rs` 的 `build_stream_request_body` anthropic 分支。

## 思考（Extended Thinking）与思考块回传（Preserved Thinking）

来源：https://platform.claude.com/docs/en/docs/build-with-claude/thinking、.../preserved-thinking（2026-09-25 核对）。代码实现见 `src-tauri/src/llm/provider.rs` 的 `anthropic_thinking_config` / `src-tauri/src/llm/request.rs` 的 `anthropic_assistant_blocks`。

思考配置随模型代际分两套，不能混用：

- 4.6 及以上（Opus 4.6/4.7/4.8、Fable 5……）：`"thinking": {"type": "adaptive"}`；4.7+ 送 `budget_tokens` 会被 400 拒绝。
- 更早的 Claude 3.x / 4.5：`"thinking": {"type": "enabled", "budget_tokens": N}`，且 `max_tokens` 必须大于 budget。

把模型产出的思考块再发回去（本应用设置里的「回传历史思考内容」）时，规则比想象的严：

1. **块必须完整且未修改：** thinking / redacted_thinking 块要带上 `signature`（还有 `redacted_thinking` 的加密 `data`）原样回传。没签名、签名被篡改、或把块从中间截断都会被 400 拒（`Invalid \`signature\` in \`thinking\` block`）。注意 Fable 5 这类模型 thinking 文本恒为空，推理全在 signature 里——空文本块也必须留住。
2. **同一工具调用轮次内必须回传：** 模型为了等工具结果而暂停时，那段推理还在继续，所以带上 tool_use 回传时必须同时带上它前面的思考块。反过来说，跨轮可以不传（不回传只是模型拿不到上一轮推理，不是错误）。
   - 开了交错思考（interleaved thinking）时，同一个助手消息里会是“思考块、tool_use、思考块、tool_use”的交错结构。要原样回传就得重建这个交错结构；本应用的工具续写请求目前是先所有思考块、再所有 tool_use，所以只回传第一条 tool_use *之前*那一段（把它之后的块挪到前面属于重排，反而是非法），末尾的块直接舍弃——官方允许去掉开头/结尾/全部，只要剩下的是一段连续序列。
3. **流式协议：** `content_block_start`（type=thinking/redacted_thinking）→ 若干 `thinking_delta` + 末尾若干 `signature_delta`（签名是分片到达的，要拼接）→ `content_block_stop`。本应用在 `content_block_stop` 时把整块原始 JSON 发给前端，前端只暂存、回传时原样送回。
4. **前缀约束（Preserved Thinking）：** 一个思考块只在“它之前的内容没变过”时有效，前缀 = 顶层 `system` + `tools` + 它之前的所有 `messages`。前缀变了，该块及其之后的块全部失效，默认行为是整个请求 400。
   - 本应用的 system 提示词每轮可能变（记忆召回注入）、tools 也可能变（按会话激活的 Skill），所以开启回传时显式发 `"thinking": {..., "block_binding": {"prefix_mismatch_behavior": "drop_block"}}`，让前缀漂移退化成“丢掉失效块”，而不是整个请求失败。
   - 该字段属于 beta：必须同时带请求头 `anthropic-beta: thinking-binding-controls-2026-08-01`，不带会被当成未知字段 400（`block_binding: Extra inputs are not permitted`）。
   - 不允许出现“空洞”：保留的块必须是原始序列里连续的一段。删中间某块会让它之后的块也失效；已经被删掉的块不要事后又加回来。
5. **模型绑定：** 每个模型只读自己（以及固定的几个近亲模型）产出的思考块；读不了的块会被静默丢弃，不算错误。切模型时继续把整段历史（含思考块）发过去即可，别在客户端手动剥离。

## Token 用量（流式）

来源：https://platform.claude.com/docs/en/build-with-claude/streaming （2026-12-06 核对）。

- `message_start` 的 `message.usage` 给出输入侧：`input_tokens` + `cache_creation_input_tokens` + `cache_read_input_tokens`（官方定义：输入总量 = 三者之和）。
- `message_delta` 的 `usage.output_tokens` 是**累计输出**（不是增量）。
- 代码在 `parse_usage_event` 里把两帧合并（`merge_usage`：输入相加、输出取最大值），所以界面上的 Claude token 计数现在是真实的；合并口径是「输入含缓存读写」，与 OpenAI 的 `prompt_tokens` 对齐。
- 缓存读写 token 没有再单独展示（`TokenUsage` 只有三个字段），只计入输入总量。

## 工具结果错误标记

`tool_result` block 支持可选的 `is_error: true`，让模型知道这次工具执行失败并据此调整。当前代码只回传 `content`，没有带 `is_error`——工具报错时模型只能从文本内容自行判断。

## 结束原因（stop_reason）

`message.stop_reason`（流式在 `message_delta.delta.stop_reason`）现在会被读取：`max_tokens` / `model_context_window_exceeded` 提示被截断，`refusal` 提示模型拒答，`end_turn` / `stop_sequence` / `tool_use` 视为正常结束。

## 常用模型

（模型名是用户在设置里自由填写的字符串，代码不做硬编码校验，以下仅为 2026-07 时点的当前主力型号，会持续变化）

- claude-fable-5
- claude-opus-4-8
- claude-sonnet-5
- claude-haiku-4-5-20251001

## 更新日志

- 2026-12-06: 补充流式 token 用量帧（message_start / message_delta、缓存读写 token）与 `tool_result.is_error` 缺口
- 2026-09-25: 补充思考（adaptive / enabled 两套配置）与思考块回传（Preserved Thinking）规则：签名、工具轮次内必须回传、交错思考只回传第一段、前缀（system+tools+messages）约束与 `block_binding` beta 头

- 2026-07-20: 更新常用模型列表为当前主力型号（原列表 claude-sonnet/opus-4-20250514 等已是旧代际）
- 2026-07-02: 补充图片输入格式 (data 字段为纯 base64，无 data URI 前缀) 与 Prompt Caching 说明
- 2026-04-25: 初始文档
