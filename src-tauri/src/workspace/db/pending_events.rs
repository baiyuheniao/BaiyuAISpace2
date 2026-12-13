// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 待处理事件（提问/审批/睡眠等）

use super::*;

fn row_to_pending_event(row: &rusqlite::Row) -> rusqlite::Result<WorkspacePendingEvent> {
    let payload: String = row.get(5)?;
    Ok(WorkspacePendingEvent {
        id: row.get(0)?,
        workspace_id: row.get(1)?,
        agent_id: row.get(2)?,
        agent_name: row.get(3)?,
        kind: row.get(4)?,
        payload: serde_json::from_str(&payload).unwrap_or(serde_json::Value::Null),
        created_at: row.get(6)?,
        resolved_at: row.get(7)?,
    })
}

/// 在一个提议/休眠请求/问题被提出的那一刻就记录下来，这样即便应用重启、
/// 或者一次性前端事件触发时用户根本没在看这个页面，它也不会丢。`id` 必须
/// 跟用来解决它的那个 id（`proposal_id`/`request_id`/`question_id`）一致，
/// 这样 `resolve_pending_event` 才能重新找到它。
pub fn insert_pending_event(conn: &Connection, event: &WorkspacePendingEvent) -> Result<(), WorkspaceError> {
    conn.execute(
        "INSERT INTO workspace_pending_events (id, workspace_id, agent_id, agent_name, kind, payload, created_at, resolved_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL)",
        rusqlite::params![
            event.id,
            event.workspace_id,
            event.agent_id,
            event.agent_name,
            event.kind,
            serde_json::to_string(&event.payload).unwrap_or_else(|_| "null".to_string()),
            event.created_at,
        ],
    )?;
    Ok(())
}

pub fn resolve_pending_event(conn: &Connection, id: &str) -> Result<(), WorkspaceError> {
    conn.execute(
        "UPDATE workspace_pending_events SET resolved_at = ?1 WHERE id = ?2",
        rusqlite::params![chrono::Utc::now().timestamp_millis(), id],
    )?;
    Ok(())
}

/// 这个工作组里所有还在等人工决策的事项，最早的在前——前端在选中一个
/// 工作组时会拉这个接口，把页面（或整个应用）没打开期间错过的内容补回来。
pub fn list_unresolved_pending_events(conn: &Connection, workspace_id: &str) -> Result<Vec<WorkspacePendingEvent>, WorkspaceError> {
    let mut stmt = conn.prepare(
        "SELECT id, workspace_id, agent_id, agent_name, kind, payload, created_at, resolved_at
         FROM workspace_pending_events WHERE workspace_id = ?1 AND resolved_at IS NULL ORDER BY created_at ASC",
    )?;
    let rows = stmt.query_map([workspace_id], row_to_pending_event)?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

/// 把**所有**未解决的待处理事项统一标记为已解决（过期），返回每个工作组
/// 被过期的条数。只该在应用启动时调用：这些事项对应的等待通道（oneshot）
/// 已随上一个进程消亡，永远不可能再被批准或拒绝——不清掉它们，前端每次
/// 选中工作组都会把它们拉出来，变成一批点了就报错、又永远不消失的僵尸卡片。
pub fn expire_unresolved_pending_events(conn: &Connection) -> Result<Vec<(String, i64)>, WorkspaceError> {
    let mut stmt = conn.prepare(
        "SELECT workspace_id, COUNT(*) FROM workspace_pending_events WHERE resolved_at IS NULL GROUP BY workspace_id",
    )?;
    let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?;
    let expired: Vec<(String, i64)> = rows.filter_map(|r| r.ok()).collect();
    if !expired.is_empty() {
        conn.execute(
            "UPDATE workspace_pending_events SET resolved_at = ?1 WHERE resolved_at IS NULL",
            rusqlite::params![chrono::Utc::now().timestamp_millis()],
        )?;
    }
    Ok(expired)
}
