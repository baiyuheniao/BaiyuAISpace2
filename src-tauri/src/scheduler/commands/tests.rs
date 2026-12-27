// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ?????????

use super::*;
use super::runner::{evaluate_check, CheckDecision};


fn condition_schedule() -> Schedule {
    Schedule {
        id: "s1".into(), name: "磁盘检测".into(), workspace_id: Some("w1".into()), target_agent_id: None,
        message: "磁盘快满了".into(), kind: ScheduleKind::Condition,
        interval_minutes: Some(5), at_time: None, weekday: None, once_at: None,
        check_script: Some("exit 0".into()), check_shell: Some("sh".into()),
        trigger_mode: Some("edge".into()), cooldown_minutes: None,
        last_check_at: None, last_check_status: None, last_check_output: None,
        last_condition_met: false, consecutive_errors: 0, created_by: None,
        next_run_at: 0, last_run_at: None, enabled: true, created_at: 0, updated_at: 0,
    }
}

fn request() -> CreateScheduleRequest {
    CreateScheduleRequest {
        name: "磁盘检测".into(), workspace_id: Some("w1".into()), target_agent_id: None,
        message: "磁盘快满了".into(), kind: ScheduleKind::Condition,
        interval_minutes: None, at_time: None, weekday: None, once_at: None,
        check_script: Some("  exit 0  ".into()), check_shell: Some("sh".into()),
        trigger_mode: None, cooldown_minutes: None,
    }
}

#[test]
fn a_met_check_fires_on_the_first_success_then_stays_quiet_in_edge_mode() {
    let mut s = condition_schedule();
    let first = evaluate_check(&s, &CheckStatus::Met, 1_000);
    assert_eq!(first, CheckDecision { condition_met: Some(true), consecutive_errors: 0, fired: true, disable: false });

    s.last_condition_met = true; // 上一次检测已经成立
    let second = evaluate_check(&s, &CheckStatus::Met, 2_000);
    assert!(!second.fired, "一直成立不能反复触发");

    let cleared = evaluate_check(&s, &CheckStatus::NotMet, 3_000);
    assert_eq!(cleared.condition_met, Some(false));
    s.last_condition_met = false;
    assert!(evaluate_check(&s, &CheckStatus::Met, 4_000).fired, "恢复成立后再次触发");
}

#[test]
fn errors_keep_the_last_known_state_and_disable_the_task_after_too_many_in_a_row() {
    let mut s = condition_schedule();
    s.last_condition_met = true;
    s.consecutive_errors = MAX_CONSECUTIVE_CHECK_ERRORS - 2;

    let one = evaluate_check(&s, &CheckStatus::Error, 1_000);
    assert_eq!(one.condition_met, None, "出错不能改变上次的结论");
    assert!(!one.fired && !one.disable);

    s.consecutive_errors = MAX_CONSECUTIVE_CHECK_ERRORS - 1;
    let last = evaluate_check(&s, &CheckStatus::Error, 2_000);
    assert!(last.disable, "连续出错达到上限要自动停用");
    assert_eq!(last.consecutive_errors, MAX_CONSECUTIVE_CHECK_ERRORS);

    // 一次成功的检测会清零错误计数
    s.consecutive_errors = 3;
    assert_eq!(evaluate_check(&s, &CheckStatus::NotMet, 3_000).consecutive_errors, 0);
}

#[test]
fn repeat_mode_uses_the_cooldown_from_the_last_trigger() {
    let mut s = condition_schedule();
    s.trigger_mode = Some("repeat".into());
    s.cooldown_minutes = Some(10);
    s.last_condition_met = true;
    s.last_run_at = Some(0);
    assert!(!evaluate_check(&s, &CheckStatus::Met, 5 * 60_000).fired);
    assert!(evaluate_check(&s, &CheckStatus::Met, 10 * 60_000).fired);
}

#[test]
fn condition_requests_are_validated_and_filled_with_defaults() {
    let ok = normalize_condition_request(request()).unwrap();
    assert_eq!(ok.check_script.as_deref(), Some("exit 0"), "脚本两端的空白要去掉");
    assert_eq!(ok.interval_minutes, Some(5));
    assert_eq!(ok.trigger_mode.as_deref(), Some("edge"));
    assert_eq!(ok.cooldown_minutes, None);

    let mut repeat = request();
    repeat.trigger_mode = Some("repeat".into());
    assert_eq!(normalize_condition_request(repeat).unwrap().cooldown_minutes, Some(60));

    let mut zero = request();
    zero.interval_minutes = Some(0);
    assert_eq!(normalize_condition_request(zero).unwrap().interval_minutes, Some(1), "间隔至少 1 分钟");

    let mut empty = request();
    empty.check_script = Some("   ".into());
    assert!(normalize_condition_request(empty).is_err());

    let mut bad_shell = request();
    bad_shell.check_shell = Some("fish".into());
    assert!(normalize_condition_request(bad_shell).is_err());

    let mut no_workspace = request();
    no_workspace.workspace_id = None;
    assert!(normalize_condition_request(no_workspace).is_err());

    let mut bad_mode = request();
    bad_mode.trigger_mode = Some("always".into());
    assert!(normalize_condition_request(bad_mode).is_err());
}

#[test]
fn non_condition_requests_drop_any_script_fields() {
    let mut interval = request();
    interval.kind = ScheduleKind::Interval;
    interval.interval_minutes = Some(30);
    let normalized = normalize_condition_request(interval).unwrap();
    assert!(normalized.check_script.is_none() && normalized.check_shell.is_none(), "非条件任务不能带脚本");
}

#[test]
fn a_new_condition_task_is_checked_right_away() {
    let before = chrono::Utc::now().timestamp_millis();
    let next = compute_initial_next_run_at(&normalize_condition_request(request()).unwrap()).unwrap();
    assert!(next >= before && next <= before + 5_000);
}
