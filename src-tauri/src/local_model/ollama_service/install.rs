// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Ollama ?????????

use super::*;

/// 检测系统上是否安装了 Ollama
/// 会搜索 PATH 以及常见的安装位置
#[tauri::command]
pub async fn detect_ollama_installation() -> Result<OllamaInstallInfo, String> {
    // Windows 上常见的 Ollama 安装路径
    let search_paths: Vec<PathBuf> = if cfg!(target_os = "windows") {
        let local_app_data = std::env::var("LOCALAPPDATA").unwrap_or_default();
        let program_files = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string());
        vec![
            PathBuf::from(format!("{}\\Programs\\Ollama\\ollama.exe", local_app_data)),
            PathBuf::from(format!("{}\\Ollama\\ollama.exe", program_files)),
            PathBuf::from("ollama.exe".to_string()), // 检查 PATH
        ]
    } else if cfg!(target_os = "macos") {
        let home = std::env::var("HOME").unwrap_or_default();
        vec![
            PathBuf::from("/usr/local/bin/ollama"),
            PathBuf::from("/opt/homebrew/bin/ollama"),
            PathBuf::from(format!("{}/.ollama/bin/ollama", home)),
            PathBuf::from("/Applications/Ollama.app/Contents/Resources/ollama"),
            PathBuf::from("ollama".to_string()),
        ]
    } else {
        vec![
            PathBuf::from("/usr/local/bin/ollama"),
            PathBuf::from("/usr/bin/ollama"),
            PathBuf::from(format!("{}/.ollama/bin/ollama", std::env::var("HOME").unwrap_or_default())),
            PathBuf::from("ollama".to_string()),
        ]
    };

    for path in &search_paths {
        // 对于基于 PATH 的查找（只有 "ollama" 或 "ollama.exe"），用 `which` 的方式来查
        if path.parent().is_none() || path.as_os_str() == "ollama" || path.as_os_str() == "ollama.exe" {
            let mut cmd = tokio::process::Command::new("ollama");
            cmd.arg("--version");
            hide_console_window(&mut cmd);
            if let Ok(output) = cmd.output().await {
                if output.status.success() {
                    let version_str = parse_ollama_version(&String::from_utf8_lossy(&output.stdout));
                    return Ok(OllamaInstallInfo {
                        installed: true,
                        install_path: Some("ollama".to_string()),
                        version: Some(version_str),
                    });
                }
            }
            continue;
        }

        // 对于绝对路径，检查文件是否存在
        if path.exists() {
            // 尝试获取版本号
            let mut cmd = tokio::process::Command::new(path);
            cmd.arg("--version");
            hide_console_window(&mut cmd);
            let version = cmd
                .output()
                .await
                .ok()
                .filter(|o| o.status.success())
                .map(|o| parse_ollama_version(&String::from_utf8_lossy(&o.stdout)));

            return Ok(OllamaInstallInfo {
                installed: true,
                install_path: Some(path.to_string_lossy().to_string()),
                version,
            });
        }
    }

    Ok(OllamaInstallInfo {
        installed: false,
        install_path: None,
        version: None,
    })
}

/// 下载 Ollama 安装包，同时下发进度事件
#[tauri::command]
pub async fn download_ollama(
    mirror_id: Option<String>,
    app_handle: AppHandle,
) -> Result<String, String> {
    let mirrors = get_ollama_download_mirrors();
    let mirror = mirror_id.and_then(|id| mirrors.into_iter().find(|m| m.id == id))
        .unwrap_or_else(|| get_ollama_download_mirrors().into_iter().next().unwrap());

    let download_url = mirror.url;

    log::info!("Downloading Ollama from: {}", download_url);

    // 根据平台确定保存路径
    let temp_dir = std::env::temp_dir();
    let (_, raw_filename) = get_ollama_download_filename();

    // 如果是 Linux 的安装脚本镜像，改存为 .sh
    let actual_filename = if download_url.ends_with("/install.sh") {
        "ollama_install.sh"
    } else {
        raw_filename
    };
    let installer_path = temp_dir.join(actual_filename);

    let _ = app_handle.emit("ollama-install-progress", OllamaInstallProgress {
        stage: "downloading".to_string(),
        progress_percent: 0,
        downloaded_bytes: 0,
        total_bytes: None,
        message: format!("正在从 {} 下载 Ollama...", mirror.name),
    });

    let client = reqwest::Client::builder()
        .read_timeout(crate::constants::DOWNLOAD_READ_TIMEOUT)
        .connect_timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| friendly_err("创建网络连接失败，请重启应用后重试", e))?;

    let response = client.get(&download_url)
        .send()
        .await
        .map_err(|e| friendly_err("下载 Ollama 安装包失败，请检查网络连接", e))?;

    if !response.status().is_success() {
        return Err(friendly_err("下载 Ollama 安装包失败，请稍后重试或更换下载源", response.status()));
    }

    let total_size = response.content_length();
    let mut downloaded: u64 = 0;

    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;

    let mut file = tokio::fs::File::create(&installer_path)
        .await
        .map_err(|e| friendly_err("创建临时文件失败，请检查磁盘空间和权限", e))?;

    let mut stream = response.bytes_stream();
    let mut last_progress_emit = std::time::Instant::now();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| friendly_err("下载中断，请重试", e))?;
        file.write_all(&chunk).await.map_err(|e| friendly_err("写入安装包文件失败，请检查磁盘空间", e))?;

        downloaded += chunk.len() as u64;
        let percent = total_size
            .map(|total| (downloaded * 100) / total)
            .unwrap_or(0);

        // 对进度事件做节流，避免刷屏
        if last_progress_emit.elapsed() >= Duration::from_millis(200) {
            let _ = app_handle.emit("ollama-install-progress", OllamaInstallProgress {
                stage: "downloading".to_string(),
                progress_percent: percent,
                downloaded_bytes: downloaded,
                total_bytes: total_size,
                message: format!("正在下载... {}%", percent),
            });
            last_progress_emit = std::time::Instant::now();
        }
    }

    file.flush().await.map_err(|e| friendly_err("保存安装包文件失败，请检查磁盘空间", e))?;

    let _ = app_handle.emit("ollama-install-progress", OllamaInstallProgress {
        stage: "completed".to_string(),
        progress_percent: 100,
        downloaded_bytes: downloaded,
        total_bytes: total_size,
        message: "下载完成，准备安装...".to_string(),
    });

    log::info!("Ollama installer downloaded to: {:?}", installer_path);

    Ok(installer_path.to_string_lossy().to_string())
}

