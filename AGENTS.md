# AGENTS.md

This file provides guidance to Codex (Codex.ai/code) when working with code in this repository.

## 项目概况

BaiyuAISpace2 是一个 Tauri 2 桌面应用（Windows 为主力平台）：轻量级 LLM 客户端 + Agent 开发环境。
Rust 后端（`src-tauri/`）+ Vue 3 / TypeScript 前端（`src/`），SQLite 本地存储，UI 与提交信息均为中文。

## 常用命令

```bash
pnpm install                       # 安装前端依赖
pnpm build                         # vue-tsc --noEmit + vite build（前端类型检查兼构建门禁）
pnpm tauri dev                     # 开发模式（真窗口 + vite HMR，首次 ~25s）
pnpm tauri build                   # 生产构建。修完代码后必须跑它验证编译（用户硬性要求）
cd src-tauri && cargo build        # 仅后端 debug 编译（比 tauri build 快，日常验证用）
pnpm lint                          # eslint --fix（.vue/.ts/.tsx）
pnpm format                        # prettier
```

- **构建顺序**：`cargo build` 编译期读取 `dist/`（tauri.conf.json 的 `frontendDist`），
  从未跑过 `pnpm build` 时先跑它，否则 cargo 直接 panic。
- **测试**：CI（`.github/workflows/ci.yml`）在 Windows / Ubuntu 上跑 `pnpm build`、
  `cargo check` 与 `cargo test`；Rust 侧 `cargo test` 现有 171 个用例（含
  `workspace_smoke_test.rs` 冒烟测试），前端没有自动化测试，行为靠
  `docs/MANUAL_TEST_CHECKLIST.md` 手测。本地门禁：`pnpm build` + `cargo build`
  （改了后端逻辑再加 `cargo test`）。
- 以 Agent 身份启动/操作/截图应用：用 `run-baiyuaispace2` skill（CDP driver），
  不要用 `pnpm tauri dev`。注意 WebView2 profile 锁：同一时刻只能跑一个实例。

## 架构

数据流单向：**Vue 视图 → Pinia store → `invoke` Tauri command → Rust 模块 → SQLite/外部 API**。
前后端各按领域一一对应，找代码时先定位领域：

| 领域 | 前端 | 后端 |
|---|---|---|
| 聊天 / LLM 调用 | `src/views/ChatView.vue` + `src/stores/chat.ts` | `src-tauri/src/llm/` |
| Agent Team（多 Agent 工作组） | `AgentTeamView.vue` + `stores/workspace.ts` | `src-tauri/src/workspace/` |
| RAG 知识库 | `KnowledgeBaseView.vue` + `stores/knowledgeBase.ts` | `src-tauri/src/knowledge_base/` |
| MCP 工具 | `MCPView.vue` + `stores/mcp.ts` | `mcp/`（含 `builtin.rs`、`file_tools.rs`） |
| 本地部署（Ollama/LM Studio） | `LocalDeployView.vue` + 对应 stores | `local_model/` |
| Skill | `SkillsView.vue` + `stores/skills.ts` | `skills/` |
| 迁移中心 / 订阅连接 | 设置页 | `importer/`、`subscription/` |
| 定时任务 | `SchedulerView.vue` + `stores/scheduler.ts` | `src-tauri/src/scheduler/` |

关键单点：

- **`src-tauri/src/llm/` 是全部 15+ 家 LLM 服务商的对接层**（原 `commands/llm.rs`，
  6185 行的单文件已按职责拆成 `mod.rs` / `types.rs` / `provider.rs` / `providers/` /
  `request.rs` / `stream.rs` / `turn.rs` / `compact.rs` / `commands.rs`）：`provider.rs` 的
  `PROVIDER_CONFIGS` 定义服务商清单/端点/认证方式；`providers/` 下每家服务商一个模块
  （`anthropic.rs` / `google.rs` / `openai.rs` 各自实现请求体与 SSE 解析，其余模块只放该家
  的思考开关、保留思考参数、强度档位等差异）；`request.rs` / `stream.rs` 只做通用流程与分发，
  `turn.rs` 跑多轮 MCP 工具调用循环。改任何服务商行为都在 `providers/` 里。各家 API 的核对结论
  沉淀在 `docs/api-manuals/`，改对接代码前先读对应手册（系统性核对用 `audit-llm-providers` skill）。
- `main.rs` 注册所有 command 并 `app.manage()` 各领域 state（DbState、KbState、
  WorkspaceState 等）；新增 command 记得两处都登记。
- `db/` 是主 SQLite 层（`mod.rs` 放 Database/DbState 与建表迁移，其余文件按表分）；knowledge_base 和 workspace 各有自己的 `db.rs`。
  API 密钥走 `secure_storage.rs` 本地加密，不进普通表。
- 前端路由是 hash 模式（`createWebHashHistory`）；Pinia 用 persistedstate 持久化。

## 运行时数据位置（两个目录名不同，别找错）

- 日志：`%APPDATA%\BaiyuAISpace2\logs\app_<date>.log`
- SQLite 数据库 + WebView2 profile：`%APPDATA%\com.baiyu.aispace\`

## 项目约定

- **提交**：未经用户明确要求不 commit/push。信息风格 `feat:`/`fix:`/`chore:` + 中文摘要。
- **合并流程**：不要直接往 `main` 提交或推送，所有改动一律走 PR（从 `main` 拉分支，
  分支名 `claude/<简述>`），这样 Codex 能对 PR 做 Review。PR 由用户审核后自己合并，
  Agent 不要合并。PR 描述写清改动、验证情况、没验证的部分，并用 `Closes #编号` 关联 Issue。
  Codex 的 Review 意见按「先核实是否成立，成立就修并补测试，不成立就说明理由」处理。
  叠在另一个未合并 PR 之上的 PR（堆叠 PR），要在底座 PR 合并后立刻把目标分支改成 `main`，
  否则会合进已经废弃的分支，改动到不了 `main`。
  （如果你是Copilot，但是读到了这个文件，分支名开头请不要使用claude，请使用copilot。Codex同理，如果你是Codex，分支名开头请使用codex）
- **UI**：严格的黑白编辑设计系统——无彩色、无圆角、指定字体与缓动曲线。
  动 UI 前必读 `design-system` skill；token 权威源是 `src/styles/variables.scss`。
  做布局/交互重构（把页面改成用户想象的样子）用 `ui-refactor` skill。
  所有提示/报错/警告统一走左下角弹窗机制；表单必须写中文 placeholder。
- **超时**：流式响应与大文件下载禁用总超时，只用读间隔超时（历史上因此出过五处 bug）。
- **发版**：用户说"打 Tag / 推送 / 发布"时，打完 tag 推送后要把草稿 Release 的正文写好
  （风格见历史 Release：`更新内容：` + 一段"人话"要点列表，每条说清用户能看到的变化，
  末尾固定一行 Assets 说明），**并把正文内容原样贴给用户看**，再提醒用户去发布草稿。
- **汇报**：发现问题除技术描述外，附一段人话解释；用户不在场时用钉钉 MCP 通知结果。
- 项目级 skills 在 `.Codex/skills/`：`run-baiyuaispace2`（启动/驱动应用）、
  `self-test`（完整测试流程）、`audit-llm-providers`（API 手册审计）、
  `handle-issues`（GitHub Issue 处理）、`debug-from-logs`（报障排查）、
  `design-system`（UI 规范）、`ui-refactor`（布局/交互重构）。对应任务先用 skill，别从零推导。
