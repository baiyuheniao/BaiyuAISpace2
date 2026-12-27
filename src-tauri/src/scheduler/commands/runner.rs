// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ????????????????

use super::*;

pub async fn run_scheduler_loop(app_handle: AppHandle, cancel: CancellationToken) {
    log::info!("[scheduler] 调度循环已启动，每 30 秒检查一次");
    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                log::info!("[scheduler] 调度循环已停止");
                break;
            }
            _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {}
        }

        let now_ms = chrono::Utc::now().timestamp_millis();
        let db_state = app_handle.state::<DbState>();
        let db_path = {
            let db = db_state.0.lock().await;
            db.path.clone()
        };

        let due = match rusqlite::Connection::open(&db_path) {
            Ok(conn) => db::list_due_schedules(&conn, now_ms).unwrap_or_default(),
            Err(e) => { log::error!("[scheduler] 打开数据库失败: {}", e); continue; }
        };

        for schedule in due {
            if schedule.kind == ScheduleKind::Condition {
                // 检测脚本可能跑得比较久：放到独立任务里，既不阻塞其他定时任务，
                // 也用"检测中"集合防止同一个任务的检测重叠执行。
                if !CHECKS_IN_FLIGHT.lock().unwrap().insert(schedule.id.clone()) {
                    continue;
                }
                let app = app_handle.clone();
                let path = db_path.clone();
                tokio::spawn(async move {
                    run_condition_check(&app, &schedule, &path).await;
                    CHECKS_IN_FLIGHT.lock().unwrap().remove(&schedule.id);
                });
            } else {
                fire_schedule(&app_handle, &schedule, now_ms, &db_path).await;
            }
        }
    }
}

/// 正在检测中的条件任务 id。
static CHECKS_IN_FLIGHT: once_cell::sync::Lazy<std::sync::Mutex<std::collections::HashSet<String>>> =
    once_cell::sync::Lazy::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));

/// 把一次触发送达：发消息给工作组里的 Agent、写日志、通知前端。不碰数据库里的调度状态。
async fn deliver_trigger(app_handle: &AppHandle, schedule: &Schedule, message: &str) {
    // 1. 发消息到 workspace（如果有绑定）
    if let Some(workspace_id) = &schedule.workspace_id {
        let to = schedule.target_agent_id.as_deref().unwrap_or("all");
        send_workspace_message(app_handle, workspace_id, "system", to, message).await;
        insert_workspace_log(
            app_handle, workspace_id, None,
            "scheduled_trigger",
            format!("⏰ 定时任务「{}」触发：{}", schedule.name, message),
        ).await;
    }

    // 2. 推送事件到前端
    let _ = app_handle.emit("scheduler://triggered", ScheduleTriggeredEvent {
        schedule_id: schedule.id.clone(),
        schedule_name: schedule.name.clone(),
        workspace_id: schedule.workspace_id.clone(),
        target_agent_id: schedule.target_agent_id.clone(),
    });
}

async fn fire_schedule(app_handle: &AppHandle, schedule: &Schedule, now_ms: i64, db_path: &str) {
    log::info!("[scheduler] 触发定时任务「{}」(id={})", schedule.name, schedule.id);

    deliver_trigger(app_handle, schedule, &schedule.message).await;

    // 计算下次运行时间，更新 DB
    let next = compute_next_run_at(schedule, now_ms);
    let disable = schedule.kind == ScheduleKind::Once;
    if let Ok(conn) = rusqlite::Connection::open(db_path) {
        let _ = db::update_after_fire(&conn, &schedule.id, next, now_ms, disable);
    }
}

/// 一次检测之后对任务状态的改动。
#[derive(Debug, PartialEq, Eq)]
pub(super) struct CheckDecision {
    /// 有明确结论时的"条件是否成立"；出错时为 `None`，保持原值。
    pub(super) condition_met: Option<bool>,
    pub(super) consecutive_errors: i64,
    pub(super) fired: bool,
    pub(super) disable: bool,
}

/// 根据这次检测的结论决定：要不要触发、错误计数、是否自动停用。纯函数，便于测试。
pub(super) fn evaluate_check(schedule: &Schedule, status: &CheckStatus, now_ms: i64) -> CheckDecision {
    match status {
        CheckStatus::Error => {
            let errors = schedule.consecutive_errors + 1;
            CheckDecision { condition_met: None, consecutive_errors: errors, fired: false, disable: errors >= MAX_CONSECUTIVE_CHECK_ERRORS }
        }
        CheckStatus::Met | CheckStatus::NotMet => {
            let met = *status == CheckStatus::Met;
            let cooldown_ms = schedule.cooldown_minutes.unwrap_or(60).max(1) * 60_000;
            let fired = check::should_fire(
                schedule.trigger_mode.as_deref().unwrap_or("edge"),
                schedule.last_condition_met,
                met,
                schedule.last_run_at,
                now_ms,
                cooldown_ms,
            );
            CheckDecision { condition_met: Some(met), consecutive_errors: 0, fired, disable: false }
        }
    }
}

/// 条件任务的一次检测：跑脚本 → 判断要不要触发 → 更新检测状态并通知前端。
async fn run_condition_check(app_handle: &AppHandle, schedule: &Schedule, db_path: &str) {
    let shell = schedule.check_shell.as_deref().unwrap_or("sh");
    let script = schedule.check_script.as_deref().unwrap_or("");
    let outcome = check::run_check_script(shell, script, check::CHECK_TIMEOUT).await;
    let now_ms = chrono::Utc::now().timestamp_millis();
    log::info!(
        "[scheduler] 条件任务「{}」检测完成：{}（{} ms）",
        schedule.name, outcome.status.as_str(), outcome.duration_ms
    );

    let interval_ms = schedule.interval_minutes.unwrap_or(5).max(1) * 60_000;

    let CheckDecision { condition_met, consecutive_errors, fired, disable } =
        evaluate_check(schedule, &outcome.status, now_ms);

    if fired {
        let message = check::compose_trigger_message(&schedule.message, &outcome.output);
        deliver_trigger(app_handle, schedule, &message).await;
    }

    if disable {
        if let Some(workspace_id) = &schedule.workspace_id {
            insert_workspace_log(
                app_handle, workspace_id, None,
                "scheduled_trigger",
                format!(
                    "⚠️ 条件任务「{}」连续 {} 次检测出错，已自动停用：{}",
                    schedule.name, consecutive_errors, outcome.output
                ),
            ).await;
        }
    }

    if let Ok(conn) = rusqlite::Connection::open(db_path) {
        let update = db::CheckUpdate {
            next_run_at: now_ms + interval_ms,
            checked_at: now_ms,
            status: outcome.status.as_str(),
            output: &outcome.output,
            condition_met,
            consecutive_errors,
            fired,
            disable,
        };
        if let Err(e) = db::update_after_check(&conn, &schedule.id, &update) {
            log::error!("[scheduler] 保存检测结果失败: {}", e);
        }
    }

    let _ = app_handle.emit("scheduler://checked", ScheduleCheckedEvent {
        schedule_id: schedule.id.clone(),
        schedule_name: schedule.name.clone(),
        workspace_id: schedule.workspace_id.clone(),
        status: outcome.status.as_str().to_string(),
        fired,
        auto_disabled: disable,
    });
}

// ─── Tauri 命令 ─────────────────────────────────────────────────────────
