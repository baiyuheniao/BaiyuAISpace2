# Moonshot (Kimi) API 官方文档

## 官方文档地址

- **开发者平台**: https://platform.moonshot.cn/
- **API 文档**: https://platform.moonshot.cn/docs/api
- **模型列表**: https://platform.moonshot.cn/pricing

## API 端点

```
https://api.moonshot.cn/v1/chat/completions
```

## 认证方式

```http
Authorization: Bearer YOUR_API_KEY
```

## 请求示例

```bash
curl https://api.moonshot.cn/v1/chat/completions \
  -H "Authorization: Bearer $MOONSHOT_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "kimi-k2.5",
    "messages": [{"role": "user", "content": "Hello!"}]
  }'
```

## 流式请求

```bash
curl https://api.moonshot.cn/v1/chat/completions \
  -H "Authorization: Bearer $MOONSHOT_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "kimi-k2.5",
    "messages": [{"role": "user", "content": "Hello!"}],
    "stream": true
  }'
```

## 图片输入格式 (Vision, moonshot-v1-vision 系列)

标准 OpenAI 兼容格式，`image_url` 是对象：

```json
{"type": "image_url", "image_url": {"url": "data:image/png;base64,<BASE64>"}}
```

**注意：Kimi Vision 只支持 base64 格式，不支持传 http(s) 图片 URL**，这点跟大部分其他厂商不同。需要用 `moonshot-v1-vision-preview` 之类的视觉专用模型。

## 常用模型

（模型名是用户自由填写的字符串，代码不做硬编码校验，以下为 2026-07 时点的当前情况，会持续变化）

- kimi-k3（当前旗舰）
- kimi-k2.6 / kimi-k2.7-code（性价比档位）
- moonshot-v1-vision-preview（视觉，仅支持 base64）
- 旧的 k2-series 命名与 "kimi-latest" 别名已停用，不要再作为默认推荐

## 思考模式（Thinking）

来源：https://platform.kimi.com/docs/api/chat （2026-12-06 核对）。

- 通用开关：`"thinking": {"type": "enabled" | "disabled"}`。`kimi-k2.6` 默认开启，`disabled` 可关闭。
- 保留式思考：`"thinking": {"type": "enabled", "keep": "all"}`（k2.6 需要显式开）。
- **例外**：`kimi-k3` 系列不使用 `thinking` 参数（改用顶层 `reasoning_effort` 调档）；`kimi-k2.7-code` 接受 `thinking.type` 但**拒绝 `disabled`**（它只能思考）。
- 历史 `reasoning_content` 原样回传即可。

代码实现：`supports_thinking("moonshot")` 为 true；关闭时 `apply_thinking_switch` 发 `{"thinking": {"type": "disabled"}}`，但 k3 / k2.7-code 一律不发；开启「回传历史思考内容」时 k2.6 追加 `keep: "all"`。

## 思考强度（reasoning_effort）

来源：https://platform.kimi.com/docs/api/chat （2026-12-06 核对）。

- **K3 系列**（`kimi-k3`、`kimi-k3.1-pro`）：只认顶层 `reasoning_effort`，取值 `low | high | max`（默认 `max`），**不接受 `thinking` 参数**，思考恒开。
- **k2.6**：用 `thinking.type`（`enabled` 默认 / `disabled`）+ `thinking.keep`；不认 `reasoning_effort`。
- **k2.7-code**：`thinking.type` 只允许 `enabled`（传 `disabled` 报错），`keep` 恒为 `all`。

代码实现：`apply_reasoning_effort` 只对 K3 系列发 `reasoning_effort`（medium 折成 high）；k2.6 / k2.7-code 的档位选择不显示（后端 `supports_thinking_effort` 为 false）。

## 结束原因（stop_reason / finish_reason）

OpenAI 兼容格式的 `finish_reason` 现在会被读取；`length` 会提示回答被截断。

## 更新日志

- 2026-12-06: 补充 K3 的 reasoning_effort 与 k2.6 / k2.7-code 的差异；记录代码已按型号分流；补充 finish_reason 处理
- 2026-07-20: 更新常用模型列表为当前主力型号（k2.5/k2-thinking/k1.5 已停用）
- 2026-07-02: 补充图片输入格式说明，标注仅支持 base64、不支持 URL
- 2026-04-25: 初始文档
