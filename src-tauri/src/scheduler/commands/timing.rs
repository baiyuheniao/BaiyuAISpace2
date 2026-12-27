// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ???????????? / ?? / ?? / ???

use super::*;

/// 为新创建的定时任务计算首次（或下一次）的 `next_run_at`。
/// 仅当数据不一致时（例如 `Once` 类型却没有 `once_at`）才会返回 `None`。
pub fn compute_initial_next_run_at(req: &CreateScheduleRequest) -> Option<i64> {
    let now = chrono::Utc::now().timestamp_millis();
    match req.kind {
        ScheduleKind::Once => req.once_at,
        ScheduleKind::Interval => {
            let mins = req.interval_minutes.unwrap_or(60);
            Some(now + mins * 60_000)
        }
        ScheduleKind::Daily => {
            let at = req.at_time.as_deref()?;
            next_daily_occurrence(at, now)
        }
        ScheduleKind::Weekly => {
            let at = req.at_time.as_deref()?;
            let wd = req.weekday.unwrap_or(0);
            next_weekly_occurrence(at, wd as u32, now)
        }
        // 条件任务创建后马上做第一次检测
        ScheduleKind::Condition => Some(now),
    }
}

/// 在 `after_ms` 之后（含）最近一次到达 `HH:MM`（本地时间）的时刻。
fn next_daily_occurrence(at_time: &str, after_ms: i64) -> Option<i64> {
    let t = NaiveTime::parse_from_str(at_time, "%H:%M").ok()?;
    let after = chrono::DateTime::from_timestamp_millis(after_ms)?;
    let local_after = after.with_timezone(&Local);
    let candidate = local_after.date_naive().and_time(t);
    let candidate_ms = candidate.and_local_timezone(Local).single()?.timestamp_millis();
    if candidate_ms > after_ms {
        Some(candidate_ms)
    } else {
        let tomorrow = (local_after + chrono::Duration::days(1)).date_naive().and_time(t);
        Some(tomorrow.and_local_timezone(Local).single()?.timestamp_millis())
    }
}

/// 下一次到达星期 `wd`（0=周一…6=周日）本地时间 `HH:MM` 的时刻。
fn next_weekly_occurrence(at_time: &str, wd: u32, after_ms: i64) -> Option<i64> {
    let t = NaiveTime::parse_from_str(at_time, "%H:%M").ok()?;
    let after = chrono::DateTime::from_timestamp_millis(after_ms)?;
    let local_after = after.with_timezone(&Local);
    let current_wd = local_after.weekday().num_days_from_monday();
    let mut days_ahead = wd as i64 - current_wd as i64;
    if days_ahead < 0 { days_ahead += 7; }
    let candidate = (local_after + chrono::Duration::days(days_ahead)).date_naive().and_time(t);
    let candidate_ms = candidate.and_local_timezone(Local).single()?.timestamp_millis();
    if candidate_ms > after_ms {
        Some(candidate_ms)
    } else {
        let next = (local_after + chrono::Duration::days(days_ahead + 7)).date_naive().and_time(t);
        Some(next.and_local_timezone(Local).single()?.timestamp_millis())
    }
}

/// 在定时任务刚刚触发之后，计算下一次的 `next_run_at`。
pub fn compute_next_run_at(schedule: &Schedule, fired_at_ms: i64) -> Option<i64> {
    match schedule.kind {
        ScheduleKind::Once => None, // 触发后会被禁用
        ScheduleKind::Interval | ScheduleKind::Condition => {
            let mins = schedule.interval_minutes.unwrap_or(60);
            Some(fired_at_ms + mins * 60_000)
        }
        ScheduleKind::Daily => {
            let at = schedule.at_time.as_deref()?;
            let fired = chrono::DateTime::from_timestamp_millis(fired_at_ms)?;
            let fired_local = fired.with_timezone(&Local);
            let t = NaiveTime::parse_from_str(at, "%H:%M").ok()?;
            let tomorrow = (fired_local + chrono::Duration::days(1)).date_naive().and_time(t);
            Some(tomorrow.and_local_timezone(Local).single()?.timestamp_millis())
        }
        ScheduleKind::Weekly => {
            let at = schedule.at_time.as_deref()?;
            let wd = schedule.weekday.unwrap_or(0);
            let fired = chrono::DateTime::from_timestamp_millis(fired_at_ms)?;
            let fired_local = fired.with_timezone(&Local);
            let t = NaiveTime::parse_from_str(at, "%H:%M").ok()?;
            let next_week_base = (fired_local + chrono::Duration::days(7)).date_naive();
            let current_wd = next_week_base.weekday().num_days_from_monday() as i64;
            let mut days_ahead = wd - current_wd;
            if days_ahead < 0 { days_ahead += 7; }
            let target = (next_week_base + chrono::Duration::days(days_ahead)).and_time(t);
            Some(target.and_local_timezone(Local).single()?.timestamp_millis())
        }
    }
}

// ─── 后台调度循环 ──────────────────────────────────────────────
