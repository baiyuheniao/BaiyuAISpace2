# 智谱 AI (GLM) API 官方文档

## 官方文档地址

- **主文档**: https://docs.bigmodel.cn/
- **快速开始**: https://docs.bigmodel.cn/cn/guide/start/quick-start
- **API 参考**: https://docs.bigmodel.cn/cn/api

## API 端点

```
https://open.bigmodel.cn/api/paas/v4/chat/completions
```

## 认证方式

```http
Authorization: Bearer YOUR_API_KEY
```

## 请求示例

```bash
curl https://open.bigmodel.cn/api/paas/v4/chat/completions \
  -H "Authorization: Bearer $ZHIPU_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "glm-4-plus",
    "messages": [{"role": "user", "content": "Hello!"}]
  }'
```

## 流式请求

```bash
curl https://open.bigmodel.cn/api/paas/v4/chat/completions \
  -H "Authorization: Bearer $ZHIPU_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "glm-4-plus",
    "messages": [{"role": "user", "content": "Hello!"}],
    "stream": true
  }'
```

## 图片输入格式 (Vision, GLM-4V 系列)

在这个 OpenAI 兼容端点下，`image_url` 是对象，且**需要带 `data:image/jpeg;base64,` 前缀**：

```json
{"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,<BASE64>"}}
```

（注意：智谱**原生**（非 OpenAI 兼容）接口的部分示例代码里 `url` 直接放纯 base64、不带前缀 —— 那是另一套接口，不是本表用的这个 OpenAI 兼容端点，别搞混。core 里走的是本节这个带前缀的格式，已核实与代码一致。）

## 常用模型

- glm-4-plus
- glm-4-flash
- glm-4
- glm-3-turbo
- glm-4v-plus / glm-4.5v / glm-4.6v（视觉）
- glm-5.1（当前旗舰对话模型）

## Embedding

代码 `src-tauri/src/knowledge_base/embedding.rs` 目前只接了 `embedding-2`（1024 维）。智谱官方已上线更新的 `embedding-3`，尚未在代码里接入，属于待办事项，不影响现有功能。

## 思考模式（Thinking）

来源：https://docs.bigmodel.cn/cn/guide/capabilities/thinking-mode.md （2026-12-06 核对）。

- 关闭思考：`"thinking": {"type": "disabled"}`；打开：`{"type": "enabled"}`。
- 保留式思考：`"thinking": {"type": "enabled", "clear_thinking": false}`，历史 assistant 消息里的 `reasoning_content` 会原样参与推理（交错思考 + 工具调用时是强制要求）。
- 流式增量里思考内容在 `delta.reasoning_content`。

代码实现：`supports_thinking("zhipu")` 为 true；思考开关关闭时 `apply_thinking_switch` 发送 `{"thinking": {"type": "disabled"}}`，打开时不发参数（用模型默认档位）；开启「回传历史思考内容」时 `apply_thinking_passthrough_params` 发送 `clear_thinking: false`。

## 思考强度（reasoning_effort）

来源：https://docs.bigmodel.cn/cn/guide/capabilities/thinking （2026-12-06 核对）。

- `thinking` 只有 `type`（`enabled` / `disabled`），没有 budget 字段；`clear_thinking` 是保留式思考的独立开关。
- 另有顶层 `reasoning_effort`：GLM-5.3 / 5.4 只接受 `max | high | low`（其他值报错）；GLM-5.2 接受完整枚举（`none`/`minimal` 等于不思考，`low`/`medium` 映射到 `high`）。
- GLM-5.3 / 5.4 不能关闭思考（`disabled` 会报错）。

代码实现：`apply_reasoning_effort` 对 `glm-5` 系列发 `reasoning_effort`，medium 折成 high，兼容只认 low/high/max 的 5.3/5.4；前端档位选择只在型号含 `glm-5` 时显示。

## 结束原因（finish_reason）

OpenAI 兼容格式的 `finish_reason` 现在会被读取；`length` 会提示回答被截断。

## 更新日志

- 2026-12-06: 补充 reasoning_effort 的型号差异（5.3/5.4 只认 max/high/low）与代码分流；补充 finish_reason
- 2026-07-20: 补充 glm-5.1 旗舰模型；记录 embedding-3 尚未接入
- 2026-07-02: 核实并补充图片输入格式（OpenAI 兼容端点下需要 data URI 前缀）
- 2026-04-25: 初始文档
