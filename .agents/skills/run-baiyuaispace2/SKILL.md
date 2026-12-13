---
name: run-baiyuaispace2
description: Build, run, and drive the BaiyuAISpace2 Tauri desktop app on Windows. Use when asked to start BaiyuAISpace2, build it, take a screenshot of its UI, or interact with its running window (click, navigate, evaluate JS, read state).
---

BaiyuAISpace2 is a Tauri 2 desktop app: Rust backend (`src-tauri/`) + Vue 3
frontend (`src/`), rendered in the OS's native WebView2 (Windows). For
agent/automated use, drive it via
`.Codex/skills/run-baiyuaispace2/driver.mjs`, which talks to the running
app's WebView2 over the Chrome DevTools Protocol (CDP) — no Playwright or
other browser-automation dependency needed, just Node's built-in
`fetch`/`WebSocket`/`child_process`.

This is a single-app repo — all paths below are relative to the repo root.

## Prerequisites

Verified present in this environment:

```bash
node -v      # v22.14.0 (Node 22's built-in global WebSocket is what the driver uses)
pnpm -v      # 11.8.0
cargo --version    # cargo 1.96.0
rustc --version    # rustc 1.96.0
```

If `pnpm` is missing: `npm install -g pnpm`. Windows ships WebView2 on
Windows 11 / most Windows 10 installs already — this app's window IS a
WebView2 host, so if WebView2 Runtime isn't present the app won't even
open a window (see Troubleshooting).

## Build

```bash
pnpm install
pnpm build                          # builds the frontend → dist/
cd src-tauri && cargo build         # debug build, faster than --release
```

This produces `src-tauri/target/debug/BaiyuAISpace2.exe`. **Order
matters**: `cargo build` reads `dist/` at compile time
(`frontendDist: "../dist"` in `tauri.conf.json`) — running it before
`pnpm build` has ever populated `dist/` panics with `The 'frontendDist'
configuration is set to "../dist" but this path doesn't exist`.

## Run (agent path)

```bash
node .Codex/skills/run-baiyuaispace2/driver.mjs launch
node .Codex/skills/run-baiyuaispace2/driver.mjs screenshot out.png
node .Codex/skills/run-baiyuaispace2/driver.mjs nav mcp
node .Codex/skills/run-baiyuaispace2/driver.mjs click "本地部署"
node .Codex/skills/run-baiyuaispace2/driver.mjs eval "document.title"
node .Codex/skills/run-baiyuaispace2/driver.mjs quit
```

