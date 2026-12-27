// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

/// 被托管的 Ollama 服务进程的全局状态
pub(crate) static OLLAMA_PROCESS: Lazy<Mutex<Option<Child>>> = Lazy::new(|| Mutex::new(None));
/// 获取当前平台对应的 Ollama 安装包文件名
pub(crate) fn get_ollama_download_filename() -> (&'static str, &'static str) {
    if cfg!(target_os = "windows") {
        ("OllamaSetup.exe", "OllamaSetup.exe")
    } else if cfg!(target_os = "macos") {
        ("Ollama-darwin.zip", "Ollama-darwin.zip")
    } else {
        ("ollama-linux-amd64.tgz", "ollama-linux-amd64.tgz")
    }
}

/// 获取可用的 Ollama 下载镜像源
/// 返回适配当前平台的下载 URL
pub fn get_ollama_download_mirrors() -> Vec<OllamaDownloadMirror> {
    let (filename, _) = get_ollama_download_filename();
    let github_base = format!(
        "https://github.com/ollama/ollama/releases/latest/download/{}",
        filename
    );

    let mut mirrors = vec![OllamaDownloadMirror {
        id: "github".to_string(),
        name: "GitHub (官方)".to_string(),
        url: github_base.clone(),
        description: "Ollama 官方 GitHub Releases".to_string(),
    }];

    mirrors.push(OllamaDownloadMirror {
        id: "ghproxy".to_string(),
        name: "GHProxy 镜像".to_string(),
        url: format!("https://mirror.ghproxy.com/{}", github_base),
        description: "GitHub 代理镜像，国内下载速度更快".to_string(),
    });

    mirrors.push(OllamaDownloadMirror {
        id: "ghfast".to_string(),
        name: "GHFast 镜像".to_string(),
        url: format!("https://ghfast.top/{}", github_base),
        description: "GitHub 加速镜像".to_string(),
    });

    // Linux：把官方安装脚本加为推荐选项
    if cfg!(target_os = "linux") {
        mirrors.insert(0, OllamaDownloadMirror {
            id: "install_script".to_string(),
            name: "官方安装脚本 (推荐)".to_string(),
            url: "https://ollama.com/install.sh".to_string(),
            description: "Ollama 官方安装脚本，自动检测系统并安装".to_string(),
        });
    }

    mirrors
}

/// 获取可用的 Ollama 下载镜像源
#[tauri::command]
pub async fn get_ollama_download_mirrors_cmd() -> Result<Vec<OllamaDownloadMirror>, String> {
    Ok(get_ollama_download_mirrors())
}

// ============ ??? ============
//
// - install: ????????????????
// - service: ?????????

mod install;
mod service;

pub use install::*;
pub use service::*;