/// 运行 Ollama 安装程序
/// 按平台执行对应的安装逻辑
#[tauri::command]
pub async fn install_ollama(
    installer_path: String,
    app_handle: AppHandle,
) -> Result<(), String> {
    let path = PathBuf::from(&installer_path);
    if !path.exists() {
        return Err(friendly_err("找不到安装包文件，请重新下载", &installer_path));
    }

    let _ = app_handle.emit("ollama-install-progress", OllamaInstallProgress {
        stage: "installing".to_string(),
        progress_percent: 0,
        downloaded_bytes: 0,
        total_bytes: None,
        message: "正在安装 Ollama，请等待...".to_string(),
    });

    log::info!("Installing Ollama from: {}", installer_path);

    let install_result = if cfg!(target_os = "windows") {
        install_ollama_windows(&path).await
    } else if cfg!(target_os = "macos") {
        install_ollama_macos(&path).await
    } else {
        install_ollama_linux(&path).await
    };

    match install_result {
        Ok(()) => {
            let _ = app_handle.emit("ollama-install-progress", OllamaInstallProgress {
                stage: "completed".to_string(),
                progress_percent: 100,
                downloaded_bytes: 0,
                total_bytes: None,
                message: "Ollama 安装完成！".to_string(),
            });
            log::info!("Ollama installed successfully");
            let _ = tokio::fs::remove_file(&installer_path).await;
            Ok(())
        }
        Err(e) => {
            let _ = app_handle.emit("ollama-install-progress", OllamaInstallProgress {
                stage: "error".to_string(),
                progress_percent: 0,
                downloaded_bytes: 0,
                total_bytes: None,
                message: format!("安装失败: {}", e),
            });
            Err(e)
        }
    }
}

