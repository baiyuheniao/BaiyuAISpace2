// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Ollama ????????

use super::*;

/// 在后台启动 Ollama 服务
/// 如果 Ollama 已经在运行，直接返回成功
#[tauri::command]
pub async fn start_ollama_service(
    ollama_base_url: String,
) -> Result<OllamaServiceStatus, String> {
    // 先检查是否已经在运行
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .connect_timeout(Duration::from_secs(3))
        .no_proxy()
        .build()
        .map_err(|e| friendly_err("创建网络连接失败，请重启应用后重试", e))?;

    let url = build_ollama_url(&ollama_base_url, "/api/tags");
    if let Ok(response) = client.get(&url).send().await {
        if response.status().is_success() {
            return Ok(OllamaServiceStatus {
                running: true,
                managed_by_app: false,
            });
        }
    }

    // 查找 ollama 可执行文件
    let install_info = detect_ollama_installation().await?;
    if !install_info.installed {
        return Err("未检测到 Ollama，请先安装 Ollama".to_string());
    }

    let ollama_path = install_info.install_path.ok_or_else(|| "找不到 Ollama 可执行文件，请重新安装 Ollama".to_string())?;

    // 在后台启动 ollama serve
    let mut cmd = tokio::process::Command::new(&ollama_path);
    cmd.arg("serve")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    hide_console_window(&mut cmd);
    let child = cmd
        .spawn()
        .map_err(|e| friendly_err("启动 Ollama 服务失败，请检查安装是否完整", e))?;

    // 保存子进程句柄，供后续管理使用
    {
        let mut proc = OLLAMA_PROCESS.lock().map_err(|e| friendly_err("内部状态异常，请重启应用", e))?;
        *proc = Some(child);
    }

    log::info!("Ollama service started, waiting for it to be ready...");

    // 等待服务变为可用（带超时）
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .connect_timeout(Duration::from_secs(3))
        .no_proxy()
        .build()
        .map_err(|e| friendly_err("创建网络连接失败，请重启应用后重试", e))?;

    let max_retries = 30u32;
    let mut retries = 0u32;

    while retries < max_retries {
        tokio::time::sleep(Duration::from_millis(500)).await;

        if let Ok(response) = client.get(&url).send().await {
            if response.status().is_success() {
                log::info!("Ollama service is ready");
                return Ok(OllamaServiceStatus {
                    running: true,
                    managed_by_app: true,
                });
            }
        }

        retries += 1;
    }

    // 服务没有在规定时间内起来，但可能仍在启动中
    log::warn!("Ollama service didn't respond within timeout, but process was started");
    Ok(OllamaServiceStatus {
        running: false,
        managed_by_app: true,
    })
}

/// 停止由本应用托管的 Ollama 服务进程
#[tauri::command]
pub async fn stop_ollama_service() -> Result<(), String> {
    let child = {
        let mut proc = OLLAMA_PROCESS.lock().map_err(|e| friendly_err("内部状态异常，请重启应用", e))?;
        proc.take()
    };

    if let Some(mut child) = child {
        child.kill().await.map_err(|e| friendly_err("停止 Ollama 服务失败，请手动结束该进程", e))?;
        log::info!("Ollama service stopped");
    }

    Ok(())
}

/// 获取当前 Ollama 服务状态
#[tauri::command]
pub async fn get_ollama_service_status(
    ollama_base_url: String,
) -> Result<OllamaServiceStatus, String> {
    // 检查我们托管的进程是否还活着
    let managed_by_app = {
        let mut proc = OLLAMA_PROCESS.lock().map_err(|e| friendly_err("内部状态异常，请重启应用", e))?;
        match proc.as_mut() {
            Some(child) => {
                // 尝试检查进程是否已退出
                match child.try_wait() {
                    Ok(Some(_status)) => {
                        // 进程已退出，清理掉
                        *proc = None;
                        false
                    }
                    Ok(None) => true, // 仍在运行
                    Err(_) => {
                        // 无法检查，假定仍在运行
                        true
                    }
                }
            }
            None => false,
        }
    };

    // 检查服务是否真的有响应
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .connect_timeout(Duration::from_secs(3))
        .no_proxy()
        .build()
        .map_err(|e| friendly_err("创建网络连接失败，请重启应用后重试", e))?;

    let url = build_ollama_url(&ollama_base_url, "/api/tags");
    let running = match client.get(&url).send().await {
        Ok(response) => response.status().is_success(),
        Err(_) => false,
    };

    Ok(OllamaServiceStatus {
        running,
        managed_by_app,
    })
}
