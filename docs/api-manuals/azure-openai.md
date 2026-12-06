# Azure OpenAI API 官方文档

## 官方文档地址

- **主文档**: https://learn.microsoft.com/en-us/azure/foundry/openai/
- **Chat API**: https://learn.microsoft.com/en-us/azure/foundry/openai/reference#chat-completions
- **模型列表**: https://learn.microsoft.com/en-us/azure/foundry/openai/concepts/models

## API 端点

```
https://{your-resource}.openai.azure.com/openai/deployments/{deployment-name}/chat/completions?api-version=2023-05-15
```

## 认证方式（已核实）

Azure OpenAI 用独立的 `api-key` 请求头，**不是** `Authorization: Bearer`。早期手册里"`PROVIDER_CONFIGS` 配的是 bearer、与文档不一致"的疑虑已经解决：`PROVIDER_CONFIGS` 的第三列现在写的是 `api_key`，`build_headers()` 对 azure 也走 `api-key` 分支。

## api-version

代码把 `api-version` 硬编码成 `2024-06-01`（`build_url` 的 azure 分支）。这个版本号不会自动跟随 Azure 的新特性：例如 `max_completion_tokens`、o 系列的推理参数都要更新的 api-version 才支持。目前没有做成用户可配置项。

```http
api-key: YOUR_API_KEY
```

## 请求示例

```bash
curl https://your-resource.openai.azure.com/openai/deployments/gpt-4o/chat/completions?api-version=2023-05-15 \
  -H "api-key: $AZURE_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "messages": [{"role": "user", "content": "Hello!"}]
  }'
```

## 流式请求

```bash
curl https://your-resource.openai.azure.com/openai/deployments/gpt-4o/chat/completions?api-version=2023-05-15 \
  -H "api-key: $AZURE_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "messages": [{"role": "user", "content": "Hello!"}],
    "stream": true
  }'
```

## 图片输入格式 (Vision)

跟 OpenAI 完全一致（Azure 是官方套壳），`image_url` 是对象：

```json
{"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,<BASE64>"}}
```

## 常用模型

- gpt-4o
- gpt-4-turbo
- gpt-35-turbo

## 注意事项

- 需要在 Azure 门户创建 OpenAI 资源
- 需要部署模型并获取部署名称
- API 版本需要指定
- ⚠️ 待核实：本文档顶部写的认证方式是 `api-key: YOUR_API_KEY`（独立请求头），但代码 `PROVIDER_CONFIGS` 里 azure 目前配的认证类型是 `bearer`（即 `Authorization: Bearer ...`）—— 这两者不一致，如果这次没有确认过 azure 配置能实际跑通，这里可能是个未验证过的坑，这次审查范围是图片格式没有深入这一点

## 更新日志

- 2026-12-06: 核实认证头为 `api-key`（与代码一致）；补充硬编码 api-version 的限制说明
- 2026-07-02: 补充图片输入格式；记录一处认证头疑似不一致的待核实点
- 2026-04-25: 初始文档
