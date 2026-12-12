# OpenAI API 官方文档

## 官方文档地址

- **主文档**: https://developers.openai.com/api/docs
- **API 参考**: https://developers.openai.com/api/reference/overview
- **模型列表**: https://developers.openai.com/api/docs/models

## API 端点

```
https://api.openai.com/v1/chat/completions
```

## 认证方式

```http
Authorization: Bearer YOUR_API_KEY
```

## 请求示例

```bash
curl https://api.openai.com/v1/chat/completions \
  -H "Authorization: Bearer $OPENAI_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "gpt-4o",
    "messages": [{"role": "user", "content": "Hello!"}]
  }'
```

## 流式请求

```bash
curl https://api.openai.com/v1/chat/completions \
  -H "Authorization: Bearer $OPENAI_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "gpt-4o",
    "messages": [{"role": "user", "content": "Hello!"}],
    "stream": true
  }'
```

## 图片输入格式 (Vision)

`content` 是数组，图片以 `image_url` 类型传入，`image_url` 是**对象**，`url` 字段既可以是 http(s) 链接，也可以是 base64 data URI：

```json
{
  "role": "user",
  "content": [
    {"type": "text", "text": "这张图片里有什么？"},
    {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,<BASE64>"}}
  ]
}
```

这是本表里其他"OpenAI 兼容"服务商（DeepSeek、SiliconFlow、智谱、阿里云、百度、豆包、Moonshot、MiniMax、Yi 等）默认遵循的基准格式，**唯一已知的例外是 Mistral**（见 [mistral.md](./mistral.md)，`image_url` 直接是字符串，不是对象）。

支持格式通常为 PNG / JPEG / WEBP / GIF（静态帧）。

## 输出长度与推理参数

来源：https://developers.openai.com/api/reference/resources/chat （2026-12-06 核对）。

- **`max_tokens` 已被官方标记 deprecated，并且与 o 系列推理模型不兼容**；统一用 `max_completion_tokens`（它同时覆盖可见输出与推理 token）。代码对 `provider == "openai"` 发 `max_completion_tokens`，其余 OpenAI 兼容服务商仍发 `max_tokens`（见 `providers/mod.rs` 的 `apply_max_tokens`，分流在 `providers/openai.rs`）。
- `reasoning_effort` 取值 `none / minimal / low / medium / high / xhigh / max`，具体支持哪些值取决于模型；代码只对**推理型号**（`o1/o3/o4/gpt-5*/gpt-6*/codex`）下发用户选的 `low/medium/high`，非推理型号（gpt-4o 等）一律不发——发错值会 400。
- **Prompt Caching**：支持的模型默认自动生效，可用 `prompt_cache_key` 提升命中率（替代旧的 `user` 字段）。代码给 OpenAI 发 `prompt_cache_key = 会话 ID`（见 `providers/mod.rs` 的 `apply_prompt_cache_key`），同一会话内缓存路由稳定；其他兼容服务商不发该字段（对未知字段的容忍度参差）。
- 其余服务商的强度差异（见 `providers/mod.rs` 的 `apply_reasoning_effort`）：`azure` 不发 `reasoning_effort`（其 api-version 2024-06-01 还不认识这些参数）；`custom` / `local` / `openclaw` 与推理型号一样按用户选的档位发，思考关掉时改发 `reasoning_effort: "none"`。

## 结束原因（finish_reason）

`choices[].finish_reason` 只在最后一块有值（中间块是 null）。代码会读它（`stream.rs` 的 `parse_stop_reason`），并把 `length` / `content_filter` 等翻译成用户提示（`stop_reason_notice`）；`stop` / `tool_calls` 视为正常结束。

## 流式用量

`stream_options: {"include_usage": true}` 仍然有效：会在 `[DONE]` 之前多送一个 chunk，其中 `usage` 是整次请求的统计。代码对所有 OpenAI 兼容分支默认开启（Mistral 除外）。

## 常用模型

- gpt-5.2, gpt-5.2-pro, gpt-5.2-codex
- gpt-5.1, gpt-5.1-codex, gpt-5.1-codex-mini
- gpt-5, gpt-5-mini, gpt-5-nano
- gpt-4.1, gpt-4.1-mini, gpt-4.1-nano
- gpt-4o, gpt-4o-mini
- o3, o4-mini

## 更新日志

- 2026-12-12: 校正代码位置引用到拆分后的 `llm/providers/`；修正「`custom` 不发 reasoning_effort」的过时说法（自托管系现在会发档位，关思考时发 `none`；不发的是 `azure`）
- 2026-12-06: 补充 `max_completion_tokens`（o 系列/gpt-5 不兼容 max_tokens）、`reasoning_effort`、`prompt_cache_key` 与 `stream_options` 说明
- 2026-07-02: 补充图片输入 (Vision) 格式说明，标注 Mistral 是唯一的格式例外
- 2026-04-25: 初始文档
