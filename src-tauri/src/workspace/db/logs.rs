// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 工作区日志

use super::*;

fn row_to_log(row: &rusqlite::Row) -> rusqlite::Result<WorkspaceLogEntry> {
    Ok(WorkspaceLogEntry {
        id: row.get(0)?,
        workspace_id: row.get(1)?,
        agent_id: row.get(2)?,
        kind: row.get(3)?,
        content: row.get(4)?,
        created_at: row.get(5)?,
    })
}

pub fn insert_log(conn: &Connection, entry: &WorkspaceLogEntry) -> Result<(), WorkspaceError> {
    conn.execute(
        "INSERT INTO workspace_logs (id, workspace_id, agent_id, kind, content, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![entry.id, entry.workspace_id, entry.agent_id, entry.kind, entry.content, entry.created_at],
    )?;
    Ok(())
}

pub fn list_logs(conn: &Connection, workspace_id: &str, limit: i64) -> Result<Vec<WorkspaceLogEntry>, WorkspaceError> {
    let mut stmt = conn.prepare(
        "SELECT id, workspace_id, agent_id, kind, content, created_at
         FROM workspace_logs WHERE workspace_id = ?1 ORDER BY created_at DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(rusqlite::params![workspace_id, limit], row_to_log)?;
    let mut logs: Vec<_> = rows.filter_map(|r| r.ok()).collect();
    logs.reverse();
    Ok(logs)
}
