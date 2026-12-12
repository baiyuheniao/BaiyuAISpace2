// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

/// 为 Ollama API 调用创建 HTTP 客户端。这个客户端访问的永远是用户自己的
/// Ollama 服务器（本机或局域网），绝不是远程 SaaS 端点，所以这里排除了
/// 系统代理 -- 否则为了访问境外服务商而开的全局代理模式，也会把这部分
/// 本地流量一并绕过去。
pub(crate) fn create_ollama_client(_base_url: &str) -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(300))
        .connect_timeout(Duration::from_secs(10))
        .no_proxy()
        .build()
}

/// 流式下载专用（模型拉取等）：总超时会在下载超过设定时长时把还在
/// 正常传输的连接掐断，因此只设读间隔超时——断流才算失败。同样只连
/// 本地 Ollama 的 /api/pull，绕开系统代理。
pub(crate) fn create_download_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .read_timeout(crate::commands::constants::DOWNLOAD_READ_TIMEOUT)
        .connect_timeout(Duration::from_secs(10))
        .no_proxy()
        .build()
}

/// 根据 base URL 和端点拼出 Ollama API 的完整 URL
pub(crate) fn build_ollama_url(base_url: &str, endpoint: &str) -> String {
    let base = base_url.trim_end_matches('/');
    format!("{}{}", base, endpoint)
}


/// 从 `ollama --version` 的输出中解析出版本号
/// 兼容 "ollama version is 0.5.7" 这类格式，或者直接就是 "0.5.7"
pub(crate) fn parse_ollama_version(output: &str) -> String {
    let trimmed = output.trim();
    // 尝试从常见格式中提取版本号
    // "ollama version is 0.5.7" -> "0.5.7"
    if let Some(version) = trimmed.rsplit(' ').next() {
        // 检查它是否像个版本号（以数字开头）
        if version.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) {
            return version.to_string();
        }
    }
    // 兜底：返回整个 trim 过的输出
    trimmed.to_string()
}
