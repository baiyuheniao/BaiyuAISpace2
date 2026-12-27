// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ????????????

use super::*;

// ==================== 额度响应解析 ====================

/// 把各家不同的 usage 响应归一化成窗口列表
pub(super) fn parse_quota(provider: &str, json: &Value) -> Result<SubscriptionQuota, String> {
    let mut windows = Vec::new();
    let mut plan = None;

    match provider {
        "anthropic" => {
            // {"five_hour": {"utilization": 0..1, "resets_at": ...}, "seven_day": ..., ...}
            let labels = [
                ("five_hour", "5 小时窗口"),
                ("seven_day", "7 天窗口"),
                ("seven_day_sonnet", "7 天（Sonnet）"),
                ("seven_day_opus", "7 天（Opus）"),
                ("seven_day_coder", "7 天（Coder）"),
                ("primary", "主要窗口"),
            ];
            for (key, label) in labels {
                if let Some(w) = json.get(key).and_then(|v| v.as_object()) {
                    let percent = w
                        .get("utilization")
                        .and_then(|v| v.as_f64())
                        .map(|u| (u * 100.0 * 10.0).round() / 10.0);
                    windows.push(QuotaWindow {
                        label: label.to_string(),
                        percent,
                        resets_at: w
                            .get("resets_at")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string()),
                    });
                }
            }
        }
        "openai" => {
            // {"plan_type": "pro", "rate_limit": {"primary_window": {"used_percent", "limit_window_seconds"}, "secondary_window": ...}}
            plan = json.get("plan_type").and_then(|v| v.as_str()).map(|s| s.to_string());
            if let Some(rate_limit) = json.get("rate_limit").and_then(|v| v.as_object()) {
                for (key, default_label) in
                    [("primary_window", "5 小时窗口"), ("secondary_window", "7 天窗口")]
                {
                    if let Some(w) = rate_limit.get(key).and_then(|v| v.as_object()) {
                        let label = match w.get("limit_window_seconds").and_then(|v| v.as_i64()) {
                            Some(18_000) => "5 小时窗口".to_string(),
                            Some(604_800) => "7 天窗口".to_string(),
                            _ => default_label.to_string(),
                        };
                        windows.push(QuotaWindow {
                            label,
                            percent: w
                                .get("used_percent")
                                .and_then(|v| v.as_f64())
                                .map(|p| (p * 10.0).round() / 10.0),
                            resets_at: w
                                .get("reset_at")
                                .or_else(|| w.get("resets_at"))
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string()),
                        });
                    }
                }
            }
        }
        "kimi" => {
            // plan 相关结构随套餐变化，做防御式解析：凡是含 percent/utilization 的对象都算一个窗口
            for (key, value) in json.as_object().cloned().unwrap_or_default() {
                let Some(w) = value.as_object() else { continue };
                let percent = w
                    .get("percent")
                    .and_then(|v| v.as_f64())
                    .or_else(|| {
                        w.get("utilization")
                            .and_then(|v| v.as_f64())
                            .map(|u| u * 100.0)
                    })
                    .map(|p| (p * 10.0).round() / 10.0);
                if percent.is_none() {
                    continue;
                }
                windows.push(QuotaWindow {
                    label: key.clone(),
                    percent,
                    resets_at: w
                        .get("reset_at")
                        .or_else(|| w.get("resets_at"))
                        .and_then(|v| {
                            v.as_str()
                                .map(|s| s.to_string())
                                .or_else(|| v.as_i64().map(|n| n.to_string()))
                        }),
                });
            }
        }
        _ => {}
    }

    if windows.is_empty() {
        return Err("额度响应中没有可识别的窗口数据".to_string());
    }
    Ok(SubscriptionQuota {
        provider: provider.to_string(),
        plan,
        windows,
    })
}
