# 字节豆包 API 官方文档

## 官方文档地址

- **主文档**: https://www.volcengine.com/docs/82379
- **API 参考**: https://docs.volcengine.com/docs/82379/1399008

## API 端点 (火山引擎)

```
https://ark.cn-beijing.volces.com/api/v3/chat/completions
```

## 认证方式

```http
Authorization: Bearer YOUR_API_KEY
```

## 请求示例

```bash
curl https://ark.cn-beijing.volces.com/api/v3/chat/completions \
  -H "Authorization: Bearer $DOUBAO_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "doubao-pro-v1",
    "messages": [{"role": "user", "content": "Hello!"}]
  }'
```

## 流式请求

```bash
curl https://ark.cn-beijing.volces.com/api/v3/chat/completions \
  -H "Authorization: Bearer $DOUBAO_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "doubao-pro-v1",
    "messages": [{"role": "user", "content": "Hello!"}],
    "stream": true
  }'
```

## 图片输入格式 (Vision, 豆包多模态系列)

标准 OpenAI 兼容格式，`image_url` 是对象，`url` 支持 http(s)/tos/s3 链接或 base64 data URI：

```json
{"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,<BASE64>"}}
```

需要用支持视觉的豆包模型（模型名通常带"vision"或走多模态专用 endpoint/模型 ID）。

## 思考模式（深度思考）

来源：https://docs.volcengine.com/docs/ark/deep-thinking （2026-12-06 核对）。

- Chat API 用 **`"thinking": {"type": "enabled" | "disabled"}`** 控制深度思考。本项目列表里的 doubao-seed / deepseek-v4 等模型默认 `enabled`，可 `disabled` 关闭（个别 GLM 模型只能保持开启）。
- 输出上限推荐用 **`max_completion_tokens`**（`max_tokens` 逐步被取代）；代码目前仍发 `max_tokens`（方舟两者都接受，暂未切换）。
- 也支持顶层 **`reasoning_effort`**：`none / minimal / low / medium / high / xhigh / max`，默认值与映射按型号不同（如 doubao-seed-2-1-pro 默认 `high`，`minimal` 等于不思考）。代码在思考开启且用户选了强度时发 `low/medium/high` 原值。
- 多轮对话要**保留历史 assistant 消息的 `reasoning_content`**，由模型自行判断是否纳入推理输入。代码已把 doubao 加入 `supports_thinking_passthrough`。
- 思考内容在 `reasoning_content` 返回；流式增量在 `delta.reasoning_content`。

代码实现：`supports_thinking("doubao")` 为 true；关闭时 `apply_thinking_switch` 发 `{"thinking": {"type": "disabled"}}`，打开时不发参数（用默认档位）。

## 常用模型

- doubao-pro-v1
- doubao-lite-v1

## 注意事项

- 需要在火山引擎方舟平台创建应用
- 需要获取 API Key

## 更新日志

- 2026-12-06: 补充深度思考开关（thinking.type）、`max_completion_tokens`、历史 reasoning_content 保留要求，以及代码分支说明
- 2026-07-02: 补充图片输入格式说明
- 2026-04-25: 初始文档
