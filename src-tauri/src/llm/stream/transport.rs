// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! HTTP 客户端、重试与总超时：所有对外请求的传输层

use super::*;

/// 目标是否回环地址 (localhost/127.0.0.1/::1) —— 本地部署的模型服务
/// (Ollama/LM Studio 等经由 "local"/"custom"/"openclaw" provider 走到这里)
/// 走这条路径时应绕开系统代理，否则用户为访问境外服务商而开启的全局代理
/// 会把本该直连本机的请求也绕出去一圈，白白拖慢 TTFT。
pub(crate) fn is_loopback_url(url: &str) -> bool {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_string()))
        .map(|host| host == "localhost" || host == "127.0.0.1" || host == "::1" || host.starts_with("127."))
        .unwrap_or(false)
}

pub(crate) fn create_http_client(url: &str) -> reqwest::Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .timeout(LLM_REQUEST_TIMEOUT)
        .connect_timeout(LLM_CONNECT_TIMEOUT);
    if is_loopback_url(url) {
        builder = builder.no_proxy();
    }
    builder.build()
}

/// 流式请求专用：`timeout()` 是含读完整个响应体的总时长，SSE 长回复会被
/// 中途掐断（表现为 "Stream error: error decoding response body"），
/// 因此这里只设读间隔超时，流只要还在吐数据就不会被断开。
pub(crate) fn create_streaming_http_client(url: &str) -> reqwest::Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .read_timeout(LLM_STREAM_READ_TIMEOUT)
        .connect_timeout(LLM_CONNECT_TIMEOUT);
    if is_loopback_url(url) {
        builder = builder.no_proxy();
    }
    builder.build()
}

/// 判断服务商返回的非 2xx 响应是不是"稍后重试大概率会成功"的临时性错误：
/// 429/503/529（Anthropic 的过载码）本身就是明确信号；有些 provider 把过载/
/// 限流塞进 200 以外的状态码但错误文本里带关键字（比如题述的
/// `engine_overloaded_error`），一并按文本兜底识别。
pub(crate) fn is_retryable_status(status: reqwest::StatusCode, body: &str) -> bool {
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.as_u16() == 529 || status.is_server_error() {
        return true;
    }
    let lower = body.to_lowercase();
    lower.contains("overloaded") || lower.contains("rate_limit") || lower.contains("rate limit")
}

pub(crate) fn is_retryable_reqwest_error(e: &reqwest::Error) -> bool {
    e.is_timeout() || e.is_connect()
}

/// 带自动重试地发送一个已经构造好（`.json(body)` 等已调用完）的请求。只
/// 覆盖"请求还没等到响应/服务商直接拒绝"这个阶段——调用方必须保证传入的
/// 是流式请求真正开始读取 SSE 内容之前的那次 `send()`，不能是流已经吐出部分
/// 内容之后的重试，否则会在前端产生重复/错乱的部分回复。
pub(crate) async fn send_with_retry(
    request_builder: &reqwest::RequestBuilder,
    retry_count: u32,
    retry_interval_secs: u32,
    cancel_token: Option<&CancellationToken>,
) -> Result<reqwest::Response, LLMError> {
    let mut attempt = 0u32;
    loop {
        let builder = request_builder.try_clone().ok_or_else(|| {
            LLMError::ApiError("internal error: request body not clonable for retry".to_string())
        })?;
        let send_result = match cancel_token {
            Some(token) => {
                tokio::select! {
                    biased;
                    _ = token.cancelled() => {
                        return Err(LLMError::StreamError("请求已取消".to_string()));
                    }
                    result = builder.send() => result,
                }
            }
            None => builder.send().await,
        };
        match send_result {
            Ok(response) => {
                if response.status().is_success() {
                    return Ok(response);
                }
                let status = response.status();
                let error_text = response.text().await.unwrap_or_else(|_| "unknown".to_string());
                if attempt >= retry_count || !is_retryable_status(status, &error_text) {
                    return Err(LLMError::ApiError(error_text));
                }
                log::warn!(
                    "LLM 请求被服务商拒绝，判定为可重试错误（状态码 {}，第 {}/{} 次重试）：{}",
                    status, attempt + 1, retry_count, error_text
                );
            }
            Err(e) => {
                if attempt >= retry_count || !is_retryable_reqwest_error(&e) {
                    return Err(e.into());
                }
                log::warn!(
                    "LLM 请求发送失败，判定为可重试错误（第 {}/{} 次重试）：{}",
                    attempt + 1, retry_count, e
                );
            }
        }
        attempt += 1;
        let wait = tokio::time::sleep(Duration::from_secs(retry_interval_secs as u64));
        match cancel_token {
            Some(token) => {
                tokio::select! {
                    _ = wait => {}
                    _ = token.cancelled() => {
                        return Err(LLMError::StreamError("请求已取消".to_string()));
                    }
                }
            }
            None => wait.await,
        }
    }
}

/// 给一整段非流式请求流程加总时长预算。`reqwest::Client::timeout` 对每一次
/// 重试分别计时；如果直接把 600 秒客户端复用 4 次，默认 3 次重试会把用户
/// 实际等待放大到约 40 分钟。这里的外层预算覆盖首次请求、重试间隔、所有
/// 重试以及成功响应的 body 读取，确保常量表达的确实是整轮总上限。
pub(crate) async fn with_total_timeout<T, F>(duration: Duration, future: F) -> Result<T, LLMError>
where
    F: std::future::Future<Output = Result<T, LLMError>>,
{
    match tokio::time::timeout(duration, future).await {
        Ok(result) => result,
        Err(_) => Err(LLMError::TotalTimeout(format!("{:?}", duration))),
    }
}
