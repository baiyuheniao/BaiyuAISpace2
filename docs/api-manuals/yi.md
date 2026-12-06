# 零一万物 (Yi) API 官方文档

## 官方文档地址

- **开发者平台**: https://www.01.ai/
- **API 文档**: https://platform.01.ai/docs

## API 端点

```
https://api.lingyiwanwu.com/v1/chat/completions
```

## ⚠️ 服务状态：端点已下线（2026-12-06）

实际探测结果：

- `GET https://api.lingyiwanwu.com/v1/models` → **HTTP 410 Gone**
- `POST https://api.lingyiwanwu.com/v1/chat/completions` → **HTTP 410 Gone**

也就是说零一万物的这个 API 域名已经不再提供服务（官方没找到对应的退役公告，但接口层面已确认不可用）。本项目的 `yi` provider 目前发出去必然失败，用户在界面上选它只会看到请求错误。是否从服务商列表里移除、或改成别的入口，需要产品决策。

## 认证方式

```http
Authorization: Bearer YOUR_API_KEY
```

## 请求示例

```bash
curl https://api.lingyiwanwu.com/v1/chat/completions \
  -H "Authorization: Bearer $YI_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "yi-large",
    "messages": [{"role": "user", "content": "Hello!"}]
  }'
```

## 流式请求

```bash
curl https://api.lingyiwanwu.com/v1/chat/completions \
  -H "Authorization: Bearer $YI_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "yi-large",
    "messages": [{"role": "user", "content": "Hello!"}],
    "stream": true
  }'
```

## 图片输入格式 (Vision, yi-vision 系列)

官方称接口"OpenAI 兼容"，推测走标准格式（`image_url` 是对象、data URI 前缀），但**没有找到零一万物官方对 image_url 精确 JSON 结构的原始文档确认**，可信度不是 100%，如果实际接入时遇到解析失败，优先怀疑这一点：

```json
{"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,<BASE64>"}}
```

需要用 `yi-vision` 系列模型。

## 常用模型

- yi-large
- yi-medium
- yi-small
- yi-vision（视觉，格式未 100% 核实）

## 注意事项

- 也可通过阿里云百炼平台调用: https://dashscope.aliyuncs.com/api/v1/services/aigc/text-generation/generation

## 更新日志

- 2026-12-06: 探测确认 `api.lingyiwanwu.com` 已返回 410 Gone，记录该 provider 目前不可用
- 2026-07-02: 补充图片输入格式（未找到官方原始示例 100% 确认，标注为待核实）
- 2026-04-25: 初始文档
