# DeepSeek API 官方文档

## 官方文档地址

- **API 文档**: https://api-docs.deepseek.com/
- **快速开始**: https://api-docs.deepseek.com/quick-start
- **模型列表**: https://api-docs.deepseek.com/models

## API 端点

```
https://api.deepseek.com/chat/completions
```

代码 `PROVIDER_CONFIGS` 实际用的是 `https://api.deepseek.com/v1/chat/completions`（多了 `/v1`）。据官方文档，`v1` 在 DeepSeek 这里不是真实的版本号、只是为了兼容 OpenAI SDK 保留的路径段，两种写法效果完全一致，纯粹是文档措辞差异，不是代码 bug。

## 认证方式

```http
Authorization: Bearer YOUR_API_KEY
```

## 请求示例

```bash
curl https://api.deepseek.com/chat/completions \
  -H "Authorization: Bearer $DEEPSEEK_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "deepseek-chat",
    "messages": [{"role": "user", "content": "Hello!"}]
  }'
```

## 流式请求

```bash
curl https://api.deepseek.com/chat/completions \
  -H "Authorization: Bearer $DEEPSEEK_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "deepseek-chat",
    "messages": [{"role": "user", "content": "Hello!"}],
    "stream": true
  }'
```

## 图片/视频输入 (Vision)

**DeepSeek 官方 API 目前不支持图片/视频输入**，`deepseek-chat`/`deepseek-reasoner` 都是纯文本模型。代码里如果给 DeepSeek 发带图片的消息，请求会按标准 OpenAI `image_url` 格式发出（走 `build_stream_request_body` 的通用分支），但 DeepSeek 服务端大概率无法识别，不会报格式错误，而是直接忽略图片内容或返回错误 —— 应用层面目前没有针对这种情况做拦截提示。

## 思考模式与思考强度

来源：https://api-docs.deepseek.com/guides/thinking_mode 、https://api-docs.deepseek.com/api/create-chat-completion （2026-12-06 核对）。

- 当前官方模型是 `deepseek-flash`（V4.1-Flash）与 `deepseek-v4-pro`；旧的 `deepseek-chat` / `deepseek-reasoner` 已不在模型列表中。
- `thinking: {"type": "enabled" | "disabled"}` 控制是否思考，默认开启。
- `reasoning_effort` 取 `none | low | high | max`（默认 `high`；`minimal→low`，`medium/xhigh→high`，`none` 等于关闭思考）。
- 带 `tools` 时，历史里的 `reasoning_content` 必须完整回传，否则 400。

代码实现：

- `supports_thinking("deepseek")` 为 true；关闭思考时 `apply_thinking_switch` 对 V4 系（型号含 `v4`/`flash`）发 `thinking.type=disabled`；
- 思考开启且用户选了强度时，`apply_reasoning_effort` 发 `reasoning_effort`，medium 折成 high（官方映射一致）；
- 老的 `deepseek-chat` / `deepseek-reasoner` 收不到新参数，避免 400。

## 结束原因（finish_reason）

`choices[].finish_reason` 现在会被读取；`length` 会提示用户回答被截断。

## 常用模型

- deepseek-chat (DeepSeek-V3)
- deepseek-reasoner (DeepSeek-R1)

## 更新日志

- 2026-07-20: 补充说明代码端点带 `/v1` 与本文档示例的差异（两者等效，非 bug）
- 2026-07-02: 核实确认官方 API 不支持图片/视频输入
- 2026-04-25: 初始文档
