// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#[cfg(test)]
mod provider_tool_calling_tests {
    use crate::llm::*;

    #[tokio::test]
    async fn cancellation_interrupts_an_in_flight_request_before_timeout() {
        use tokio::io::AsyncReadExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 1024];
            let _ = socket.read(&mut request).await;
            // 故意不返回响应头，模拟一个仍保持连接但迟迟没有结果的模型端点。
            tokio::time::sleep(Duration::from_secs(30)).await;
        });

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap();
        let request = client.post(format!("http://{address}/v1/chat/completions")).body("{}");
        let cancel = CancellationToken::new();
        let cancel_from_task = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            cancel_from_task.cancel();
        });

        let started = std::time::Instant::now();
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            send_with_retry(&request, 3, 1, Some(&cancel)),
        )
        .await
        .expect("cancellation should finish well before the HTTP timeout");

        assert!(matches!(result, Err(LLMError::StreamError(ref message)) if message == "请求已取消"));
        assert!(started.elapsed() < Duration::from_secs(2));
        server.abort();
    }

    #[tokio::test]
    async fn timeout_retries_exactly_the_configured_number_of_times() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::AsyncReadExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let attempts = std::sync::Arc::new(AtomicUsize::new(0));
        let attempts_from_server = attempts.clone();
        let server = tokio::spawn(async move {
            // retry_count=2 表示首次请求失败后再试 2 次，总共应建立 3 次连接。
            for _ in 0..3 {
                let (mut socket, _) = listener.accept().await.unwrap();
                attempts_from_server.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut request = [0u8; 1024];
                    let _ = socket.read(&mut request).await;
                    // 保持连接但不返回响应，稳定触发客户端总超时。
                    tokio::time::sleep(Duration::from_secs(2)).await;
                });
            }
        });

        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(100))
            .build()
            .unwrap();
        let request = client.post(format!("http://{address}/v1/chat/completions")).body("{}");
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            send_with_retry(&request, 2, 0, None),
        )
        .await
        .expect("short test timeout and retries should finish within the test deadline");

        assert!(matches!(result, Err(LLMError::RequestError(ref error)) if error.is_timeout()));
        server.await.unwrap();
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn total_timeout_caps_all_retries_instead_of_resetting_per_attempt() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::AsyncReadExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let attempts = std::sync::Arc::new(AtomicUsize::new(0));
        let attempts_from_server = attempts.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else { break };
                attempts_from_server.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut request = [0u8; 1024];
                    let _ = socket.read(&mut request).await;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                });
            }
        });

        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(100))
            .build()
            .unwrap();
        let request = client.post(format!("http://{address}/v1/chat/completions")).body("{}");
        let started = std::time::Instant::now();
        let result = with_total_timeout(
            Duration::from_millis(250),
            send_with_retry(&request, 10, 0, None),
        )
        .await;

        assert!(matches!(result, Err(LLMError::TotalTimeout(_))));
        assert!(started.elapsed() < Duration::from_secs(1));
        let observed = attempts.load(Ordering::SeqCst);
        assert!((2..=3).contains(&observed), "total budget should stop retries early; observed {observed}");
        server.abort();
    }

    fn sample_tool() -> MCPTool {
        MCPTool {
            server_id: "srv1".to_string(),
            server_name: "srv".to_string(),
            name: "get_weather".to_string(),
            description: "Get current weather".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": { "city": { "type": "string" } },
                "required": ["city"]
            }),
        }
    }

    #[test]
    fn anthropic_request_body_carries_tools_in_anthropic_shape() {
        let messages = vec![ChatMessage {
            id: "1".into(), role: "user".into(), content: "hi".into(),
            timestamp: 0, error: None, images: vec![], videos: vec![],
            thinking: None, thinking_blocks: None, token_usage: None, tool_calls: None,
        }];
        let body = build_stream_request_body("anthropic", "claude-3-5-sonnet", &messages, &[sample_tool()], false, None, false);
        let tools = body["tools"].as_array().expect("tools should be an array");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "get_weather");
        assert!(tools[0].get("input_schema").is_some(), "anthropic tools use `input_schema`, not `parameters`");
        assert!(tools[0].get("function").is_none(), "anthropic tools must not be nested under `function` like OpenAI");
    }

    fn msg(role: &str, content: &str) -> ChatMessage {
        ChatMessage {
            id: content.into(), role: role.into(), content: content.into(),
            timestamp: 0, error: None, images: vec![], videos: vec![],
            thinking: None, thinking_blocks: None, token_usage: None, tool_calls: None,
        }
    }

    #[test]
    fn anthropic_prompt_caching_marks_system_and_last_history_message() {
        let messages = vec![
            msg("system", "you are a helpful assistant"),
            msg("user", "turn 1"),
            msg("assistant", "reply 1"),
            msg("user", "turn 2 (newest)"),
        ];
        let body = build_stream_request_body("anthropic", "claude-opus-4-8", &messages, &[], false, None, false);

        // 对这个配置来说，system prompt 每次请求都是稳定不变的，所以始终值得缓存。
        let system = body["system"].as_array().expect("system should be a content-block array");
        assert_eq!(system[0]["cache_control"]["type"], "ephemeral");

        // 断点落在"最新一条之前的那条消息"上——这里是 "reply 1"——所以最新的
        // 这一轮（"turn 2"）是唯一没被缓存的内容。
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3, "system message is excluded from `messages`");
        assert_eq!(msgs[0]["content"][0]["text"], "turn 1");
        assert!(msgs[0]["content"][0].get("cache_control").is_none());
        assert_eq!(msgs[1]["content"][0]["text"], "reply 1");
        assert_eq!(msgs[1]["content"][0]["cache_control"]["type"], "ephemeral", "breakpoint belongs on the last historical message");
        assert_eq!(msgs[2]["content"][0]["text"], "turn 2 (newest)");
        assert!(msgs[2]["content"][0].get("cache_control").is_none(), "the newest turn changes every request, so caching it would never hit");
    }

    #[test]
    fn anthropic_prompt_caching_skips_breakpoint_on_first_message() {
        // 只有一条第一条消息时，还没有可重复的历史——没什么好缓存的。
        let messages = vec![msg("user", "hello")];
        let body = build_stream_request_body("anthropic", "claude-opus-4-8", &messages, &[], false, None, false);
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0]["content"][0].get("cache_control").is_none());
    }

    #[test]
    fn google_request_body_groups_tools_under_function_declarations() {
        let messages = vec![ChatMessage {
            id: "1".into(), role: "user".into(), content: "hi".into(),
            timestamp: 0, error: None, images: vec![], videos: vec![],
            thinking: None, thinking_blocks: None, token_usage: None, tool_calls: None,
        }];
        let body = build_stream_request_body("google", "gemini-1.5-pro", &messages, &[sample_tool()], false, None, false);
        let tools = body["tools"].as_array().expect("tools should be an array");
        assert_eq!(tools.len(), 1, "Gemini nests every declaration under a single tools[0] entry");
        let declarations = tools[0]["functionDeclarations"].as_array().expect("functionDeclarations array");
        assert_eq!(declarations[0]["name"], "get_weather");
        assert!(declarations[0].get("parameters").is_some());
    }

    #[test]
    fn anthropic_tool_use_block_then_input_json_delta_accumulates_into_tool_call_deltas() {
        let start = parse_sse_line(
            "anthropic",
            r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_01","name":"get_weather","input":{}}}"#,
        ).expect("should parse content_block_start");
        match start {
            StreamContent::ToolCallDeltas(deltas) => {
                assert_eq!(deltas.len(), 1);
                assert_eq!(deltas[0].index, 1);
                assert_eq!(deltas[0].id.as_deref(), Some("toolu_01"));
                assert_eq!(deltas[0].name.as_deref(), Some("get_weather"));
            }
            other => panic!("expected ToolCallDeltas, got {:?}", other),
        }

        let delta = parse_sse_line(
            "anthropic",
            r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"city\": \"SF\"}"}}"#,
        ).expect("should parse content_block_delta");
        match delta {
            StreamContent::ToolCallDeltas(deltas) => {
                assert_eq!(deltas[0].index, 1);
                assert_eq!(deltas[0].arguments_fragment.as_deref(), Some("{\"city\": \"SF\"}"));
            }
            other => panic!("expected ToolCallDeltas, got {:?}", other),
        }

        let stop = parse_sse_line("anthropic", r#"data: {"type":"message_stop"}"#);
        assert!(matches!(stop, Some(StreamContent::Done)));
    }

    #[test]
    fn anthropic_text_delta_still_parses_as_text() {
        let text = parse_sse_line(
            "anthropic",
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}}"#,
        );
        assert!(matches!(text, Some(StreamContent::Text(ref s)) if s == "Hello"));
    }

    #[test]
    fn google_function_call_part_parses_as_tool_call_delta_with_full_args() {
        let parsed = parse_sse_line(
            "google",
            r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"get_weather","args":{"city":"SF"}}}]}}]}"#,
        ).expect("should parse functionCall chunk");
        match parsed {
            StreamContent::ToolCallDeltas(deltas) => {
                assert_eq!(deltas.len(), 1);
                assert!(deltas[0].id.is_some(), "google has no native call id, one must be synthesized");
                assert_eq!(deltas[0].name.as_deref(), Some("get_weather"));
                let args: serde_json::Value = serde_json::from_str(deltas[0].arguments_fragment.as_deref().unwrap()).unwrap();
                assert_eq!(args["city"], "SF");
            }
            other => panic!("expected ToolCallDeltas, got {:?}", other),
        }
    }

    #[test]
    fn google_text_part_still_parses_as_text() {
        let parsed = parse_sse_line(
            "google",
            r#"data: {"candidates":[{"content":{"parts":[{"text":"Hello"}]}}]}"#,
        );
        assert!(matches!(parsed, Some(StreamContent::Text(ref s)) if s == "Hello"));
    }

    #[test]
    fn openai_shape_unaffected_by_provider_branching() {
        let messages = vec![ChatMessage {
            id: "1".into(), role: "user".into(), content: "hi".into(),
            timestamp: 0, error: None, images: vec![], videos: vec![],
            thinking: None, thinking_blocks: None, token_usage: None, tool_calls: None,
        }];
        let body = build_stream_request_body("openai", "gpt-4o", &messages, &[sample_tool()], false, None, false);
        let tools = body["tools"].as_array().expect("tools should be an array");
        assert_eq!(tools[0]["type"], "function");
        assert_eq!(tools[0]["function"]["name"], "get_weather");
        assert_eq!(body["stream_options"]["include_usage"], true);
    }

    #[test]
    fn openai_usage_chunk_is_parsed_before_empty_choices() {
        let parsed = parse_sse_line(
            "openai",
            r#"data: {"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":8,"total_tokens":20}}"#,
        );
        match parsed {
            Some(StreamContent::Usage(usage)) => assert_eq!(usage.total_tokens, 20),
            _ => panic!("expected OpenAI usage chunk"),
        }
    }

    #[test]
    fn openai_tool_calls_not_swallowed_by_empty_content_field() {
        // Ollama 在携带 tool_calls 的 chunk 里同时带 `"content": ""`（OpenAI
        // 官方是 null）。曾经的解析顺序先命中 content 分支，空串直接 return，
        // 同一 chunk 的 tool_calls 被整个吞掉。
        let parsed = parse_sse_line(
            "local",
            r#"data: {"choices":[{"index":0,"delta":{"role":"assistant","content":"","tool_calls":[{"id":"call_1","index":0,"type":"function","function":{"name":"get_weather","arguments":"{\"city\":\"SF\"}"}}]},"finish_reason":null}]}"#,
        ).expect("tool_calls must be parsed even when content is an empty string");
        match parsed {
            StreamContent::ToolCallDeltas(deltas) => {
                assert_eq!(deltas.len(), 1);
                assert_eq!(deltas[0].id.as_deref(), Some("call_1"));
                assert_eq!(deltas[0].name.as_deref(), Some("get_weather"));
            }
            other => panic!("expected ToolCallDeltas, got {:?}", other),
        }
    }

    #[test]
    fn openai_reasoning_deltas_parse_as_thinking() {
        // Ollama 用 `reasoning`，DeepSeek/SiliconFlow 系用 `reasoning_content`；
        // 两种拼写都必须归到 Thinking，而不是被当作空 content 丢弃。
        let ollama = parse_sse_line(
            "local",
            r#"data: {"choices":[{"index":0,"delta":{"role":"assistant","content":"","reasoning":"想一想"},"finish_reason":null}]}"#,
        );
        assert!(matches!(ollama, Some(StreamContent::Thinking(ref s)) if s == "想一想"));

        let deepseek = parse_sse_line(
            "deepseek",
            r#"data: {"choices":[{"index":0,"delta":{"content":null,"reasoning_content":"hmm"},"finish_reason":null}]}"#,
        );
        assert!(matches!(deepseek, Some(StreamContent::Thinking(ref s)) if s == "hmm"));

        // 普通正文 chunk 不受影响
        let text = parse_sse_line(
            "local",
            r#"data: {"choices":[{"index":0,"delta":{"content":"你好"},"finish_reason":null}]}"#,
        );
        assert!(matches!(text, Some(StreamContent::Text(ref s)) if s == "你好"));
    }

    #[test]
    fn anthropic_thinking_delta_parses_as_thinking() {
        let parsed = parse_sse_line(
            "anthropic",
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Let me think"}}"#,
        );
        assert!(matches!(parsed, Some(StreamContent::Thinking(ref s)) if s == "Let me think"));
    }

    /// 带思考块原文的助手消息（模拟前端从内存里带回来的历史）
    fn msg_with_blocks(role: &str, content: &str, blocks: Vec<serde_json::Value>) -> ChatMessage {
        let mut message = msg(role, content);
        message.thinking_blocks = Some(blocks);
        message
    }

    #[test]
    fn anthropic_echoes_saved_thinking_blocks_verbatim_only_when_enabled() {
        let block = serde_json::json!({"type": "thinking", "thinking": "先看天气", "signature": "sig-abc"});
        let messages = vec![
            msg("user", "巴黎天气？"),
            msg_with_blocks("assistant", "我用工具查一下", vec![block.clone()]),
            msg("user", "继续"),
        ];

        // 开关关着：历史助手消息只有文本块
        let off = build_stream_request_body("anthropic", "claude-opus-4-8", &messages, &[], false, None, false);
        assert_eq!(off["messages"][1]["content"][0]["type"], "text", "开关关着时不应该回传思考块");

        // 开关打开：思考块原样在前，文本在后
        let on = build_stream_request_body("anthropic", "claude-opus-4-8", &messages, &[], false, None, true);
        assert_eq!(on["messages"][1]["content"][0], block, "思考块必须原样回传（含 signature）");
        assert_eq!(on["messages"][1]["content"][1]["type"], "text");
        assert_eq!(on["messages"][1]["content"][1]["text"], "我用工具查一下");
    }

    #[test]
    fn anthropic_never_sends_a_thinking_block_without_signature() {
        // 只有展示用的思考文本、没有原文块（比如重启后从库里读回来的历史）：
        // 绝不能凭空拼一个 thinking 块——缺 signature 的块会被 Anthropic 直接
        // 判为非法请求。
        let mut assistant = msg("assistant", "答案是 42");
        assistant.thinking = Some("先算一下".to_string());
        let messages = vec![msg("user", "问题"), assistant, msg("user", "继续")];

        let body = build_stream_request_body("anthropic", "claude-opus-4-8", &messages, &[], false, None, true);
        let blocks = body["messages"][1]["content"].as_array().expect("content blocks");
        assert!(
            blocks.iter().all(|b| b["type"] != "thinking"),
            "没有原文块时不能自己拼 thinking 块：{blocks:?}"
        );
        assert_eq!(blocks[0]["text"], "答案是 42", "文本内容不受影响");
    }

    #[test]
    fn anthropic_thinking_config_matches_model_generation_and_drops_stale_blocks() {
        let messages = vec![msg("user", "hi")];

        // 新模型：adaptive + 前缀漂移时丢块而不是 400
        let body = build_stream_request_body("anthropic", "claude-opus-4-8", &messages, &[], true, None, true);
        assert_eq!(body["thinking"]["type"], "adaptive");
        assert_eq!(body["thinking"]["block_binding"]["prefix_mismatch_behavior"], "drop_block");

        // 开关关着就不能带 block_binding：那个字段没有对应的 beta 头时会被
        // 当成未知字段 400
        let body = build_stream_request_body("anthropic", "claude-opus-4-8", &messages, &[], true, None, false);
        assert!(body["thinking"].get("block_binding").is_none());

        // 老模型仍然走 enabled + budget_tokens（4.7+ 才拒绝 budget_tokens）
        let body = build_stream_request_body("anthropic", "claude-3-5-sonnet", &messages, &[], true, None, true);
        assert_eq!(body["thinking"]["type"], "enabled");
        assert_eq!(body["thinking"]["budget_tokens"], 8000);
    }

    #[test]
    fn anthropic_thinking_beta_header_is_added_only_for_passthrough_requests() {
        let mut headers = build_headers("anthropic", "test-key");
        apply_anthropic_thinking_beta("anthropic", &mut headers, true);
        assert_eq!(headers.get("anthropic-beta").unwrap(), "thinking-binding-controls-2026-08-01");

        let mut headers = build_headers("anthropic", "test-key");
        apply_anthropic_thinking_beta("anthropic", &mut headers, false);
        assert!(headers.get("anthropic-beta").is_none(), "没开回传就不带 beta 头");

        let mut headers = build_headers("openai", "test-key");
        apply_anthropic_thinking_beta("openai", &mut headers, true);
        assert!(headers.get("anthropic-beta").is_none(), "其它服务商不碰这个头");
    }

    #[test]
    fn openai_shape_carries_reasoning_content_only_for_supporting_providers() {
        let mut assistant = msg("assistant", "答案是 42");
        assistant.thinking = Some("先算一下".to_string());
        let messages = vec![msg("user", "问题"), assistant, msg("user", "继续")];

        for provider in ["deepseek", "moonshot", "zhipu", "aliyun", "doubao", "local", "custom"] {
            let on = build_stream_request_body(provider, "test-model", &messages, &[], false, None, true);
            assert_eq!(on["messages"][1]["reasoning_content"], "先算一下", "{provider} 开启后应该回传 reasoning_content");
            let off = build_stream_request_body(provider, "test-model", &messages, &[], false, None, false);
            assert!(off["messages"][1].get("reasoning_content").is_none(), "{provider} 关闭时不应该回传");
        }

        // 官方不支持这个用法的厂商（严格实现会拒收未知字段）一律不带
        for provider in ["openai", "mistral", "siliconflow", "minimax"] {
            let body = build_stream_request_body(provider, "test-model", &messages, &[], false, None, true);
            assert!(body["messages"][1].get("reasoning_content").is_none(), "{provider} 不应该收到 reasoning_content");
        }
    }

    #[test]
    fn thinking_passthrough_support_matches_the_documented_vendor_list() {
        // 名单来自 providers/mod.rs 的说明：只有官方文档明确支持「历史思考
        // 内容回传」的服务商才允许打开。Gemini / OpenAI / Azure / Mistral /
        // 硅基流动 / MiniMax / 文心 / 零一万物都没有这个概念——打开开关后
        // 请求体必须完全不变，否则等于给它们塞未知字段。
        let supported = [
            "anthropic", "moonshot", "deepseek", "aliyun", "zhipu", "doubao", "local",
            "custom", "openclaw",
        ];
        for (provider, _, _) in PROVIDER_CONFIGS {
            assert_eq!(
                supports_thinking_passthrough(provider),
                supported.contains(provider),
                "{provider} 的思考回传名单与文档不一致"
            );
        }

        let mut assistant = msg("assistant", "答案");
        assistant.thinking = Some("想了想".to_string());
        assistant.thinking_blocks = Some(vec![serde_json::json!({
            "type": "thinking", "thinking": "想了想", "signature": "sig"
        })]);
        let messages = vec![msg("user", "问题"), assistant, msg("user", "继续")];

        for provider in ["google", "openai", "mistral", "siliconflow", "minimax"] {
            let on = build_stream_request_body(provider, "test-model", &messages, &[], true, None, true);
            let off = build_stream_request_body(provider, "test-model", &messages, &[], true, None, false);
            assert_eq!(on, off, "{provider} 没有思考回传概念，开关不该改变请求体");
        }
        // Anthropic 回传思考块原文：开关打开后请求体必须变
        let on = build_stream_request_body("anthropic", "claude-opus-4-6", &messages, &[], true, None, true);
        let off = build_stream_request_body("anthropic", "claude-opus-4-6", &messages, &[], true, None, false);
        assert_ne!(on, off, "Anthropic 开启回传后应带上思考块");
    }

    #[test]
    fn thinking_passthrough_params_match_each_vendor_contract() {
        let mut aliyun = serde_json::json!({});
        apply_thinking_passthrough_params(&mut aliyun, "aliyun", "qwen3.6-max");
        assert_eq!(aliyun["preserve_thinking"], true);

        let mut zhipu = serde_json::json!({});
        apply_thinking_passthrough_params(&mut zhipu, "zhipu", "glm-5");
        assert_eq!(zhipu["thinking"]["clear_thinking"], false);

        let mut kimi_26 = serde_json::json!({});
        apply_thinking_passthrough_params(&mut kimi_26, "moonshot", "kimi-k2.6");
        assert_eq!(kimi_26["thinking"]["keep"], "all");

        // k2.7-code / k3 恒保留，而且 k3 拒绝 thinking 参数：只回传
        // reasoning_content，不带任何额外字段
        for model in ["kimi-k3", "kimi-k2.7-code"] {
            let mut body = serde_json::json!({});
            apply_thinking_passthrough_params(&mut body, "moonshot", model);
            assert!(body.get("thinking").is_none(), "{model} 不应该收到 thinking 参数");
        }
    }

    #[test]
    fn anthropic_thinking_block_accumulates_text_and_signature_into_one_block() {
        let mut acc = ThinkingBlockAccumulator::default();

        let start = parse_sse_line(
            "anthropic",
            r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"thinking","thinking":"","signature":""}}"#,
        );
        match start {
            Some(StreamContent::ThinkingBlockStart { index, block }) => acc.start(index, block),
            other => panic!("expected ThinkingBlockStart, got {other:?}"),
        }

        for text in ["先看", "天气"] {
            let line = format!(r#"data: {{"type":"content_block_delta","index":1,"delta":{{"type":"thinking_delta","thinking":"{text}"}}}}"#);
            match parse_sse_line("anthropic", &line) {
                Some(StreamContent::Thinking(chunk)) => acc.append_text(&chunk),
                other => panic!("expected Thinking, got {other:?}"),
            }
        }
        for signature in ["sig-1", "sig-2"] {
            let line = format!(r#"data: {{"type":"content_block_delta","index":1,"delta":{{"type":"signature_delta","signature":"{signature}"}}}}"#);
            match parse_sse_line("anthropic", &line) {
                Some(StreamContent::ThinkingSignature { index, signature }) => acc.append_signature(index, &signature),
                other => panic!("expected ThinkingSignature, got {other:?}"),
            }
        }

        let stop = parse_sse_line("anthropic", r#"data: {"type":"content_block_stop","index":1}"#);
        let block = match stop {
            Some(StreamContent::ThinkingBlockStop { index }) => acc.finish(index).expect("块应该在 stop 时收齐"),
            other => panic!("expected ThinkingBlockStop, got {other:?}"),
        };
        assert_eq!(block["type"], "thinking");
        assert_eq!(block["thinking"], "先看天气", "思考文本增量要按顺序拼起来");
        assert_eq!(block["signature"], "sig-1sig-2", "签名分片也要拼起来，否则回传会被判为非法块");
    }

    #[test]
    fn anthropic_empty_thinking_and_redacted_blocks_are_kept_intact() {
        // Fable 5 这类模型 thinking 文本恒为空，推理全在签名里——空文本块
        // 照样要留住，否则等于丢掉这段推理。
        let mut acc = ThinkingBlockAccumulator::default();
        match parse_sse_line(
            "anthropic",
            r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#,
        ) {
            Some(StreamContent::ThinkingBlockStart { index, block }) => acc.start(index, block),
            other => panic!("expected ThinkingBlockStart, got {other:?}"),
        }
        match parse_sse_line(
            "anthropic",
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"only-signature"}}"#,
        ) {
            Some(StreamContent::ThinkingSignature { index, signature }) => acc.append_signature(index, &signature),
            other => panic!("expected ThinkingSignature, got {other:?}"),
        }
        let block = acc.finish(0).expect("空文本块也要收下");
        assert_eq!(block["thinking"], "");
        assert_eq!(block["signature"], "only-signature");

        // redacted_thinking 整块一次到位，加密内容必须原样保留
        let mut acc = ThinkingBlockAccumulator::default();
        match parse_sse_line(
            "anthropic",
            r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"redacted_thinking","data":"ENCRYPTED"}}"#,
        ) {
            Some(StreamContent::ThinkingBlockStart { index, block }) => acc.start(index, block),
            other => panic!("expected ThinkingBlockStart, got {other:?}"),
        }
        let block = acc.finish(0).expect("redacted_thinking 应该整块留存");
        assert_eq!(block["type"], "redacted_thinking");
        assert_eq!(block["data"], "ENCRYPTED");
    }

    #[test]
    fn stream_chunk_and_chat_message_keep_the_frontend_contract() {
        // 前后端靠 JSON 字段名对接：字段改了但对面没跟上，编译一样过、运行时
        // 静默失效。所以这里把两端实际用的键锁住。
        let chunk = StreamChunk {
            session_id: "s1".to_string(),
            message_id: "m1".to_string(),
            content: String::new(),
            is_thinking: false,
            done: false,
            thinking_block: Some(serde_json::json!({"type": "thinking", "thinking": "t", "signature": "s"})),
            stop_reason: None,
        };
        let json = serde_json::to_value(&chunk).expect("serialize chunk");
        // 前端读的是 chunk.thinking_block（与 is_thinking / session_id 同款 snake_case）
        assert_eq!(json["thinking_block"]["signature"], "s");
        assert!(json["is_thinking"] == false);

        // 普通增量块不带这个键（前端就不用每条都判一下字段是否存在）
        let plain = StreamChunk { thinking_block: None, ..chunk };
        let json = serde_json::to_value(&plain).expect("serialize plain chunk");
        assert!(json.get("thinking_block").is_none());

        // 前端是按 `thinking_blocks`（snake_case，与 thinking、images 一致）回传的
        let payload = serde_json::json!({
            "id": "m2",
            "role": "assistant",
            "content": "答案",
            "timestamp": 1,
            "error": null,
            "images": [],
            "videos": [],
            "thinking": "想过了",
            "thinking_blocks": [{"type": "thinking", "thinking": "想过了", "signature": "sig"}],
        });
        let parsed: ChatMessage = serde_json::from_value(payload).expect("前台发来的消息应该能反序列化");
        let blocks = parsed.thinking_blocks.expect("思考块必须被收下");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0]["signature"], "sig");
    }

    #[test]
    fn anthropic_tool_round_leads_with_thinking_blocks_on_first_round_only() {
        // Anthropic 工具调用轮次内必须回传思考块；而同一段块只能在第一轮的
        // 助手消息里出现一次（重复/重排会被判为非法）。
        let calls = vec![ToolCall {
            id: "call_1".to_string(),
            function: ToolFunction { name: "demo".to_string(), arguments: r#"{"a":1}"#.to_string() },
        }];
        let turn_blocks = vec![serde_json::json!({"type": "thinking", "thinking": "想", "signature": "sig"})];

        let first = anthropic_tool_round_assistant_blocks(&calls, &turn_blocks, true, true);
        assert_eq!(first[0], turn_blocks[0], "第一轮的助手消息必须以思考块开头");
        assert_eq!(first[1]["type"], "tool_use");
        assert_eq!(first[1]["id"], "call_1");
        assert_eq!(first[1]["input"]["a"], 1);

        let later = anthropic_tool_round_assistant_blocks(&calls, &turn_blocks, true, false);
        assert_eq!(later.len(), 1, "后续轮次不重复带思考块：{later:?}");
        assert_eq!(later[0]["type"], "tool_use");

        let off = anthropic_tool_round_assistant_blocks(&calls, &turn_blocks, false, true);
        assert_eq!(off.len(), 1, "开关关着就不带思考块：{off:?}");
    }

    #[test]
    fn anthropic_text_block_stop_does_not_flush_thinking_state() {
        // 普通文本块结束（index 0）不应该把正在累积的 thinking 块（index 1）弄丢
        let mut acc = ThinkingBlockAccumulator::default();
        acc.start(1, serde_json::json!({"type": "thinking", "thinking": "", "signature": "s"}));
        assert!(acc.finish(0).is_none(), "文本块的 stop 不应该产出思考块");
        assert!(acc.finish(1).is_some(), "思考块的 stop 才产出块");
    }

    #[test]
    fn local_providers_get_reasoning_effort_none_only_when_thinking_disabled() {
        let messages = vec![ChatMessage {
            id: "1".into(), role: "user".into(), content: "hi".into(),
            timestamp: 0, error: None, images: vec![], videos: vec![],
            thinking: None, thinking_blocks: None, token_usage: None, tool_calls: None,
        }];

        // 本地服务 + 思考关闭：显式关思考（LM Studio 上 qwen3.5 这类默认思考
        // 的模型只有 reasoning_effort 能关掉，chat_template_kwargs 和 /no_think
        // 实测均无效）
        let body = build_stream_request_body("local", "qwen3.5-9b", &messages, &[], false, None, false);
        assert_eq!(body["reasoning_effort"], "none");

        // 本地服务 + 思考开启：不干预，让模型按默认思考
        let body = build_stream_request_body("local", "qwen3.5-9b", &messages, &[], true, None, false);
        assert!(body.get("reasoning_effort").is_none());

        // 远端商业 provider 一律不发该字段（Mistral 等严格实现会拒收未知字段）
        let body = build_stream_request_body("openai", "gpt-4o", &messages, &[], false, None, false);
        assert!(body.get("reasoning_effort").is_none());

        // Workspace Agent 的非流式路径同款
        let native = build_native_messages("local", &messages, false);
        let body = build_run_turn_body("local", "qwen3.5-9b", None, &native, &[], None, false, false);
        assert_eq!(body["reasoning_effort"], "none");
        let body = build_run_turn_body("local", "qwen3.5-9b", None, &native, &[], None, true, false);
        assert!(body.get("reasoning_effort").is_none());
    }

    #[test]
    fn agent_team_native_messages_replay_thinking_only_when_enabled() {
        // Agent Team 的历史是从库里重建的扁平消息（build_chat_history），思考
        // 回放走的就是这里。Anthropic 用原始块（含签名），OpenAI 系用 reasoning_content。
        let block = serde_json::json!({"type": "thinking", "thinking": "上次想过", "signature": "sig-1"});
        let mut assistant = msg_with_blocks("assistant", "上次的回复", vec![block.clone()]);
        assistant.thinking = Some("上次想过".to_string());
        let messages = vec![msg("user", "用户提问"), assistant];

        // 关着：只剩文本，不带任何思考
        let off = build_native_messages("anthropic", &messages, false);
        assert_eq!(off[1]["content"], "上次的回复");

        // 开着：思考块原样在前，文本在后
        let on = build_native_messages("anthropic", &messages, true);
        assert_eq!(on[1]["content"][0], block);
        assert_eq!(on[1]["content"][1]["text"], "上次的回复");

        // OpenAI 系：assistant 带 reasoning_content
        let deepseek = build_native_messages("deepseek", &messages, true);
        assert_eq!(deepseek[1]["reasoning_content"], "上次想过");
        let deepseek_off = build_native_messages("deepseek", &messages, false);
        assert!(deepseek_off[1].get("reasoning_content").is_none());

        // 不支持这个用法的服务商：开关打开也不动
        let openai = build_native_messages("openai", &messages, true);
        assert!(openai[1].get("reasoning_content").is_none());
    }

    #[test]
    fn agent_team_tool_round_replays_the_raw_anthropic_blocks_verbatim() {
        // 交错思考时，助手消息里是“思考块、tool_use、思考块、tool_use”的顺序；
        // 原样把模型那一轮返回的 content 数组放回去，顺序才不会被打乱。
        let calls = vec![PendingToolCall {
            id: "call_1".to_string(),
            name: "demo".to_string(),
            arguments: serde_json::json!({"a": 1}),
        }];
        let results = vec![serde_json::json!({"ok": true})];
        let raw = vec![
            serde_json::json!({"type": "thinking", "thinking": "先想", "signature": "s1"}),
            serde_json::json!({"type": "tool_use", "id": "call_1", "name": "demo", "input": {"a": 1}}),
        ];

        let mut native = vec![];
        append_tool_round("anthropic", &mut native, &calls, &results, Some(&raw));
        assert_eq!(native[0]["content"], serde_json::json!(raw), "必须原样回放，不得重排");
        assert_eq!(native[1]["role"], "user", "工具结果紧随其后");
        assert_eq!(native[1]["content"][0]["type"], "tool_result");

        // 没有原始块时回退到只拼 tool_use（老行为，给思考关掉的场景用）
        let mut fallback = vec![];
        append_tool_round("anthropic", &mut fallback, &calls, &results, None);
        assert_eq!(fallback[0]["content"][0]["type"], "tool_use");
    }

    #[test]
    fn agent_team_text_reply_carries_thinking_when_enabled() {
        let thinking = TurnThinking {
            text: Some("想过了".to_string()),
            blocks: vec![serde_json::json!({"type": "thinking", "thinking": "想过了", "signature": "s"})],
            raw_blocks: None,
        };

        let mut native = vec![];
        append_text_reply("anthropic", &mut native, "回复", Some(&thinking), true);
        assert_eq!(native[0]["content"][0]["type"], "thinking");
        assert_eq!(native[0]["content"][0]["signature"], "s");
        assert_eq!(native[0]["content"][1]["text"], "回复");

        // 开关关着：不插入思考块（同一个 TurnThinking 也不发）
        let mut off = vec![];
        append_text_reply("anthropic", &mut off, "回复", Some(&thinking), false);
        assert_eq!(off[0]["content"].as_array().expect("block array").len(), 1);

        // OpenAI 系：回放成 reasoning_content
        let mut deepseek = vec![];
        append_text_reply("deepseek", &mut deepseek, "回复", Some(&thinking), true);
        assert_eq!(deepseek[0]["reasoning_content"], "想过了");
        assert_eq!(deepseek[0]["content"], "回复");

        // 不支持这个用法的服务商（开关开着也不发）：OpenAI/Mistral 这类严格实现
        // 会因为未知字段报错，不能把开关当成“对所有服务商都生效”
        let mut strict = vec![];
        append_text_reply("openai", &mut strict, "回复", Some(&thinking), true);
        assert!(strict[0].get("reasoning_content").is_none());
        assert_eq!(strict[0]["content"], "回复");
    }

    #[test]
    fn agent_team_run_turn_body_matches_the_chat_path_rules() {
        let messages = vec![msg("user", "hi")];
        let native = build_native_messages("anthropic", &messages, true);

        // 思考开启 + 回传开启：adaptive + drop_block（前缀漂移降级而不是 400）
        let body = build_run_turn_body("anthropic", "claude-opus-4-8", None, &native, &[], None, true, true);
        assert_eq!(body["thinking"]["type"], "adaptive");
        assert_eq!(body["thinking"]["block_binding"]["prefix_mismatch_behavior"], "drop_block");

        // 回传关着：不带 block_binding（那个字段要 beta 头才被接受）
        let body = build_run_turn_body("anthropic", "claude-opus-4-8", None, &native, &[], None, true, false);
        assert!(body["thinking"].get("block_binding").is_none());

        // 老模型仍然走 enabled + budget_tokens
        let body = build_run_turn_body("anthropic", "claude-3-5-sonnet", None, &native, &[], None, true, true);
        assert_eq!(body["thinking"]["type"], "enabled");

        // OpenAI 系：各家开启保留思考的额外参数只在回传开关打开时发
        let native = build_native_messages("zhipu", &messages, true);
        let body = build_run_turn_body("zhipu", "glm-5", None, &native, &[], None, false, true);
        assert_eq!(body["thinking"]["clear_thinking"], false);
        // 两个开关都关着时要显式禁用：GLM-5 默认开启思考，不发参数等于继续思考
        let body = build_run_turn_body("zhipu", "glm-5", None, &native, &[], None, false, false);
        assert_eq!(body["thinking"]["type"], "disabled");
    }

    fn image_message() -> ChatMessage {
        ChatMessage {
            id: "1".into(), role: "user".into(), content: "what is this".into(),
            timestamp: 0, error: None,
            images: vec![ImageAttachment { data: "AAAA".into(), media_type: "image/png".into() }],
            videos: vec![],
            thinking: None,
            thinking_blocks: None,
            token_usage: None,
            tool_calls: None,
        }
    }

    #[test]
    fn openai_compatible_image_url_is_nested_under_url_object() {
        let messages = vec![image_message()];
        // 除了 Mistral 之外，每家"OpenAI 兼容"的 provider（DeepSeek、SiliconFlow、
        // Zhipu 的 OpenAI 兼容端点、Aliyun、Baidu、Doubao、Moonshot、MiniMax……）
        // 都期望标准 OpenAI 的 `image_url: {"url": "data:..."}` 对象形状。
        for provider in ["openai", "deepseek", "siliconflow", "zhipu", "aliyun", "moonshot"] {
            let body = build_stream_request_body(provider, "some-model", &messages, &[], false, None, false);
            let image_url = &body["messages"][0]["content"][1]["image_url"];
            assert!(image_url.is_object(), "{provider}: image_url should be an object with a `url` key, got {image_url:?}");
            assert_eq!(image_url["url"], "data:image/png;base64,AAAA");
        }
    }

    #[test]
    fn mistral_image_url_is_a_bare_data_uri_string_not_an_object() {
        // Mistral 的 Chat Completions API 把 data URI 直接当作 `image_url`
        // 的值——已经对照 docs.mistral.ai/capabilities/vision 确认过。
        // 这里如果发嵌套对象形状，服务端会解析失败。
        let messages = vec![image_message()];
        let body = build_stream_request_body("mistral", "pixtral-large-latest", &messages, &[], false, None, false);
        let image_url = &body["messages"][0]["content"][1]["image_url"];
        assert!(image_url.is_string(), "mistral: image_url should be a bare string, got {image_url:?}");
        assert_eq!(image_url, "data:image/png;base64,AAAA");
    }

    fn sample_call() -> PendingToolCall {
        PendingToolCall {
            id: "call_1".to_string(),
            name: "get_weather".to_string(),
            arguments: serde_json::json!({ "city": "SF" }),
        }
    }

    #[test]
    fn append_tool_round_anthropic_batches_tool_use_and_tool_result_into_one_pair_of_messages() {
        let mut native = vec![serde_json::json!({ "role": "user", "content": "what's the weather in SF?" })];
        let calls = vec![sample_call()];
        let results = vec![serde_json::json!({ "temp": 70 })];
        append_tool_round("anthropic", &mut native, &calls, &results, None);

        assert_eq!(native.len(), 3, "original message + 1 assistant tool_use msg + 1 user tool_result msg");
        assert_eq!(native[1]["role"], "assistant");
        assert_eq!(native[1]["content"][0]["type"], "tool_use");
        assert_eq!(native[1]["content"][0]["id"], "call_1");
        assert_eq!(native[2]["role"], "user");
        assert_eq!(native[2]["content"][0]["type"], "tool_result");
        assert_eq!(native[2]["content"][0]["tool_use_id"], "call_1");
    }

    #[test]
    fn append_tool_round_google_appends_model_function_call_then_function_response() {
        let mut native = vec![serde_json::json!({ "role": "user", "parts": [{ "text": "what's the weather in SF?" }] })];
        let calls = vec![sample_call()];
        let results = vec![serde_json::json!({ "temp": 70 })];
        append_tool_round("google", &mut native, &calls, &results, None);

        assert_eq!(native[1]["role"], "model");
        assert_eq!(native[1]["parts"][0]["functionCall"]["name"], "get_weather");
        // Gemini REST API 拒绝把 "function" 当作 role——functionResponse
        // 部分必须用 "user"（见 append_tool_round 的 google 分支）。
        assert_eq!(native[2]["role"], "user");
        assert_eq!(native[2]["parts"][0]["functionResponse"]["name"], "get_weather");
    }

    #[test]
    fn append_tool_round_openai_appends_assistant_tool_calls_then_one_tool_message_per_result() {
        let mut native = vec![serde_json::json!({ "role": "user", "content": "what's the weather in SF?" })];
        let calls = vec![sample_call()];
        let results = vec![serde_json::json!({ "temp": 70 })];
        append_tool_round("openai", &mut native, &calls, &results, None);

        assert_eq!(native[1]["role"], "assistant");
        assert_eq!(native[1]["tool_calls"][0]["id"], "call_1");
        assert_eq!(native[2]["role"], "tool");
        assert_eq!(native[2]["tool_call_id"], "call_1");
    }

    #[test]
    fn build_native_messages_matches_provider_shapes() {
        let messages = vec![
            ChatMessage { id: "0".into(), role: "system".into(), content: "be nice".into(), timestamp: 0, error: None, images: vec![], videos: vec![], thinking: None, thinking_blocks: None, token_usage: None, tool_calls: None },
            ChatMessage { id: "1".into(), role: "user".into(), content: "hi".into(), timestamp: 0, error: None, images: vec![], videos: vec![], thinking: None, thinking_blocks: None, token_usage: None, tool_calls: None },
            ChatMessage { id: "2".into(), role: "assistant".into(), content: "hello".into(), timestamp: 0, error: None, images: vec![], videos: vec![], thinking: None, thinking_blocks: None, token_usage: None, tool_calls: None },
        ];

        let anthropic = build_native_messages("anthropic", &messages, false);
        assert_eq!(anthropic.len(), 2, "system message excluded, carried separately");
        assert_eq!(anthropic[1]["role"], "assistant");
        assert_eq!(anthropic[1]["content"], "hello");

        let google = build_native_messages("google", &messages, false);
        assert_eq!(google[1]["role"], "model");
        assert_eq!(google[1]["parts"][0]["text"], "hello");

        let openai = build_native_messages("openai", &messages, false);
        assert_eq!(openai.len(), 3, "openai keeps the system message inline");
    }

    #[test]
    fn append_text_reply_uses_model_role_for_google_and_assistant_for_others() {
        let mut native = vec![];
        append_text_reply("google", &mut native, "done", None, false);
        assert_eq!(native[0]["role"], "model");
        assert_eq!(native[0]["parts"][0]["text"], "done");

        let mut native = vec![];
        append_text_reply("anthropic", &mut native, "done", None, false);
        assert_eq!(native[0]["role"], "assistant");
        // 统一用 content block 数组：带思考时要在文本前插思考块，形状必须一致
        assert_eq!(native[0]["content"][0]["type"], "text");
        assert_eq!(native[0]["content"][0]["text"], "done");
    }

    // -----------------------------------------------------------------
    // -----------------------------------------------------------------
    // 常规聊天流程（不是上面用 `append_tool_round` 的 Workspace Agent 循环）在
    // MCP 工具调用之后发给模型的续写请求，现在也是流式的。下面这些测试用真实的
    // 本地 HTTP 服务器充当 provider，配合真实的 MCP 工具结果（而不是手写的
    // 测试夹具），来证明工具的输出确实以模型期望的形状发到了网络上，并且
    // 模型的最终回复能一段一段正确地流回来。
    // -----------------------------------------------------------------
    /// 极简的 HTTP/1.1 服务器，用来充当 OpenAI 兼容端点。依次接受
    /// `responses.len()` 个连接，捕获每个请求解析后的 JSON body，并回复
    /// 对应的预置 JSON 响应。
    async fn mock_llm_server(responses: Vec<serde_json::Value>) -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock server");
        let addr = listener.local_addr().expect("local_addr");
        let captured: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_clone = captured.clone();

        tokio::spawn(async move {
            for response in responses {
                let (mut socket, _) = match listener.accept().await {
                    Ok(v) => v,
                    Err(_) => return,
                };

                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let headers_end = loop {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break None;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break Some(pos);
                    }
                };
                let Some(headers_end) = headers_end else { continue };

                let header_str = String::from_utf8_lossy(&buf[..headers_end]).to_string();
                let content_length: usize = header_str
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            v.trim().parse().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);

                let mut body = buf[headers_end + 4..].to_vec();
                while body.len() < content_length {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    body.extend_from_slice(&chunk[..n]);
                }

                if let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(&body) {
                    captured_clone.lock().await.push(parsed);
                }

                let resp_str = response.to_string();
                let http_response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_str.as_bytes().len(),
                    resp_str
                );
                let _ = socket.write_all(http_response.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });

        (format!("http://{}", addr), captured)
    }

    #[test]
    fn memory_prompt_preserves_system_for_every_provider() {
        let mut messages=vec![msg("system","原始用户规则"),msg("user","回忆偏好")];
        append_memory_prompt(&mut messages,"记忆参考内容".into());
        for provider in ["openai","anthropic","google"] {
            let body=build_stream_request_body(provider,"test-model",&messages,&crate::memory::tool_defs(),false,None,false).to_string();
            assert!(body.contains("原始用户规则"),"{provider}");
            assert!(body.contains("记忆参考内容"),"{provider}");
            assert!(body.contains("memory_search"),"{provider}");
        }
    }

    #[tokio::test]
    async fn memory_auto_compaction_preserves_recent_turns_and_previous_summary() {
        let (url,captured)=mock_llm_server(vec![serde_json::json!({"choices":[{"message":{"content":"保留决策：预算 500 元，下一步确认行程。"}}]})]).await;
        let mut messages=vec![msg("system","此前摘要：预算 500 元")];
        for i in 0..12 { let mut m=msg(if i%2==0 {"user"} else {"assistant"},&format!("第 {i} 轮行程安排"));m.timestamp=i+1;messages.push(m); }
        let original=messages.clone();
        let summary=auto_compact_messages("local","test","",&url,&messages,160,&CancellationToken::new()).await.unwrap().unwrap();
        let active=apply_context_compaction(messages,&summary);
        assert_eq!(active.iter().filter(|m|m.role!="system").count(),6);
        assert_eq!(active.last().unwrap().content,original.last().unwrap().content);
        assert!(active[0].content.contains("保留决策"));
        assert_eq!(original.len(),13);
        let requests=captured.lock().await;
        let request=requests[0].to_string();
        assert!(request.contains("此前摘要"));
        assert!(!request.contains("第 11 轮"));
    }

    #[tokio::test]
    async fn memory_auto_compaction_handles_one_oversized_message_before_nine_turns() {
        let (url, captured) = mock_llm_server(vec![serde_json::json!({
            "choices": [{ "message": { "content": "压缩摘要保留：超长材料暗号海豚-418。" } }]
        })]).await;
        let mut messages = vec![msg("system", "保留系统规则")];
        let mut long = msg("user", &format!("{}\n超长材料暗号：海豚-418。", "重复材料。".repeat(900)));
        long.timestamp = 1;
        messages.push(long);
        let mut assistant = msg("assistant", "已收到超长材料"); assistant.timestamp = 2; messages.push(assistant);
        let mut latest = msg("user", "请继续处理刚才的材料"); latest.timestamp = 3; messages.push(latest.clone());
        let summary = auto_compact_messages("local", "test", "", &url, &messages, 1000, &CancellationToken::new()).await.unwrap().unwrap();
        let active = apply_context_compaction(messages, &summary);
        assert_eq!(active.iter().filter(|m| m.role != "system").count(), 1);
        assert_eq!(active.last().unwrap().content, latest.content);
        assert!(active[0].content.contains("海豚-418"));
        assert!(captured.lock().await[0].to_string().contains("海豚-418"));
    }

    // ---- 流式续写：下面的测试用真实的本地 SSE 服务器验证 `run_streaming_request` ----

    /// 读出一个 HTTP 请求的 JSON body（SSE mock 服务器共用）。
    async fn read_mock_request(socket: &mut tokio::net::TcpStream) -> Option<serde_json::Value> {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let headers_end = loop {
            let n = socket.read(&mut chunk).await.unwrap_or(0);
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
        };
        let header_str = String::from_utf8_lossy(&buf[..headers_end]).to_string();
        let content_length: usize = header_str
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                if k.trim().eq_ignore_ascii_case("content-length") { v.trim().parse().ok() } else { None }
            })
            .unwrap_or(0);
        let mut body = buf[headers_end + 4..].to_vec();
        while body.len() < content_length {
            let n = socket.read(&mut chunk).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..n]);
        }
        serde_json::from_slice(&body).ok()
    }

    /// 流式（SSE）mock 服务器：每个连接按脚本依次写出若干个分片（分片之间留一点
    /// 间隔，让客户端真的分多次读到），然后关闭连接。同时捕获每个请求的 JSON body。
    async fn mock_sse_server(scripts: Vec<Vec<Vec<u8>>>) -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind mock sse server");
        let addr = listener.local_addr().expect("local_addr");
        let captured: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_clone = captured.clone();
        tokio::spawn(async move {
            for script in scripts {
                let Ok((mut socket, _)) = listener.accept().await else { return };
                if let Some(body) = read_mock_request(&mut socket).await {
                    captured_clone.lock().await.push(body);
                }
                let _ = socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n")
                    .await;
                for chunk in script {
                    let _ = socket.write_all(&chunk).await;
                    let _ = socket.flush().await;
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                let _ = socket.shutdown().await;
            }
        });
        (format!("http://{}", addr), captured)
    }

    /// 发出第一个分片后就不再写任何数据、也不关闭连接的服务器，用来模拟"模型还在想"。
    async fn mock_stalling_sse_server(first_chunk: Vec<u8>) -> String {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind stalling server");
        let addr = listener.local_addr().expect("local_addr");
        tokio::spawn(async move {
            let Ok((mut socket, _)) = listener.accept().await else { return };
            let _ = read_mock_request(&mut socket).await;
            let _ = socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n")
                .await;
            let _ = socket.write_all(&first_chunk).await;
            let _ = socket.flush().await;
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        format!("http://{}", addr)
    }

    /// 每个事件一个分片：`data: ...\n\n`。
    fn sse_chunks(events: &[&str]) -> Vec<Vec<u8>> {
        events.iter().map(|event| format!("{event}\n\n").into_bytes()).collect()
    }

    async fn collect_turn(provider: &str, url: &str, body: &serde_json::Value) -> (StreamedTurn, Vec<TurnDelta>) {
        let mut deltas: Vec<TurnDelta> = Vec::new();
        let mut on_delta = |delta: TurnDelta| deltas.push(delta);
        let result = run_streaming_request(provider, url, body, "test-key", 0, 0, &CancellationToken::new(), &mut on_delta).await;
        match result {
            Ok(StreamedTurnEnd::Finished(turn)) => (turn, deltas),
            other => panic!("expected a finished turn, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn streaming_request_collects_text_tool_calls_and_usage_for_openai_shape() {
        let (url, captured) = mock_sse_server(vec![sse_chunks(&[
            r#"data: {"choices":[{"delta":{"content":"我先算一下。"}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"demo_calculator","arguments":""}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"a\":3,"}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"b\":4}"}}]}}]}"#,
            r#"data: {"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}"#,
            "data: [DONE]",
        ])])
        .await;

        let body = serde_json::json!({ "model": "m", "stream": true });
        let (turn, deltas) = collect_turn("custom", &url, &body).await;

        assert_eq!(deltas, vec![TurnDelta::Text("我先算一下。".into())]);
        assert_eq!(turn.text, "我先算一下。", "模型随工具调用一起说的话必须保留下来");
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].id, "call_1");
        assert_eq!(turn.tool_calls[0].function.name, "demo_calculator");
        assert_eq!(turn.tool_calls[0].function.arguments, "{\"a\":3,\"b\":4}");
        assert_eq!(turn.usage, Some(TokenUsage { prompt_tokens: 10, completion_tokens: 5, total_tokens: 15 }));
        assert_eq!(captured.lock().await[0], body, "请求体必须原样发给服务器");
    }

    #[tokio::test]
    async fn streaming_request_does_not_garble_a_multibyte_char_split_across_network_chunks() {
        let line = r#"data: {"choices":[{"delta":{"content":"你好世界"}}]}"#.to_string() + "\n\n";
        let bytes = line.into_bytes();
        // 在"好"的 3 个字节中间切开，模拟一个汉字被拆在两个网络分片之间。
        let good = "好".as_bytes();
        let at = bytes.windows(good.len()).position(|w| w == good).expect("find 好") + 1;
        let (url, _) = mock_sse_server(vec![vec![
            bytes[..at].to_vec(),
            bytes[at..].to_vec(),
            b"data: [DONE]\n\n".to_vec(),
        ]])
        .await;

        let (turn, deltas) = collect_turn("custom", &url, &serde_json::json!({})).await;

        assert_eq!(turn.text, "你好世界");
        assert!(!turn.text.contains('\u{FFFD}'), "不能出现乱码替换符");
        assert_eq!(deltas, vec![TurnDelta::Text("你好世界".into())]);
    }

    #[tokio::test]
    async fn streaming_request_parses_anthropic_text_and_tool_use() {
        let (url, _) = mock_sse_server(vec![sse_chunks(&[
            r#"event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            r#"event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"让我算一下。"}}"#,
            r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"demo_calculator","input":{}}}"#,
            r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"a\":1"}}"#,
            r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":",\"b\":2}"}}"#,
            r#"event: message_stop
data: {"type":"message_stop"}"#,
        ])])
        .await;

        let (turn, _) = collect_turn("anthropic", &url, &serde_json::json!({})).await;

        assert_eq!(turn.text, "让我算一下。");
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].id, "toolu_1");
        assert_eq!(turn.tool_calls[0].function.arguments, "{\"a\":1,\"b\":2}");
    }

    #[tokio::test]
    async fn streaming_request_collects_anthropic_usage_from_start_and_delta_events() {
        // Anthropic 的用量拆在 message_start（输入，含缓存读写）和 message_delta
        // （累计输出）两帧里，必须合并；否则界面上 Claude 的 token 计数永远是 0。
        let (url, _) = mock_sse_server(vec![sse_chunks(&[
            r#"data: {"type":"message_start","message":{"usage":{"input_tokens":100,"cache_creation_input_tokens":20,"cache_read_input_tokens":30,"output_tokens":1}}}"#,
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"好"}}"#,
            r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":42}}"#,
            r#"data: {"type":"message_stop"}"#,
        ])])
        .await;

        let (turn, _) = collect_turn("anthropic", &url, &serde_json::json!({})).await;

        assert_eq!(
            turn.usage,
            Some(TokenUsage { prompt_tokens: 150, completion_tokens: 42, total_tokens: 192 }),
            "输入侧要把 input + cache_creation + cache_read 加起来"
        );
    }

    #[tokio::test]
    async fn streaming_request_collects_gemini_usage_metadata_without_dropping_the_last_text() {
        // Gemini 把 usageMetadata 和最后一段正文放在同一帧里，用量解析不能把它吞掉。
        let (url, _) = mock_sse_server(vec![sse_chunks(&[
            r#"data: {"candidates":[{"content":{"parts":[{"text":"结论"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":12,"candidatesTokenCount":7,"totalTokenCount":19}}"#,
        ])])
        .await;

        let (turn, deltas) = collect_turn("google", &url, &serde_json::json!({})).await;

        assert_eq!(turn.text, "结论");
        assert_eq!(deltas, vec![TurnDelta::Text("结论".into())]);
        assert_eq!(
            turn.usage,
            Some(TokenUsage { prompt_tokens: 12, completion_tokens: 7, total_tokens: 19 })
        );
    }

    #[tokio::test]
    async fn streaming_request_forwards_gemini_thought_parts_as_thinking() {
        // includeThoughts 打开后，思考摘要带 `thought: true`，不能混进正文。
        let (url, _) = mock_sse_server(vec![sse_chunks(&[
            r#"data: {"candidates":[{"content":{"parts":[{"text":"先想想","thought":true}]}}]}"#,
            r#"data: {"candidates":[{"content":{"parts":[{"text":"答案"}]}}]}"#,
        ])])
        .await;

        let (turn, deltas) = collect_turn("google", &url, &serde_json::json!({})).await;

        assert_eq!(turn.text, "答案");
        assert_eq!(
            deltas,
            vec![TurnDelta::Thinking("先想想".into()), TurnDelta::Text("答案".into())]
        );
    }

    #[tokio::test]
    async fn streaming_request_keeps_gemini_calls_that_arrive_in_separate_chunks_apart() {
        // Gemini 每个 chunk 里的 part 序号都从 0 开始；不能因此把两个调用的参数拼到一起。
        // 这个流也没有任何结束信号，靠连接关闭收尾。
        let (url, _) = mock_sse_server(vec![sse_chunks(&[
            r#"data: {"candidates":[{"content":{"parts":[{"text":"先查两个。"}]}}]}"#,
            r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"tool_a","args":{"x":1}}}]}}]}"#,
            r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"tool_b","args":{"y":2}}}]}}]}"#,
        ])])
        .await;

        let (turn, _) = collect_turn("google", &url, &serde_json::json!({})).await;

        assert_eq!(turn.text, "先查两个。");
        assert_eq!(turn.tool_calls.len(), 2);
        assert_eq!(turn.tool_calls[0].function.name, "tool_a");
        assert_eq!(turn.tool_calls[0].function.arguments, "{\"x\":1}");
        assert_eq!(turn.tool_calls[1].function.name, "tool_b");
        assert_eq!(turn.tool_calls[1].function.arguments, "{\"y\":2}");
    }

    #[tokio::test]
    async fn streaming_request_turns_empty_tool_arguments_into_an_empty_object() {
        let (url, _) = mock_sse_server(vec![sse_chunks(&[
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"no_args_tool","arguments":""}}]}}]}"#,
            "data: [DONE]",
        ])])
        .await;

        let (turn, _) = collect_turn("custom", &url, &serde_json::json!({})).await;

        assert_eq!(turn.tool_calls[0].function.arguments, "{}");
    }

    #[tokio::test]
    async fn streaming_request_forwards_thinking_separately_and_flags_it() {
        let (url, _) = mock_sse_server(vec![sse_chunks(&[
            r#"data: {"choices":[{"delta":{"reasoning_content":"先想一想"}}]}"#,
            "data: [DONE]",
        ])])
        .await;

        let (turn, deltas) = collect_turn("custom", &url, &serde_json::json!({})).await;

        assert_eq!(deltas, vec![TurnDelta::Thinking("先想一想".into())]);
        assert!(turn.saw_thinking);
        assert!(turn.text.is_empty(), "思考内容不能混进正文");
    }

    #[tokio::test]
    async fn streaming_request_returns_cancelled_when_stopped_mid_stream() {
        let first = format!("data: {}\n\n", r#"{"choices":[{"delta":{"content":"写到一半"}}]}"#).into_bytes();
        let url = mock_stalling_sse_server(first).await;
        let cancel = CancellationToken::new();
        let canceller = cancel.clone();
        let mut deltas: Vec<TurnDelta> = Vec::new();
        let mut on_delta = |delta: TurnDelta| {
            deltas.push(delta);
            canceller.cancel(); // 用户在收到第一段文字之后点了"停止"
        };
        let body = serde_json::json!({ "stream": true });
        let run = run_streaming_request("custom", &url, &body, "test-key", 0, 0, &cancel, &mut on_delta);

        let result = tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("点停止后必须及时返回，而不是等到服务器关闭连接");

        assert!(matches!(result, Ok(StreamedTurnEnd::Cancelled)), "{:?}", result);
        assert_eq!(deltas, vec![TurnDelta::Text("写到一半".into())]);
    }

    #[test]
    fn accumulate_tool_deltas_merges_fragments_and_splits_calls_with_different_ids() {
        let delta = |index, id: Option<&str>, name: Option<&str>, fragment: Option<&str>| ToolCallDelta {
            index,
            id: id.map(str::to_string),
            name: name.map(str::to_string),
            arguments_fragment: fragment.map(str::to_string),
        };
        let mut acc = std::collections::BTreeMap::new();
        // 同一个 index 的后续片段不带 id；个别 provider 会在每个片段里重复同一个 id，也不能被拆开。
        accumulate_tool_deltas(&mut acc, vec![delta(0, Some("a"), Some("first"), Some("{\"k\":"))]);
        accumulate_tool_deltas(&mut acc, vec![delta(0, None, None, Some("1"))]);
        accumulate_tool_deltas(&mut acc, vec![delta(0, Some("a"), None, Some("}"))]);
        // 同一个 index 上换了 id，是另一个调用。
        accumulate_tool_deltas(&mut acc, vec![delta(0, Some("b"), Some("second"), Some("{}"))]);

        let calls = finish_tool_calls(acc);
        assert_eq!(calls.len(), 2);
        assert_eq!((calls[0].id.as_str(), calls[0].function.name.as_str(), calls[0].function.arguments.as_str()), ("a", "first", "{\"k\":1}"));
        assert_eq!((calls[1].id.as_str(), calls[1].function.name.as_str(), calls[1].function.arguments.as_str()), ("b", "second", "{}"));
    }

    #[test]
    fn add_usage_sums_every_round_of_a_reply() {
        let mut total = None;
        add_usage(&mut total, None);
        assert_eq!(total, None);
        add_usage(&mut total, Some(TokenUsage { prompt_tokens: 10, completion_tokens: 5, total_tokens: 15 }));
        add_usage(&mut total, Some(TokenUsage { prompt_tokens: 30, completion_tokens: 8, total_tokens: 38 }));
        assert_eq!(total, Some(TokenUsage { prompt_tokens: 40, completion_tokens: 13, total_tokens: 53 }));
    }

    #[test]
    fn enforce_round_tool_budget_keeps_the_newest_results_and_elides_older_ones() {
        let call = |id: &str| ToolCall { id: id.into(), function: ToolFunction { name: "baiyu_file_write".into(), arguments: "{}".into() } };
        let big = |tag: &str| serde_json::json!({ "content": format!("{}{}", tag, "x".repeat(30_000)) });
        let mut rounds = vec![
            ToolRound { text: String::new(), calls: vec![call("old")], results: vec![big("OLD")] },
            ToolRound { text: String::new(), calls: vec![call("new")], results: vec![big("NEW")] },
        ];

        enforce_round_tool_budget(&mut rounds);

        assert!(rounds[1].results[0].to_string().contains("NEW"), "最近一轮的结果要完整保留");
        assert_eq!(rounds[0].results[0]["_truncated"], true, "超出预算时较早的结果要退化成元信息");
        assert_eq!(rounds[0].results[0]["tool"], "baiyu_file_write");
    }

    // ---- 续写请求体：每家 provider 的形状 ----

    fn sample_round(text: &str) -> ToolRound {
        ToolRound {
            text: text.to_string(),
            calls: vec![ToolCall {
                id: "call_1".into(),
                function: ToolFunction { name: "demo_calculator".into(), arguments: "{\"a\":3,\"b\":4}".into() },
            }],
            results: vec![serde_json::json!({ "result": 7.0 })],
        }
    }

    #[test]
    fn continuation_body_openai_shape_is_streaming_and_replays_the_models_own_words() {
        let original = vec![msg("user", "3加4等于多少")];
        let body = build_continuation_body("custom", "m", &original, &[sample_round("我来算一下。")], &[], &[], Some(512), false, false);

        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert_eq!(body["max_tokens"], 512);
        let messages = body["messages"].as_array().unwrap();
        let assistant = messages.iter().find(|m| m["role"] == "assistant").unwrap();
        assert_eq!(assistant["content"], "我来算一下。", "模型随工具调用说的话要放回它自己那条消息里");
        assert_eq!(assistant["tool_calls"][0]["id"], "call_1");
        let tool = messages.iter().find(|m| m["role"] == "tool").unwrap();
        assert_eq!(tool["tool_call_id"], "call_1");
        assert!(body.get("tool_choice").is_none());

        // 模型这一轮没说话：content 必须是 null，而不是空字符串。
        let silent = build_continuation_body("custom", "m", &original, &[sample_round("  ")], &[], &[], None, false, false);
        let assistant = silent["messages"].as_array().unwrap().iter().find(|m| m["role"] == "assistant").unwrap().clone();
        assert!(assistant["content"].is_null());
    }

    #[test]
    fn continuation_body_force_final_forbids_tools_for_every_provider() {
        let original = vec![msg("user", "hi")];
        let rounds = [sample_round("")];

        let openai = build_continuation_body("custom", "m", &original, &rounds, &[], &[], None, false, true);
        assert_eq!(openai["tool_choice"], "none");
        assert!(openai["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().contains("工具调用次数已达上限"));

        let anthropic = build_continuation_body("anthropic", "claude", &original, &rounds, &[], &[], None, false, true);
        assert_eq!(anthropic["tool_choice"]["type"], "none");

        let google = build_continuation_body("google", "gemini", &original, &rounds, &[], &[], None, false, true);
        assert_eq!(google["toolConfig"]["functionCallingConfig"]["mode"], "NONE");
    }

    #[test]
    fn continuation_body_anthropic_puts_the_text_block_before_tool_use_and_streams() {
        let original = vec![msg("system", "你是助手"), msg("user", "算一下")];
        let body = build_continuation_body("anthropic", "claude", &original, &[sample_round("我来算一下。")], &[], &[], None, false, false);

        assert_eq!(body["stream"], true);
        assert_eq!(body["system"][0]["text"], "你是助手");
        let messages = body["messages"].as_array().unwrap();
        let assistant = messages.iter().rev().find(|m| m["role"] == "assistant").unwrap();
        assert_eq!(assistant["content"][0]["type"], "text");
        assert_eq!(assistant["content"][0]["text"], "我来算一下。");
        assert_eq!(assistant["content"][1]["type"], "tool_use");
        assert_eq!(assistant["content"][1]["id"], "call_1");
        let result_message = messages.last().unwrap();
        assert_eq!(result_message["role"], "user");
        assert_eq!(result_message["content"][0]["type"], "tool_result");

        // 这一轮没说话：不能出现空文本块（Anthropic 会拒收）。
        let silent = build_continuation_body("anthropic", "claude", &original, &[sample_round("")], &[], &[], None, false, false);
        let assistant = silent["messages"].as_array().unwrap().iter().rev().find(|m| m["role"] == "assistant").unwrap().clone();
        assert_eq!(assistant["content"].as_array().unwrap().len(), 1);
        assert_eq!(assistant["content"][0]["type"], "tool_use");
    }

    #[test]
    fn continuation_body_google_replays_text_then_function_call_and_has_no_stream_field() {
        let original = vec![msg("user", "算一下")];
        let body = build_continuation_body("google", "gemini", &original, &[sample_round("我来算一下。")], &[], &[], None, false, false);

        // Gemini 靠 URL（streamGenerateContent）区分流式，请求体里没有 stream 字段。
        assert!(body.get("stream").is_none());
        let contents = body["contents"].as_array().unwrap();
        let model_turn = contents.iter().rev().find(|c| c["role"] == "model").unwrap();
        assert_eq!(model_turn["parts"][0]["text"], "我来算一下。");
        assert_eq!(model_turn["parts"][1]["functionCall"]["name"], "demo_calculator");
        assert_eq!(contents.last().unwrap()["parts"][0]["functionResponse"]["name"], "demo_calculator");
        assert!(build_url("google", "", "gemini", true).contains("streamGenerateContent?alt=sse"));
    }

    // ---- 续写请求和首轮请求保持一致：历史附件、思考配置 ----

    fn user_with_image_and_video() -> ChatMessage {
        let mut m = msg("user", "分析这张图");
        m.images = vec![ImageAttachment { data: "AAAA".into(), media_type: "image/png".into() }];
        m.videos = vec![VideoAttachment { data: "BBBB".into(), media_type: "video/mp4".into() }];
        m
    }

    #[test]
    fn continuation_keeps_history_images_for_every_provider_shape() {
        let original = vec![user_with_image_and_video()];
        let rounds = [sample_round("")];

        let openai = build_continuation_body("custom", "m", &original, &rounds, &[], &[], None, false, false);
        let user = &openai["messages"][0];
        assert_eq!(user["content"][1]["type"], "image_url");
        assert!(user["content"][1]["image_url"]["url"].as_str().unwrap().starts_with("data:image/png;base64,AAAA"));

        // Mistral 的 image_url 是字符串而不是对象，续写也必须保持这个形状
        let mistral = build_continuation_body("mistral", "m", &original, &rounds, &[], &[], None, false, false);
        assert!(mistral["messages"][0]["content"][1]["image_url"].is_string());

        let anthropic = build_continuation_body("anthropic", "claude", &original, &rounds, &[], &[], None, false, false);
        assert_eq!(anthropic["messages"][0]["content"][0]["type"], "image");
        assert_eq!(anthropic["messages"][0]["content"][0]["source"]["data"], "AAAA");

        let google = build_continuation_body("google", "gemini", &original, &rounds, &[], &[], None, false, false);
        let parts = &google["contents"][0]["parts"];
        assert!(parts.as_array().unwrap().iter().any(|p| p["inline_data"]["mime_type"] == "image/png"));
        assert!(parts.as_array().unwrap().iter().any(|p| p["inline_data"]["mime_type"] == "video/mp4"), "Gemini 的视频也要保留");
    }

    #[test]
    fn continuation_applies_the_thinking_switch_like_the_first_request() {
        let original = vec![msg("user", "hi")];
        let rounds = [sample_round("")];

        // 本地/custom：关闭思考时必须显式发 reasoning_effort=none，续写也一样
        let off = build_continuation_body("local", "qwen", &original, &rounds, &[], &[], None, false, false);
        assert_eq!(off["reasoning_effort"], "none");
        let on = build_continuation_body("local", "qwen", &original, &rounds, &[], &[], None, true, false);
        assert!(on.get("reasoning_effort").is_none());

        let silicon = build_continuation_body("siliconflow", "qwen", &original, &rounds, &[], &[], None, true, false);
        assert_eq!(silicon["enable_thinking"], true);
        assert!(silicon["thinking_budget"].is_number());

        let google = build_continuation_body("google", "gemini-2.5-pro", &original, &rounds, &[], &[], None, true, false);
        assert!(google["generationConfig"]["thinkingConfig"].is_object());
    }

    #[test]
    fn anthropic_continuation_replays_thinking_blocks_and_keeps_thinking_enabled() {
        let original = vec![msg("user", "hi")];
        let thinking_block = serde_json::json!({
            "type": "thinking",
            "thinking": "先判断是否需要工具",
            "signature": "sig-preserved",
        });
        let round = ToolRound {
            text: "我来查询。".into(),
            calls: vec![ToolCall {
                id: "call_1".into(),
                function: ToolFunction {
                    name: "lookup".into(),
                    arguments: "{}".into(),
                },
            }],
            results: vec![serde_json::json!({"ok": true})],
        };
        let body = build_continuation_body_with_thinking(
            "anthropic",
            "claude-sonnet-4-5",
            &original,
            &[round],
            &[],
            &[],
            &[thinking_block.clone()],
            None,
            true,
            false,
            true,
        );

        assert_eq!(body["thinking"]["type"], "enabled");
        let assistant_blocks = body["messages"][1]["content"].as_array().unwrap();
        assert_eq!(assistant_blocks[0], thinking_block);
        assert_eq!(assistant_blocks[1]["type"], "text");
        assert_eq!(assistant_blocks[2]["type"], "tool_use");
    }

    // ---- 流式续写的完整往返（配合真实的 MCP 工具结果） ----

    #[tokio::test]
    async fn streaming_continuation_embeds_real_mcp_result_and_streams_the_final_answer() {
        // 使用真实的生产环境工具执行路径（而不是手写的测试夹具），这样这个
        // 测试才能捕捉到 MCP 工具实际返回内容的漂移，而不只是我们以为它会
        // 返回什么。
        let real_result = crate::commands::mcp::handle_demo_tool_call(
            "demo_calculator",
            serde_json::json!({ "a": 3, "b": 4, "operation": "add" }),
            "test-request",
        )
        .await
        .expect("demo tool should succeed");
        assert_eq!(real_result["result"], 7.0, "sanity: demo_calculator actually computed 3+4");

        let (base_url, captured) = mock_sse_server(vec![sse_chunks(&[
            r#"data: {"choices":[{"delta":{"content":"3加4"}}]}"#,
            r#"data: {"choices":[{"delta":{"content":"等于7。"}}]}"#,
            "data: [DONE]",
        ])])
        .await;

        let original_messages = vec![msg("system", "你是一个助手"), msg("user", "3加4等于多少？用计算器工具算一下")];
        let round = ToolRound {
            text: "好，我用计算器算一下。".to_string(),
            calls: vec![ToolCall {
                id: "call_1".to_string(),
                function: ToolFunction {
                    name: "demo_calculator".to_string(),
                    arguments: serde_json::json!({ "a": 3, "b": 4, "operation": "add" }).to_string(),
                },
            }],
            results: vec![real_result.clone()],
        };
        let body = build_continuation_body("custom", "test-model", &original_messages, &[round], &[], &[], None, false, false);

        let (turn, deltas) = collect_turn("custom", &base_url, &body).await;

        assert_eq!(turn.text, "3加4等于7。");
        assert!(turn.tool_calls.is_empty(), "这一轮是最终回答");
        assert_eq!(deltas.len(), 2, "最终回答是一段一段流出来的，而不是一次性返回");

        // 精确检查续写请求实际发到网络上的内容——这才是证明工具的真实输出
        // 确实到达了模型上下文，而不只是我们的代码自己以为它到达了。
        let sent = captured.lock().await;
        assert_eq!(sent[0]["stream"], true);
        let sent_messages = sent[0]["messages"].as_array().expect("messages array");

        let assistant_msg = sent_messages
            .iter()
            .find(|m| m["role"] == "assistant" && m["tool_calls"].is_array())
            .expect("assistant tool_calls message present");
        assert_eq!(assistant_msg["content"], "好，我用计算器算一下。");
        assert_eq!(assistant_msg["tool_calls"][0]["id"], "call_1");
        assert_eq!(assistant_msg["tool_calls"][0]["function"]["name"], "demo_calculator");

        let tool_msg = sent_messages.iter().find(|m| m["role"] == "tool").expect("tool result message present");
        assert_eq!(tool_msg["tool_call_id"], "call_1");
        let embedded_result: serde_json::Value = serde_json::from_str(
            tool_msg["content"].as_str().expect("tool content must be a string for OpenAI-shape providers"),
        )
        .expect("tool content must be valid JSON");
        assert_eq!(embedded_result, real_result, "the exact MCP tool result must round-trip into the model context untouched");
    }

    #[tokio::test]
    async fn streaming_continuation_supports_a_second_round_after_more_tool_calls() {
        // 模型在看到第一个结果之后，确实可能合理地要求再调用一个工具
        // （finalize_turn 会循环最多 MAX_TOOL_ROUNDS 次）；这里验证第二次
        // 续写请求能正确把两轮结果、以及两轮里模型说过的话都叠加进去。
        let result_1 = crate::commands::mcp::handle_demo_tool_call(
            "demo_calculator", serde_json::json!({"a": 3, "b": 4, "operation": "add"}), "r1",
        ).await.unwrap();
        let result_2 = crate::commands::mcp::handle_demo_tool_call(
            "demo_calculator", serde_json::json!({"a": 7, "b": 5, "operation": "multiply"}), "r2",
        ).await.unwrap();

        let (base_url, captured) = mock_sse_server(vec![
            sse_chunks(&[
                r#"data: {"choices":[{"delta":{"content":"加法是7，再乘以5。"}}]}"#,
                r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_2","function":{"name":"demo_calculator","arguments":"{\"a\":7,\"b\":5,\"operation\":\"multiply\"}"}}]}}]}"#,
                "data: [DONE]",
            ]),
            sse_chunks(&[
                r#"data: {"choices":[{"delta":{"content":"3+4=7，再乘以5等于35。"}}]}"#,
                "data: [DONE]",
            ]),
        ])
        .await;

        let original_messages = vec![msg("user", "先加后乘")];
        let call_1 = ToolCall {
            id: "call_1".into(),
            function: ToolFunction { name: "demo_calculator".into(), arguments: "{\"a\":3,\"b\":4,\"operation\":\"add\"}".into() },
        };
        let mut rounds = vec![ToolRound { text: "先做加法。".into(), calls: vec![call_1], results: vec![result_1] }];

        let body_1 = build_continuation_body("custom", "test-model", &original_messages, &rounds, &[], &[], None, false, false);
        let (turn_1, _) = collect_turn("custom", &base_url, &body_1).await;
        assert_eq!(turn_1.text, "加法是7，再乘以5。", "带着工具调用一起说的话不能丢");
        assert_eq!(turn_1.tool_calls.len(), 1);
        assert_eq!(turn_1.tool_calls[0].id, "call_2");

        rounds.push(ToolRound { text: turn_1.text, calls: turn_1.tool_calls, results: vec![result_2] });
        let body_2 = build_continuation_body("custom", "test-model", &original_messages, &rounds, &[], &[], None, false, false);
        let (turn_2, _) = collect_turn("custom", &base_url, &body_2).await;
        assert_eq!(turn_2.text, "3+4=7，再乘以5等于35。");
        assert!(turn_2.tool_calls.is_empty());

        let sent = captured.lock().await;
        let second_request_messages = sent[1]["messages"].as_array().expect("messages array");
        let tool_msgs: Vec<_> = second_request_messages.iter().filter(|m| m["role"] == "tool").collect();
        assert_eq!(tool_msgs.len(), 2, "both rounds' tool results must both be present in the second follow-up request");
        assert_eq!(tool_msgs[0]["tool_call_id"], "call_1");
        assert_eq!(tool_msgs[1]["tool_call_id"], "call_2");
        let assistant_texts: Vec<_> = second_request_messages
            .iter()
            .filter(|m| m["role"] == "assistant")
            .map(|m| m["content"].as_str().unwrap_or(""))
            .collect();
        assert_eq!(assistant_texts, vec!["先做加法。", "加法是7，再乘以5。"]);
    }

    fn native_msg(role: &str, text: &str) -> serde_json::Value {
        serde_json::json!({ "role": role, "content": text })
    }

    #[test]
    fn run_turn_body_max_tokens_defaults_match_streaming_path_per_provider() {
        let msgs = vec![native_msg("user", "hi")];
        // Anthropic 强制要求这个字段——未设置时退回到一个宽裕的默认值。
        let anthropic = build_run_turn_body("anthropic", "claude-3-5-sonnet", None, &msgs, &[], None, false, false);
        assert_eq!(anthropic["max_tokens"], 32000);
        let anthropic_set = build_run_turn_body("anthropic", "claude-3-5-sonnet", None, &msgs, &[], Some(1000), false, false);
        assert_eq!(anthropic_set["max_tokens"], 1000);

        // Google/OpenAI 兼容：未设置时直接省略字段，而不是猜一个会截断长回复
        // 的小上限。
        let google = build_run_turn_body("google", "gemini-2.5-pro", None, &msgs, &[], None, false, false);
        assert!(google["generationConfig"].get("maxOutputTokens").is_none());
        let google_set = build_run_turn_body("google", "gemini-2.5-pro", None, &msgs, &[], Some(2048), false, false);
        assert_eq!(google_set["generationConfig"]["maxOutputTokens"], 2048);

        let openai = build_run_turn_body("deepseek", "deepseek-chat", None, &msgs, &[], None, false, false);
        assert!(openai.get("max_tokens").is_none());
        let openai_set = build_run_turn_body("deepseek", "deepseek-chat", None, &msgs, &[], Some(4096), false, false);
        assert_eq!(openai_set["max_tokens"], 4096);
    }

    #[test]
    fn run_turn_body_legacy_thinking_forces_anthropic_max_tokens_floor() {
        let msgs = vec![native_msg("user", "hi")];
        // Claude 3.x 的旧版 thinking 要求 max_tokens 必须大于 8000，budget_tokens
        // 才有效——一个较小的显式值必须被拉高，不能原样采用。
        let body = build_run_turn_body("anthropic", "claude-3-5-sonnet", None, &msgs, &[], Some(2000), true, false);
        assert_eq!(body["max_tokens"], 9000);
        assert_eq!(body["thinking"]["type"], "enabled");
        assert_eq!(body["thinking"]["budget_tokens"], 8000);

        // 更新的（非 legacy）模型改用 adaptive 形式，没有 budget_tokens。
        let adaptive = build_run_turn_body("anthropic", "claude-opus-4-6", None, &msgs, &[], Some(2000), true, false);
        assert_eq!(adaptive["max_tokens"], 2000, "adaptive thinking doesn't force the 9000 floor");
        assert_eq!(adaptive["thinking"]["type"], "adaptive");
    }

    #[test]
    fn run_turn_body_thinking_only_applied_to_siliconflow_among_openai_compatible() {
        let msgs = vec![native_msg("user", "hi")];
        let sf = build_run_turn_body("siliconflow", "qwen3", None, &msgs, &[], None, true, false);
        assert_eq!(sf["enable_thinking"], true);
        assert_eq!(sf["thinking_budget"], 8000);

        // SiliconFlow 服务端默认开启思考；关闭时同样必须明确传 false。
        let sf_without_thinking = build_run_turn_body("siliconflow", "qwen3", None, &msgs, &[], None, false, false);
        assert_eq!(sf_without_thinking["enable_thinking"], false);
        assert!(sf_without_thinking.get("thinking_budget").is_none());

        // 其他每一家 OpenAI 兼容的 provider 都是静默不处理，而不是发送一个
        // API 根本不认识的字段。
        let deepseek = build_run_turn_body("deepseek", "deepseek-chat", None, &msgs, &[], None, true, false);
        assert!(deepseek.get("enable_thinking").is_none());

        let google = build_run_turn_body("google", "gemini-2.5-pro", None, &msgs, &[], None, true, false);
        assert_eq!(google["generationConfig"]["thinkingConfig"]["thinkingBudget"], 8000);
    }

    #[test]
    fn openai_uses_max_completion_tokens_while_compatible_providers_keep_max_tokens() {
        let msgs = vec![native_msg("user", "hi")];

        let openai = build_run_turn_body("openai", "o3", None, &msgs, &[], Some(800), false, false);
        assert_eq!(openai["max_completion_tokens"], 800, "推理模型会拒绝 max_tokens");
        assert!(openai.get("max_tokens").is_none());

        let deepseek = build_run_turn_body("deepseek", "deepseek-chat", None, &msgs, &[], Some(800), false, false);
        assert_eq!(deepseek["max_tokens"], 800);
        assert!(deepseek.get("max_completion_tokens").is_none());
    }

    #[test]
    fn mistral_does_not_receive_stream_options_it_does_not_document() {
        let messages = vec![msg("user", "hi")];
        let mistral = build_stream_request_body("mistral", "mistral-large-latest", &messages, &[], false, None, false);
        assert!(mistral.get("stream_options").is_none(), "Mistral 对未知字段很严格");

        let deepseek = build_stream_request_body("deepseek", "deepseek-chat", &messages, &[], false, None, false);
        assert_eq!(deepseek["stream_options"]["include_usage"], true);
    }

    #[test]
    fn gemini_thinking_uses_level_on_newer_generations_and_budget_on_2_5() {
        let messages = vec![msg("user", "hi")];

        let gemini3 = build_stream_request_body("google", "gemini-3.1-pro", &messages, &[], true, None, false);
        let cfg3 = &gemini3["generationConfig"]["thinkingConfig"];
        assert_eq!(cfg3["thinkingLevel"], "HIGH");
        assert_eq!(cfg3["includeThoughts"], true);
        assert!(cfg3.get("thinkingBudget").is_none(), "thinkingLevel 与 thinkingBudget 不能混发");

        let g25 = build_stream_request_body("google", "gemini-2.5-pro", &messages, &[], true, None, false);
        let cfg25 = &g25["generationConfig"]["thinkingConfig"];
        assert_eq!(cfg25["thinkingBudget"], 8000);
        assert!(cfg25.get("thinkingLevel").is_none(), "老模型收到 thinkingLevel 会直接报错");
    }

    #[test]
    fn thinking_switch_only_emits_the_vendor_specific_disable_parameter() {
        let messages = vec![msg("user", "hi")];
        let body_for = |provider: &str, model: &str, on: bool| {
            build_stream_request_body(provider, model, &messages, &[], on, None, false)
        };

        assert_eq!(body_for("aliyun", "qwen4-max", false)["enable_thinking"], false);
        assert!(body_for("aliyun", "qwen4-max", true).get("enable_thinking").is_none());

        assert_eq!(body_for("zhipu", "glm-5", false)["thinking"]["type"], "disabled");
        assert!(body_for("zhipu", "glm-5", true).get("thinking").is_none());
        // glm-4 及更早的型号不接受 thinking 字段
        assert!(body_for("zhipu", "glm-4-plus", false).get("thinking").is_none());

        assert_eq!(
            body_for("doubao", "doubao-seed-2-1-pro", false)["thinking"]["type"],
            "disabled"
        );
        assert!(body_for("doubao", "doubao-seed-2-1-pro", true).get("thinking").is_none());

        assert_eq!(body_for("moonshot", "kimi-k2.6", false)["thinking"]["type"], "disabled");
        // k3 拒绝 thinking 参数，k2.7-code 拒绝 disabled——两者都不能发。
        for model in ["kimi-k3", "kimi-k2.7-code"] {
            assert!(
                body_for("moonshot", model, false).get("thinking").is_none(),
                "{model} 不应该收到 thinking 参数"
            );
        }
    }

    #[test]
    fn stop_reason_is_parsed_for_every_provider_shape() {
        assert_eq!(
            parse_stop_reason("openai", r#"data: {"choices":[{"delta":{},"finish_reason":"length"}]}"#).as_deref(),
            Some("length")
        );
        // 中间块的 finish_reason 是 null，不能当成停止原因
        assert_eq!(parse_stop_reason("deepseek", r#"data: {"choices":[{"delta":{"content":"x"},"finish_reason":null}]}"#), None);
        assert_eq!(
            parse_stop_reason("anthropic", r#"data: {"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":3}}"#).as_deref(),
            Some("max_tokens")
        );
        assert_eq!(
            parse_stop_reason("google", r#"data: {"candidates":[{"content":{"parts":[{"text":"x"}]},"finishReason":"MAX_TOKENS"}]}"#).as_deref(),
            Some("MAX_TOKENS")
        );

        assert!(stop_reason_is_incomplete(Some("length")));
        assert!(stop_reason_is_incomplete(Some("MAX_TOKENS")));
        assert!(stop_reason_is_incomplete(Some("model_context_window_exceeded")));
        assert!(stop_reason_is_incomplete(Some("content_filter")));
        assert!(stop_reason_is_incomplete(Some("refusal")));
        assert!(!stop_reason_is_incomplete(Some("stop")));
        assert!(!stop_reason_is_incomplete(Some("tool_calls")));
        assert!(!stop_reason_is_incomplete(Some("end_turn")));
        assert!(!stop_reason_is_incomplete(None));
    }

    #[test]
    fn prompt_cache_key_only_goes_to_openai() {
        let mut openai = serde_json::json!({});
        apply_prompt_cache_key(&mut openai, "openai", "session-1");
        assert_eq!(openai["prompt_cache_key"], "session-1");

        let mut deepseek = serde_json::json!({});
        apply_prompt_cache_key(&mut deepseek, "deepseek", "session-1");
        assert!(deepseek.get("prompt_cache_key").is_none(), "其他兼容服务商不一定接受未知字段");
    }

    #[test]
    fn reasoning_effort_maps_to_each_vendors_documented_enum() {
        let effort_of = |provider: &str, model: &str, thinking: bool, effort: &str| {
            let mut body = serde_json::json!({});
            apply_reasoning_effort(&mut body, provider, model, thinking, Some(effort));
            body
        };

        // OpenAI：推理型号发原值；gpt-4o 这类非推理型号发了会 400
        assert_eq!(effort_of("openai", "gpt-5.5", false, "high")["reasoning_effort"], "high");
        assert!(effort_of("openai", "gpt-4o", false, "high").get("reasoning_effort").is_none());

        // DeepSeek / Kimi K3 / 智谱只认 low/high：medium 折到 high
        assert_eq!(effort_of("deepseek", "deepseek-v4-pro", true, "medium")["reasoning_effort"], "high");
        assert!(effort_of("deepseek", "deepseek-chat", true, "high").get("reasoning_effort").is_none(), "老型号不接受新参数");
        assert_eq!(effort_of("moonshot", "kimi-k3", true, "low")["reasoning_effort"], "low");
        assert!(effort_of("moonshot", "kimi-k2.6", true, "low").get("reasoning_effort").is_none());
        assert_eq!(effort_of("zhipu", "glm-5.1", true, "medium")["reasoning_effort"], "high");

        // 豆包 / MiniMax 接受完整三档
        assert_eq!(effort_of("doubao", "doubao-seed-2-1-pro", true, "medium")["reasoning_effort"], "medium");
        assert_eq!(effort_of("minimax", "MiniMax-M4", true, "low")["reasoning_effort"], "low");
        assert!(effort_of("minimax", "MiniMax-M3", true, "low").get("reasoning_effort").is_none(), "M3 官方明确忽略该字段");
        // MiniMax 没有思考开关，enable_thinking 恒为 false，但档位仍然要发出去
        assert_eq!(effort_of("minimax", "MiniMax-M4", false, "low")["reasoning_effort"], "low");

        // 思考关着时，有开关的服务商不发强度；OpenAI 没有开关，照发
        assert!(effort_of("deepseek", "deepseek-v4-pro", false, "low").get("reasoning_effort").is_none());
        assert_eq!(effort_of("openai", "gpt-5.5", false, "low")["reasoning_effort"], "low");

        // Gemini：3+ 用大写档位，2.5 用 token 预算
        assert_eq!(
            effort_of("google", "gemini-3.1-pro", true, "medium")["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "MEDIUM"
        );
        assert_eq!(
            effort_of("google", "gemini-2.5-pro", true, "low")["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            2048
        );

        // 不支持的服务商保持原样
        assert!(effort_of("mistral", "mistral-large-latest", true, "high").get("reasoning_effort").is_none());
    }

    #[test]
    fn thinking_effort_capability_matches_the_request_mapping() {
        assert!(provider_supports_effort("openai", "gpt-5-codex"));
        assert!(!provider_supports_effort("openai", "gpt-4o"));
        assert!(provider_supports_effort("deepseek", "deepseek-flash"));
        assert!(provider_supports_effort("moonshot", "kimi-k3.1-pro"));
        assert!(provider_supports_effort("doubao", "doubao-seed-2-1-lite"));
        assert!(provider_supports_effort("minimax", "MiniMax-M3.1-Flash"));
        assert!(!provider_supports_effort("minimax", "MiniMax-M3"));
        assert!(!provider_supports_effort("mistral", "mistral-large-latest"));
    }

    #[test]
    fn run_turn_body_anthropic_marks_cache_breakpoint_on_second_to_last_message() {
        // 3 条消息：断点应该落在 index 1（len - 2）上，把它原本的纯字符串内容
        // 包装成一个带缓存标记的 block；最新的消息（index 2）和最早的第一条
        // （index 0）都必须保持不被标记。
        let msgs = vec![native_msg("user", "first"), native_msg("assistant", "second"), native_msg("user", "third")];
        let body = build_run_turn_body("anthropic", "claude-3-5-sonnet", Some("be helpful"), &msgs, &[], None, false, false);
        let sent_msgs = body["messages"].as_array().unwrap();

        assert_eq!(sent_msgs[0]["content"], "first", "message before the breakpoint stays a plain string");
        assert_eq!(sent_msgs[1]["content"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(sent_msgs[1]["content"][0]["text"], "second");
        assert_eq!(sent_msgs[2]["content"], "third", "newest message must not be cache-marked");

        // system prompt 只要存在，就一定会被标记缓存。
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(body["system"][0]["text"], "be helpful");
    }

    #[test]
    fn run_turn_body_anthropic_cache_breakpoint_marks_last_block_of_tool_round_message() {
        // 一条已经是 content block 形状的消息（比如 append_tool_round 追加的
        // 一轮 tool_result）必须只标记它*最后*一个 block，而不能把整个 content
        // 替换掉。
        let tool_result_msg = serde_json::json!({
            "role": "user",
            "content": [{ "type": "tool_result", "tool_use_id": "t1", "content": "42" }]
        });
        let msgs = vec![native_msg("user", "first"), tool_result_msg, native_msg("assistant", "reply")];
        let body = build_run_turn_body("anthropic", "claude-3-5-sonnet", None, &msgs, &[], None, false, false);
        let sent_msgs = body["messages"].as_array().unwrap();

        let marked_block = &sent_msgs[1]["content"][0];
        assert_eq!(marked_block["type"], "tool_result");
        assert_eq!(marked_block["cache_control"]["type"], "ephemeral");
    }

    #[test]
    fn run_turn_body_tools_use_correct_shape_per_provider() {
        let msgs = vec![native_msg("user", "hi")];
        let tool = sample_tool();

        let anthropic = build_run_turn_body("anthropic", "claude-3-5-sonnet", None, &msgs, &[tool.clone()], None, false, false);
        assert!(anthropic["tools"][0].get("input_schema").is_some());

        let google = build_run_turn_body("google", "gemini-2.5-pro", None, &msgs, &[tool.clone()], None, false, false);
        assert!(google["tools"][0]["functionDeclarations"][0].get("parameters").is_some());

        let openai = build_run_turn_body("openai", "gpt-4o", None, &msgs, &[tool], None, false, false);
        assert_eq!(openai["tools"][0]["type"], "function");
        assert!(openai["tools"][0]["function"].get("parameters").is_some());
    }

    #[test]
    fn compact_tool_result_keeps_small_values_and_limits_large_payloads() {
        let small = serde_json::json!({ "answer": 42, "unit": "km" });
        assert_eq!(compact_tool_result(&small, "calculator"), small);

        let large = serde_json::json!({ "html": "x".repeat(40_000), "base64": "A".repeat(40_000), "items": (0..30).collect::<Vec<_>>() });
        let compacted = compact_tool_result(&large, "external_mcp_tool");
        assert!(compacted.to_string().len() <= TOOL_RESULT_CHAR_BUDGET + 128);
        assert_eq!(compacted.get("base64"), None);
    }

    #[test]
    fn web_display_never_exposes_page_body() {
        let result = serde_json::json!({ "title": "Example", "url": "https://example.test", "content": "private body" });
        let display = tool_display_result(&result, "web_search");
        assert_eq!(display["display_type"], "web_search");
        assert_eq!(display["title"], "Example");
        assert!(display.get("content").is_none());
    }

    #[test]
    fn web_search_display_uses_first_result_title_and_count() {
        let result = serde_json::json!({ "query": "OpenAI", "results": [
            { "title": "OpenAI", "url": "https://openai.com", "snippet": "ignored in UI" },
            { "title": "News", "url": "https://openai.com/news" }
        ] });
        let display = tool_display_result(&result, "builtin__web_search");
        assert_eq!(display["title"], "OpenAI");
        assert_eq!(display["url"], "https://openai.com");
        assert_eq!(display["result_count"], 2);
        let context = compact_tool_result(&result, "builtin__web_search");
        assert_eq!(context["results"][0]["title"], "OpenAI");
        assert_eq!(context["results"][0]["url"], "https://openai.com");
    }

    #[test]
    fn context_compaction_replaces_old_history_with_summary() {
        let mut messages = vec![ChatMessage {
            id: "system".into(),
            role: "system".into(),
            content: "你是一个可靠的助手".into(),
            timestamp: 0,
            error: None,
            images: vec![],
            videos: vec![],
            thinking: None,
            thinking_blocks: None,
            token_usage: None,
            tool_calls: None,
        }];
        for index in 1..=8 {
            messages.push(ChatMessage {
                id: format!("message-{index}"),
                role: if index % 2 == 0 { "assistant".into() } else { "user".into() },
                content: format!("原始消息 {index}"),
                timestamp: index * 10,
                error: None,
                images: vec![],
                videos: vec![],
                thinking: None,
                thinking_blocks: None,
                token_usage: None,
                tool_calls: None,
            });
        }

        // 假装上一步的压缩模型已经返回了这份摘要；这里不依赖真实网络或模型。
        let compaction = ContextCompaction {
            summary: "目标：完成上下文压缩测试。已完成：写入摘要。".into(),
            preserve_from_timestamp: 30,
            created_at: 999,
        };
        let effective = apply_context_compaction(messages, &compaction);

        // 系统提示仍在，1-2 两条旧原文被摘要替代，3-8 六条最近原文继续保留。
        assert_eq!(effective.len(), 7);
        assert_eq!(effective[0].role, "system");
        assert!(effective[0].content.contains("你是一个可靠的助手"));
        assert!(effective[0].content.contains(&compaction.summary));
        assert!(effective.iter().all(|message| message.content != "原始消息 1"));
        assert!(effective.iter().all(|message| message.content != "原始消息 2"));
        for index in 3..=8 {
            assert!(effective.iter().any(|message| message.content == format!("原始消息 {index}")));
        }

        // 再检查通用 OpenAI 格式的请求体，确保这正是会被发送给模型的消息集合。
        let body = build_stream_request_body("openai", "test-model", &effective, &[], false, None, false);
        let request_messages = body["messages"].as_array().expect("OpenAI 请求必须带 messages 数组");
        assert_eq!(request_messages.len(), 7);
        assert!(request_messages[0]["content"].as_str().unwrap().contains("压缩交接摘要"));
        assert_eq!(request_messages[6]["content"], "原始消息 8");
    }

    #[test]
    fn compaction_response_uses_reasoning_only_when_content_is_empty() {
        let normal = serde_json::json!({
            "content": "正式摘要",
            "reasoning_content": "不应使用的推理内容"
        });
        assert_eq!(extract_compaction_response_text(&normal), ("正式摘要".to_string(), false));

        let reasoning_only = serde_json::json!({
            "content": "",
            "reasoning_content": "模型放错字段的摘要"
        });
        assert_eq!(
            extract_compaction_response_text(&reasoning_only),
            ("模型放错字段的摘要".to_string(), true)
        );
    }
}
