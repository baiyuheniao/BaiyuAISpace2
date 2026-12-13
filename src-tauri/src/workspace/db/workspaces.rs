// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 工作区（含目录与统计）

use super::*;

fn row_to_workspace(row: &rusqlite::Row) -> rusqlite::Result<Workspace> {
    Ok(Workspace {
        id: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        max_agents: row.get(3)?,
        working_directory: row.get(4)?,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
    })
}

pub fn insert_workspace(conn: &Connection, ws: &Workspace) -> Result<(), WorkspaceError> {
    conn.execute(
        "INSERT INTO workspaces (id, name, description, max_agents, working_directory, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![ws.id, ws.name, ws.description, ws.max_agents, ws.working_directory, ws.created_at, ws.updated_at],
    )?;
    Ok(())
}

pub fn list_workspaces(conn: &Connection) -> Result<Vec<Workspace>, WorkspaceError> {
    let mut stmt = conn.prepare(
        "SELECT id, name, description, max_agents, working_directory, created_at, updated_at
         FROM workspaces ORDER BY updated_at DESC",
    )?;
    let rows = stmt.query_map([], row_to_workspace)?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

pub fn get_workspace(conn: &Connection, id: &str) -> Result<Option<Workspace>, WorkspaceError> {
    let result = conn.query_row(
        "SELECT id, name, description, max_agents, working_directory, created_at, updated_at
         FROM workspaces WHERE id = ?1",
        [id],
        row_to_workspace,
    );
    match result {
        Ok(ws) => Ok(Some(ws)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn update_workspace_directory(conn: &Connection, id: &str, directory: Option<String>) -> Result<(), WorkspaceError> {
    let rows = conn.execute("UPDATE workspaces SET working_directory = ?1, updated_at = ?2 WHERE id = ?3", rusqlite::params![directory, chrono::Utc::now().timestamp_millis(), id])?;
    if rows == 0 { return Err(WorkspaceError::NotFound(id.to_string())); }
    Ok(())
}

/// 删除一个工作组及其下所有内容。手动做级联删除、先删子表再删主表，而不是
/// 单纯依赖上面表定义里的 `ON DELETE CASCADE`——`PRAGMA foreign_keys` 是按
/// 连接（per-connection）生效的设置，而本模块每个业务操作都是新开一个
/// `rusqlite::Connection`，并不复用 `Database::init` 那个长生命周期的连接，
/// 所以级联到底会不会真的触发，本模块不应该指望它。
pub fn delete_workspace(conn: &Connection, id: &str) -> Result<(), WorkspaceError> {
    conn.execute(
        "DELETE FROM workspace_agent_tasks WHERE agent_id IN (SELECT id FROM workspace_agents WHERE workspace_id = ?1)",
        [id],
    )?;
    conn.execute("DELETE FROM workspace_messages WHERE workspace_id = ?1", [id])?;
    conn.execute("DELETE FROM workspace_logs WHERE workspace_id = ?1", [id])?;
    conn.execute("DELETE FROM workspace_pending_events WHERE workspace_id = ?1", [id])?;
    conn.execute("DELETE FROM workspace_agents WHERE workspace_id = ?1", [id])?;
    conn.execute("DELETE FROM workspaces WHERE id = ?1", [id])?;
    Ok(())
}