`launch` copies the exe into a staging folder outside the repo
(`%LOCALAPPDATA%\BaiyuAISpace-driver\`) and spawns **that** copy
detached, with
`WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9333`, then
polls `http://127.0.0.1:9333/json/version` until it responds. The staging
step is not cosmetic — see [启动位置](#启动位置必须是-target-以外) below.
Every other subcommand is a short-lived process that connects fresh to that
CDP port, does one thing, and exits — there's no REPL/tmux to manage, since
the app itself keeps running independently between commands (this
environment has no `tmux`, which is why the driver is shaped as discrete
subcommands instead of a REPL). The spawned PID is recorded in
`driver.state.json` next to the driver, so `quit` only ever kills the
instance the driver itself started — never an instance you (or the user)
launched by hand.

### Commands

| command | what it does |
|---|---|
| `launch [exe-path]` | 把 exe 复制到暂存目录后 detached 启动（带 CDP），等 9333 端口，记录 PID。默认用 `src-tauri/target/debug/BaiyuAISpace2.exe` |
| `screenshot <file>` | `Page.captureScreenshot` → PNG saved to `<file>` |
| `eval "<js>"` | `Runtime.evaluate` in the page, prints the value |
| `nav <route>` | sets `location.hash` directly — e.g. `nav mcp`, `nav local-deploy`, `nav knowledge-base`, `nav history`, `nav settings`, `nav ""` for chat |
| `click "<text>"` | finds a `button` / nav-item / link / `[role=button]` whose text includes `<text>`, dispatches a real `click` event on it |
| `quit` | kills the PID `launch` recorded, clears state |

Override the CDP port with `BAIYU_CDP_PORT` if 9333 is taken.

## Run (human path)

```bash
pnpm tauri dev    # rebuilds + opens a real window, ~25s first run. Ctrl-C to stop.
```

Verified this opens a window titled "BaiyuAISpace" — but it gives you no
programmatic handle on the UI, and it also spawns several `node`
helper processes (vite dev server) alongside the app process. Useless
for an agent; use the driver instead.

## Test

No automated test suite exists in this repo (no `test` script in
`package.json`, no `#[test]` modules in `src-tauri/src`). `pnpm build`
(runs `vue-tsc --noEmit` then `vite build`) and `cargo check` /
`cargo build` in `src-tauri/` are the closest thing to a correctness gate.

## Gotchas

- **启动位置：必须是 target 以外。** 直接在 `src-tauri/target/debug/` 或
  `target/release/` 里启动 exe，WebView2 的浏览器进程会在启动阶段崩溃
  （事件日志：`msedgewebview2.exe` → `msedge_elf.dll`，异常码 `0x80000003`；
  对 Rust 一侧表现为 `failed to create webview: WebView2 error:
  WindowsError(Error { code: HRESULT(0x800700AA), message: "请求的资源在使用中" })`），
  进程活着但窗口只剩一个 16×16 的空壳，CDP 端口永远不开。
  把**同一份 exe** 复制到 `%LOCALAPPDATA%` 下的普通目录再启动就一切正常
  （已做 A/B 对照：同一 exe 仅路径不同；已安装版
  `%LOCALAPPDATA%\BaiyuAISpace\BaiyuAISpace2.exe` 也正常）。
  `driver.mjs launch` 已自动做这步暂存，无需手工处理；若手工启动，照做即可：
  ```powershell
  $dst = "$env:LOCALAPPDATA\BaiyuAISpace-driver"; New-Item -ItemType Directory -Force $dst | Out-Null
  Copy-Item src-tauri\target\debug\BaiyuAISpace2.exe $dst -Force
  $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS='--remote-debugging-port=9333'
  Start-Process "$dst\BaiyuAISpace2.exe"
  ```
  别把这条误判成「WebView2 运行时坏了」：Edge / 其他 WebView2 应用同时是好的，
  换 profile 目录也没用（新目录会从 `0x800700AA` 变成 `0x8000FFFF`）。
- **Two instances can't share the WebView2 profile.** Launching a second
  `BaiyuAISpace2.exe` while one is already running (debug or release,
  doesn't matter) fails with `failed to create webview: WebView2 error:
  WindowsError(Error { code: HRESULT(0x8007139F), ... })` — and the
  broken instance's process still shows up in `Get-Process` with no
  webview ever rendering. Close every running `BaiyuAISpace2.exe`
  before `launch`. Before closing anything, check whether it's actually
  yours:
  ```powershell
  Get-CimInstance Win32_Process -Filter "Name='BaiyuAISpace2.exe'" | Select ProcessId,CreationDate,CommandLine
  ```
  A release-build path or a creation time that predates your own
  `launch` call likely means the user opened it themselves — ask before
  closing that one; only `driver.mjs quit` (or killing a PID you just
  saw `launch` print) is unambiguously safe to do without asking.
- **`WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` only takes effect on a clean
  launch**, not on an already-running instance — confirmed working (`curl
  http://127.0.0.1:9333/json/version` returns real CDP info) once nothing
  else is holding the profile.
- **Not every view has an `<h1>`.** `SettingsView`/`MCPView`/
  `LocalDeployView` use `<h1 class="page-title">`, but `KnowledgeBaseView`
  titles its header with a different element — `eval "document.
  querySelector('h1')?.textContent"` prints `undefined` there even though
  the page rendered correctly. Take a screenshot to confirm navigation,
  don't rely on one selector.
- **Routing is hash-based** (`createWebHashHistory`), so the CDP page URL
  is always `http://tauri.localhost/#/<route>` — `nav` setting
  `location.hash` directly is more reliable than hunting for a sidebar
  link, especially for things not in the nav menu.
- **The app's log file and its app-data folder use different names.**
  Logs land in `%APPDATA%\BaiyuAISpace2\logs\app_<date>.log`, but the
  SQLite db and WebView2 profile live under `%APPDATA%\com.baiyu.aispace\`
  (from `identifier: "com.baiyu.aispace"` in `tauri.conf.json`). Don't go
  looking for the db next to the logs.

## Troubleshooting

- **`failed to create webview: WebView2 error: ... HRESULT(0x8007139F)`**
  in `%APPDATA%\BaiyuAISpace2\logs\app_<date>.log`: another instance has
  the WebView2 profile locked. Close all `BaiyuAISpace2.exe` and retry.
- **`driver.mjs launch` exits with "App did not open the CDP port in
  time"**: first check for a stale instance (`Get-Process -Name
  BaiyuAISpace2`) — but also make sure you're not launching straight from
  `src-tauri/target/**` (see 启动位置 in Gotchas above; `launch` stages the
  exe automatically, a hand-rolled `Start-Process target\debug\...` does not).
- **`driver.mjs screenshot`/`eval`/`click`/`nav` fail with `No page target
  found`**: the app isn't running with the debug port open. Run `launch`
  first, or check `curl http://127.0.0.1:9333/json`.
- **`cargo build` panics with `The 'frontendDist' configuration is set to
  "../dist" but this path doesn't exist`**: run `pnpm build` first.
