// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Agent 任务清单

use super::*;

fn row_to_task(row: &rusqlite::Row) -> rusqlite::Result<WorkspaceAgentTask> {
    Ok(WorkspaceAgentTask {
        id: row.get(0)?,
        agent_id: row.get(1)?,
        content: row.get(2)?,
        done: row.get::<_, i64>(3)? != 0,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
    })
}

pub fn insert_task(conn: &Connection, task: &WorkspaceAgentTask) -> Result<(), WorkspaceError> {
    conn.execute(
        "INSERT INTO workspace_agent_tasks (id, agent_id, content, done, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![task.id, task.agent_id, task.content, task.done as i64, task.created_at, task.updated_at],
    )?;
    Ok(())
}

/// 一个 Agent 的全部任务，最早的在前——未完成项自然排在后完成的前面，
/// 因为 `done` 字段不会导致这一行重新排序。
pub fn list_tasks(conn: &Connection, agent_id: &str) -> Result<Vec<WorkspaceAgentTask>, WorkspaceError> {
    let mut stmt = conn.prepare(
        "SELECT id, agent_id, content, done, created_at, updated_at
         FROM workspace_agent_tasks WHERE agent_id = ?1 ORDER BY created_at ASC",
    )?;
    let rows = stmt.query_map([agent_id], row_to_task)?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

pub fn set_task_done(conn: &Connection, task_id: &str, done: bool) -> Result<(), WorkspaceError> {
    let rows = conn.execute(
        "UPDATE workspace_agent_tasks SET done = ?1, updated_at = ?2 WHERE id = ?3",
        rusqlite::params![done as i64, chrono::Utc::now().timestamp_millis(), task_id],
    )?;
    if rows == 0 {
        return Err(WorkspaceError::NotFound(format!("任务 {} 不存在", task_id)));
    }
    Ok(())
}

pub fn delete_task(conn: &Connection, task_id: &str) -> Result<(), WorkspaceError> {
    conn.execute("DELETE FROM workspace_agent_tasks WHERE id = ?1", [task_id])?;
    Ok(())
}
