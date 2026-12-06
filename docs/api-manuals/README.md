# LLM 提供商 API 技术手册索引

本文档汇总了 BaiyuAISpace2 支持的所有 LLM 提供商的官方 API 技术手册。

## 目录

| 提供商 | 官方文档 |
|--------|----------|
| [OpenAI](./openai.md) | |
| [Anthropic](./anthropic.md) | |
| [Google Gemini](./google-gemini.md) | |
| [Azure OpenAI](./azure-openai.md) | |
| [Mistral AI](./mistral.md) | |
| [Moonshot (Kimi)](./moonshot-kimi.md) | |
| [智谱 AI (GLM)](./zhipu-glm.md) | |
| [阿里云通义千问](./aliyun-qwen.md) | |
| [百度千帆](./baidu-qianfan.md) | |
| [字节豆包](./doubao.md) | |
| [DeepSeek](./deepseek.md) | |
| [硅基流动](./siliconflow.md) | |
| [MiniMax](./minimax.md) | |
| [零一万物 (Yi)](./yi.md) | |
| [OpenClaw 本地网关](./openclaw.md) | |

本次 Context7 检索来源登记见 [context7-sources.md](./context7-sources.md)。

## 使用说明

点击对应提供商的链接即可查看详细的 API 文档，包括：
- API 端点地址
- 认证方式
- 请求格式
- 响应格式
- 模型列表
- 错误码说明

## 更新日志

- 2026-12-06: 全量复核 15 家服务商（端点/认证/请求体/多模态/流式/用量/思考参数）。修正：Anthropic 与 Gemini 的 token 用量未解析、Gemini 3+/4 误用 thinkingBudget、MiniMax 端点已退役、OpenAI 推理模型误用 max_tokens、Mistral 收到未声明的 stream_options；补齐 aliyun/zhipu/doubao/moonshot 的思考开关。遗留：Yi 端点 410、Gemini 3 的 thoughtSignature、Azure api-version 硬编码、Anthropic tool_result.is_error
- 2026-12-06（第二轮）: 补读三家结束原因（finish_reason / stop_reason / finishReason），截断/拦截会在消息上提示；OpenAI 补发 `prompt_cache_key`（会话 ID）；新增「思考强度」low/medium/high，按官方文档映射到 OpenAI / DeepSeek / Kimi K3 / GLM-5 / 豆包 / MiniMax(M4) / Gemini（3+ 用 thinkingLevel，2.5 用 thinkingBudget）
- 2026-07-02: 给每个服务商补充"图片/视频输入格式"章节（联网核实，不是凭记忆），修正了 Mistral 的格式差异导致的真实代码 bug（`image_url` 是裸字符串不是对象），记录了 Anthropic Prompt Caching / Google Context Caching 的适配情况
- 2026-04-25: 初始版本