/// Windows：带 /S 参数静默运行 NSIS 安装程序
pub(crate) async fn install_ollama_windows(installer_path: &PathBuf) -> Result<(), String> {
    let output = tokio::process::Command::new(installer_path)
        .arg("/S")
        .output()
        .await
        .map_err(|e| friendly_err("运行安装程序失败，请以管理员身份重试", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(friendly_err("Ollama 安装失败，请尝试手动安装", stderr));
    }

    Ok(())
}

/// macOS：解压 zip 并把 Ollama.app 拷贝到 /Applications
pub(crate) async fn install_ollama_macos(installer_path: &PathBuf) -> Result<(), String> {
    let extension = installer_path
        .extension()
        .map(|e| e.to_string_lossy().to_string())
        .unwrap_or_default();

    if extension != "zip" {
        return Err(friendly_err("不支持的安装包格式，请重新下载", extension));
    }

    let default_tmp = PathBuf::from("/tmp");
    let temp_dir = installer_path.parent().unwrap_or(&default_tmp);
    let extract_dir = temp_dir.join("ollama_extract");

    let _ = tokio::fs::remove_dir_all(&extract_dir).await;
    tokio::fs::create_dir_all(&extract_dir)
        .await
        .map_err(|e| friendly_err("创建解压目录失败，请检查磁盘空间和权限", e))?;

    // 用 ditto 解压（macOS 原生工具，能保留 resource fork）
    let output = tokio::process::Command::new("ditto")
        .arg("-x")
        .arg("-k")
        .arg(installer_path)
        .arg(&extract_dir)
        .output()
        .await
        .map_err(|e| friendly_err("解压安装包失败", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(friendly_err("解压安装包失败，请重新下载后重试", stderr));
    }

    // 在解压出来的目录里找 Ollama.app
    let app_path = extract_dir.join("Ollama.app");
    let app_path = if !app_path.exists() {
        // 搜索它
        let find_output = tokio::process::Command::new("find")
            .arg(&extract_dir)
            .arg("-name")
            .arg("Ollama.app")
            .arg("-maxdepth")
            .arg("2")
            .output()
            .await
            .map_err(|e| friendly_err("查找 Ollama.app 失败", e))?;

        let found_path = String::from_utf8_lossy(&find_output.stdout).trim().to_string();
        if found_path.is_empty() {
            return Err("安装包中未找到 Ollama.app，请重新下载安装包".to_string());
        }
        PathBuf::from(&found_path)
    } else {
        app_path
    };

    // 拷贝到 /Applications
    let dest = PathBuf::from("/Applications/Ollama.app");
    if dest.exists() {
        let _ = tokio::process::Command::new("rm")
            .arg("-rf")
            .arg(&dest)
            .output()
            .await;
    }

    let copy_output = tokio::process::Command::new("cp")
        .arg("-R")
        .arg(&app_path)
        .arg(&dest)
        .output()
        .await
        .map_err(|e| friendly_err("拷贝 Ollama 到应用程序目录失败", e))?;

    if !copy_output.status.success() {
        let stderr = String::from_utf8_lossy(&copy_output.stderr);
        if stderr.contains("Permission denied") || stderr.contains("denied") {
            log::warn!("Permission denied copying to /Applications, trying with osascript");
            let osascript_output = tokio::process::Command::new("osascript")
                .arg("-e")
                .arg(format!(
                    "do shell script \"cp -R '{}' '/Applications/Ollama.app'\" with administrator privileges",
                    app_path.display()
                ))
                .output()
                .await
                .map_err(|e| friendly_err("请求管理员权限失败", e))?;

            if !osascript_output.status.success() {
                let err = String::from_utf8_lossy(&osascript_output.stderr);
                return Err(friendly_err("使用管理员权限安装失败，请手动将 Ollama.app 拖入应用程序目录", err));
            }
        } else {
            return Err(friendly_err("安装 Ollama 到应用程序目录失败", stderr));
        }
    }

    // 清理解压目录
    let _ = tokio::fs::remove_dir_all(&extract_dir).await;

    // 确保 ollama CLI 的软链接存在
    let ollama_symlink = PathBuf::from("/usr/local/bin/ollama");
    if !ollama_symlink.exists() {
        let cli_path = dest.join("Contents/Resources/ollama");
        if cli_path.exists() {
            let _ = tokio::process::Command::new("ln")
                .arg("-sf")
                .arg(&cli_path)
                .arg(&ollama_symlink)
                .output()
                .await;
        }
    }

    Ok(())
}

/// Linux：使用安装脚本，或者把 tgz 解压到 /usr/local/bin
pub(crate) async fn install_ollama_linux(installer_path: &PathBuf) -> Result<(), String> {
    let filename = installer_path
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_default();

    if filename.ends_with(".sh") {
        // 运行官方安装脚本
        let output = tokio::process::Command::new("sh")
            .arg(installer_path)
            .output()
            .await
            .map_err(|e| friendly_err("运行安装脚本失败", e))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(friendly_err("Ollama 安装脚本执行失败，请尝试手动安装", stderr));
        }
    } else if filename.ends_with(".tgz") || filename.ends_with(".tar.gz") {
        // 把可执行文件解压到 /usr/local/bin
        let output = tokio::process::Command::new("tar")
            .arg("-xzf")
            .arg(installer_path)
            .arg("-C")
            .arg("/usr/local/bin")
            .output()
            .await
            .map_err(|e| friendly_err("解压安装包失败", e))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stderr.contains("Permission denied") || stderr.contains("denied") {
                log::warn!("Permission denied extracting to /usr/local/bin, trying with pkexec");
                let pkexec_output = tokio::process::Command::new("pkexec")
                    .arg("tar")
                    .arg("-xzf")
                    .arg(installer_path)
                    .arg("-C")
                    .arg("/usr/local/bin")
                    .output()
                    .await
                    .map_err(|e| friendly_err("请求管理员权限失败", e))?;

                if !pkexec_output.status.success() {
                    let err = String::from_utf8_lossy(&pkexec_output.stderr);
                    return Err(friendly_err("使用管理员权限安装失败，请手动解压安装包到 /usr/local/bin", err));
                }
            } else {
                return Err(friendly_err("解压安装包失败，请检查磁盘空间和权限", stderr));
            }
        }
    } else {
        return Err(friendly_err("不支持的安装包格式，请重新下载", filename));
    }

    Ok(())
}
