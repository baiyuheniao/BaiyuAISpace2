# 阿里云通义千问 API 官方文档

## 官方文档地址

- **主文档**: https://help.aliyun.com/zh/model-studio/
- **Qwen API**: https://help.aliyun.com/zh/model-studio/developer-reference/completions
- **OpenAI 兼容接口**: https://help.aliyun.com/zh/model-studio/qwen-api-reference

## API 端点 (OpenAI 兼容模式)

```
https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions
```

## 认证方式

```http
Authorization: Bearer YOUR_API_KEY
```

## 请求示例

```bash
curl https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions \
  -H "Authorization: Bearer $DASHSCOPE_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "qwen-plus",
    "messages": [{"role": "user", "content": "Hello!"}]
  }'
```

## 流式请求

```bash
curl https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions \
  -H "Authorization: Bearer $DASHSCOPE_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "qwen-plus",
    "messages": [{"role": "user", "content": "Hello!"}],
    "stream": true
  }'
```

## 图片输入格式 (Vision, Qwen-VL 系列)

标准 OpenAI 兼容格式，`image_url` 是对象，支持 http(s) 链接或 base64 data URI：

```json
{"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,<BASE64>"}}
```

视觉模型需要用专门的 VL 系列模型名（如 `qwen3-vl-plus`、`qwen-vl-max`、`qwen2.5-vl-72b-instruct`），普通 `qwen-plus`/`qwen-turbo` 不支持图片输入。

## 思考模式（深度思考）

来源：https://help.aliyun.com/zh/model-studio/deep-thinking （2026-12-06 核对）。

- Qwen3.5 / 3.6 / 3.7 / 3.8 / 4 系列默认**开启**思考，属于「混合思考模式」，用 **`enable_thinking`（bool）** 开关；该字段非 OpenAI 标准参数，SDK 里通过 `extra_body` 传，直接写进 JSON body 即可。
- `thinking_budget` 控制推理过程的最大 token 数。
- `preserve_thinking: true` 让模型读取历史消息里的 `reasoning_content`（保留式思考）。
- 思考内容在 `reasoning_content` 字段返回，正文在 `content` 字段返回；流式增量用 `delta.reasoning_content`。

代码实现：

- `supports_thinking("aliyun")` 为 true，界面会显示思考开关；
- 关闭时 `apply_thinking_switch` 发送 `{"enable_thinking": false}`（打开时不发，用模型默认档位）；
- 开启「回传历史思考内容」时 `apply_thinking_passthrough_params` 发送 `preserve_thinking: true`。

## 常用模型

- qwen-plus
- qwen-turbo
- qwen-max
- qwen-coder-plus
- qwen2.5
- qwen3-vl-plus / qwen-vl-max / qwen2.5-vl-72b-instruct（视觉）

## 注意事项

- 需要在阿里云百炼平台获取 API Key
- 支持 OpenAI 兼容模式

## 更新日志

- 2026-12-06: 补充思考模式（enable_thinking / thinking_budget / preserve_thinking）与代码分支说明
- 2026-07-02: 核实并补充图片输入格式说明
- 2026-04-25: 初始文档
