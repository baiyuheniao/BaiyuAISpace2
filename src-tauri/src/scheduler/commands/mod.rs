// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use tauri::{AppHandle, Emitter, Manager, State};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use chrono::{Local, NaiveTime, Datelike};

use crate::db::DbState;
use super::types::*;
use super::db;
use super::check::{self, CheckStatus};
use crate::workspace::commands::{send_workspace_message, insert_workspace_log};

// ─── next_run_at 计算 ────────────────────────────────────────────────
#[tauri::command]
pub async fn schedule_create(
    request: CreateScheduleRequest,
    db_state: State<'_, DbState>,
) -> Result<Schedule, String> {
    create_schedule_record(request, None, None, &db_state).await
}

/// 创建并保存一个定时任务。`created_by` 为 `None` 表示用户创建；Agent 通过工具创建时
/// 传 `agent:<id>:<名字>`；`agent_cap` 是该工作组 Agent 创建任务数的上限，在插入的同一事务里判断。界面命令和 Agent 工具共用这一处，校验和字段补全保持一致。
pub async fn create_schedule_record(
    request: CreateScheduleRequest,
    created_by: Option<String>,
    agent_cap: Option<i64>,
    db_state: &DbState,
) -> Result<Schedule, String> {
    let request = normalize_condition_request(request)?;
    let next_run_at = compute_initial_next_run_at(&request)
        .ok_or_else(|| "无法计算下次运行时间，请检查调度参数".to_string())?;

    let now = chrono::Utc::now().timestamp_millis();
    let schedule = Schedule {
        id:               Uuid::new_v4().to_string(),
        name:             request.name.clone(),
        workspace_id:     request.workspace_id.clone(),
        target_agent_id:  request.target_agent_id.clone(),
        message:          request.message.clone(),
        kind:             request.kind.clone(),
        interval_minutes: request.interval_minutes,
        at_time:          request.at_time.clone(),
        weekday:          request.weekday,
        once_at:          request.once_at,
        check_script:     request.check_script.clone(),
        check_shell:      request.check_shell.clone(),
        trigger_mode:     request.trigger_mode.clone(),
        cooldown_minutes: request.cooldown_minutes,
        last_check_at:    None,
        last_check_status: None,
        last_check_output: None,
        last_condition_met: false,
        consecutive_errors: 0,
        created_by,
        next_run_at,
        last_run_at:      None,
        enabled:          true,
        created_at:       now,
        updated_at:       now,
    };

    let db = db_state.0.lock().await;
    let mut conn = rusqlite::Connection::open(&db.path).map_err(|e| e.to_string())?;
    match agent_cap {
        Some(cap) => {
            let inserted = db::insert_schedule_if_agent_capacity(&mut conn, &schedule, cap).map_err(|e| e.to_string())?;
            if !inserted {
                return Err(format!("本工作组里 Agent 创建的定时任务已达上限 {cap} 个，请先 delete 不用的"));
            }
        }
        None => db::insert_schedule(&conn, &schedule).map_err(|e| e.to_string())?,
    }
    Ok(schedule)
}

/// 校验并补全条件任务的参数；其他类型的任务原样返回，并清掉不该带的条件字段。
fn normalize_condition_request(mut request: CreateScheduleRequest) -> Result<CreateScheduleRequest, String> {
    if request.kind != ScheduleKind::Condition {
        request.check_script = None;
        request.check_shell = None;
        request.trigger_mode = None;
        request.cooldown_minutes = None;
        return Ok(request);
    }
    let script = request.check_script.as_deref().map(str::trim).unwrap_or("");
    if script.is_empty() {
        return Err("条件触发任务需要填写检测脚本".to_string());
    }
    request.check_script = Some(script.to_string());
    let shell = request.check_shell.as_deref().unwrap_or("");
    if !CHECK_SHELLS.contains(&shell) {
        return Err(format!("请选择脚本解释器（{}）", CHECK_SHELLS.join(" / ")));
    }
    if request.workspace_id.is_none() {
        return Err("条件触发任务需要绑定工作组，触发时才有地方发消息".to_string());
    }
    request.interval_minutes = Some(request.interval_minutes.unwrap_or(5).max(1));
    let mode = request.trigger_mode.clone().unwrap_or_else(|| "edge".to_string());
    if mode != "edge" && mode != "repeat" {
        return Err("触发模式只能是 edge 或 repeat".to_string());
    }
    request.trigger_mode = Some(mode.clone());
    request.cooldown_minutes = if mode == "repeat" { Some(request.cooldown_minutes.unwrap_or(60).max(1)) } else { None };
    Ok(request)
}

/// 条件任务保存前的"试运行"：跑一次脚本，返回结论、输出和耗时，不触发任何任务。
#[tauri::command]
pub async fn schedule_test_script(shell: String, script: String) -> Result<TestScriptResult, String> {
    if !CHECK_SHELLS.contains(&shell.as_str()) {
        return Err(format!("不支持的脚本解释器：{shell}"));
    }
    if script.trim().is_empty() {
        return Err("请先填写检测脚本".to_string());
    }
    let outcome = check::run_check_script(&shell, script.trim(), check::CHECK_TIMEOUT).await;
    Ok(TestScriptResult {
        status: outcome.status.as_str().to_string(),
        output: outcome.output,
        exit_code: outcome.exit_code,
        duration_ms: outcome.duration_ms,
    })
}

#[tauri::command]
pub async fn schedule_list(
    workspace_id: Option<String>,
    db_state: State<'_, DbState>,
) -> Result<Vec<Schedule>, String> {
    let db = db_state.0.lock().await;
    let conn = rusqlite::Connection::open(&db.path).map_err(|e| e.to_string())?;
    db::list_schedules(&conn, workspace_id.as_deref()).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn schedule_delete(
    id: String,
    db_state: State<'_, DbState>,
) -> Result<(), String> {
    let db = db_state.0.lock().await;
    let conn = rusqlite::Connection::open(&db.path).map_err(|e| e.to_string())?;
    db::delete_schedule(&conn, &id).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn schedule_toggle(
    id: String,
    db_state: State<'_, DbState>,
) -> Result<Schedule, String> {
    let db = db_state.0.lock().await;
    let conn = rusqlite::Connection::open(&db.path).map_err(|e| e.to_string())?;
    db::toggle_schedule(&conn, &id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("定时任务 {} 不存在", id))
}

// ============ ??? ============
//
// - timing: ???????????? / ?? / ?? / ???
// - runner: 30 ???????????????

mod runner;
mod timing;

pub use runner::run_scheduler_loop;
pub use timing::*;

#[cfg(test)]
mod tests;
