// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 跨领域共享的小工具：面向用户的错误提示、隐藏控制台窗口。

/// 生成面向用户的友好错误提示：原始错误（Rust/HTTP/进程 stderr 等技术细节）
/// 只写入日志供排查问题用，返回给前端弹窗的只有中文说明 + 可执行的下一步。
pub(crate) fn friendly_err<E: std::fmt::Display>(headline: &str, detail: E) -> String {
    log::error!("{}（详情：{}）", headline, detail);
    headline.to_string()
}

/// 防止从这个 GUI 应用启动控制台子进程（例如 `ollama.exe`）时，
/// Windows 原本会一闪而过弹出的控制台窗口。
pub(crate) fn hide_console_window(cmd: &mut tokio::process::Command) -> &mut tokio::process::Command {
    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}
