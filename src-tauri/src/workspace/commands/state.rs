// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

pub(crate) const PROPOSAL_TIMEOUT_SECS: u64 = 600;
// 单次唤醒的工具轮上限原是写死的常量 8，现改为每个 Agent 可配
// （`WorkspaceAgent::max_tool_rounds`，默认 20，见 types.rs）。

/// 会议轮次（屏障式签到）不计入 Agent 的工具轮上限，否则长会议会被正常
/// 工具轮上限拦腰截断；这个总轮数是防失控的兜底保险丝。
pub(crate) const MAX_TOTAL_ROUNDS_PER_WAKE: u32 = 500;
// 每次唤醒回放的历史条数原是写死的常量 40，现按 Agent 可配
// （`WorkspaceAgent::history_limit`，默认 40，见 types.rs）。

/// 唤醒频率护栏：滑动窗口内唤醒次数超过这个数就自动暂停这个 Agent，防止
/// Agent 间来回搭话失控、无节制消耗 API 调用（多 Agent 自主互聊没有刹车的
/// 那个风险）。正常使用（人工来回对话、一场会议）远远达不到这个频率。
/// 暂停是冷却式的：`WAKE_RATE_COOLDOWN_SECS` 后自动恢复并通知；如果同一个
/// Agent 连续 `WAKE_RATE_ESCALATION_THRESHOLD` 次触发（中间没有一次正常唤醒
/// 把连续计数清零），说明短冷却压不住，升级为 `WAKE_RATE_ESCALATED_COOLDOWN_SECS`
/// 的长冷却，并额外给主 Agent 发消息让它介入判断。
pub(crate) const WAKE_RATE_WINDOW_SECS: i64 = 300;

pub(crate) const MAX_WAKES_PER_WINDOW: usize = 20;

pub(crate) const WAKE_RATE_COOLDOWN_SECS: i64 = 300;

pub(crate) const WAKE_RATE_ESCALATION_THRESHOLD: u32 = 3;

pub(crate) const WAKE_RATE_ESCALATED_COOLDOWN_SECS: i64 = 3600;

/// 一个运行中 Agent 的唤醒信号 + 停止开关。只存在于内存里，但 `main.rs` 的
/// `setup()` 在启动时会对每个活跃 Agent 再调一次 `start_agent_loop`（走的是
/// 同一个函数），所以应用重启后各工作组的 Agent 会恢复运行，而不是永久沉睡。
pub struct AgentHandle {
    pub notify: Arc<Notify>,
    pub cancel: CancellationToken,
}

/// 运行中 Agent 循环的注册表，key 是 agent id（id 是 UUID，天然全局唯一，
/// 所以跨工作组用一个扁平 map 就够了）。
#[derive(Default)]
pub struct WorkspaceState(pub Arc<Mutex<HashMap<String, AgentHandle>>>);

/// 用户对主 Agent 的 `workspace_create_agent` 提议做出的决定。`Approved`
/// 携带的是*最终*的 request，由前端确认卡片填入（它会补上 `api_config_id`/
/// `base_url`，这些是模型不可能知道的）。
pub enum ProposalDecision {
    Approved(Box<CreateAgentRequest>),
    Rejected,
}

#[derive(Default)]
pub struct PendingProposals(pub Arc<Mutex<HashMap<String, oneshot::Sender<ProposalDecision>>>>);

/// 一个子 Agent 待处理的 `workspace_sleep` 请求，key 是生成的 request id。
/// 由主 Agent 调用 `workspace_approve_sleep`/`workspace_reject_sleep` 解决，
/// 或者由用户通过 `workspace_resolve_sleep_request` 直接越权处理——谁先到谁
/// 生效，因为把这条记录从 map 里摘掉这个动作本身就等于拿到了处理权。
#[derive(Default)]
pub struct PendingSleepRequests(pub Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>);

/// 等待裁决的"追加工具轮数"申请，键为 request_id。子 Agent 在本次唤醒的
/// 工具轮配额不够用时通过 `workspace_request_more_rounds` 发起申请并阻塞等待；
/// 主 Agent 用 `workspace_approve_more_rounds`/`workspace_reject_more_rounds`
/// 裁决，用户也可以通过 `workspace_resolve_rounds_request` 越权处理——谁先
/// 摘走 sender，谁的决定生效。超时/取消一律视为拒绝（申请方走强制收尾）。
#[derive(Default)]
pub struct PendingRoundsRequests(pub Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>);

/// 一个待处理的 `workspace_asks` 问题，key 是生成的 question id。由用户通过
/// `workspace_resolve_question` 回答来解决。
#[derive(Default)]
pub struct PendingQuestions(pub Arc<Mutex<HashMap<String, oneshot::Sender<String>>>>);

/// 一个待处理的 MCP 工具调用审批，key 是生成的 approval id。只有在发起调用
/// 的 Agent `require_tool_approval` 为 true 时才会触发——见 `dispatch_tool_call`
/// 的兜底分支。
#[derive(Default)]
pub struct PendingToolApprovals(pub Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>);

/// 每个 Agent 最近的唤醒时间戳（毫秒），是个固定大小的滑动窗口——用来防止
/// 失控互相搭话：如果一个 Agent 在 `WAKE_RATE_WINDOW_SECS` 内被唤醒次数超过
/// `MAX_WAKES_PER_WINDOW`，就自动暂停它。刻意只存内存不落库，因为重启会
/// 自然把计数清零，这没问题——这个护栏只需要在单次运行会话内抓住失控行为
/// 就够了。
#[derive(Default)]
pub struct WakeRateState(pub Arc<Mutex<HashMap<String, VecDeque<i64>>>>);

/// 每个 Agent 当前这一次自动暂停的"版本号"（`token`）+ 连续触发计数。
/// `token` 用来让冷却计时器在到点时确认自己对应的仍是最新一次自动暂停——
/// 如果期间用户手动暂停/恢复过，或者又触发了一次新的自动暂停，`token` 会
/// 变化，旧计时器发现对不上就直接放弃，不会去覆盖更新的状态。
#[derive(Default, Clone, Copy)]
pub struct AutoPauseEntry {
    pub consecutive_trips: u32,
    pub token: u64,
}

#[derive(Default)]
pub struct AutoPauseState(pub Arc<Mutex<HashMap<String, AutoPauseEntry>>>);
