// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 工作区消息

use super::*;

fn row_to_message(row: &rusqlite::Row) -> rusqlite::Result<WorkspaceMessage> {
    Ok(WorkspaceMessage {
        id: row.get(0)?,
        workspace_id: row.get(1)?,
        from_agent_id: row.get(2)?,
        to_agent_id: row.get(3)?,
        content: row.get(4)?,
        created_at: row.get(5)?,
        images: serde_json::from_str(&row.get::<_, String>(6)?).unwrap_or_default(),
        thinking: row.get::<_, Option<String>>(7)?.filter(|t| !t.is_empty()),
        thinking_blocks: row
            .get::<_, Option<String>>(8)?
            .and_then(|json| serde_json::from_str(&json).ok())
            .filter(|blocks: &Vec<serde_json::Value>| !blocks.is_empty()),
    })
}

pub fn insert_message(conn: &Connection, msg: &WorkspaceMessage) -> Result<(), WorkspaceError> {
    conn.execute(
        "INSERT INTO workspace_messages (id, workspace_id, from_agent_id, to_agent_id, content, created_at, images, thinking, thinking_blocks)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        rusqlite::params![
            msg.id,
            msg.workspace_id,
            msg.from_agent_id,
            msg.to_agent_id,
            msg.content,
            msg.created_at,
            serde_json::to_string(&msg.images).unwrap_or_else(|_| "[]".to_string()),
            msg.thinking,
            msg.thinking_blocks
                .as_ref()
                .filter(|blocks| !blocks.is_empty())
                .map(|blocks| serde_json::to_string(blocks).unwrap_or_else(|_| "[]".to_string())),
        ],
    )?;
    Ok(())
}

/// 一个工作组的全部消息，最早的在前——供前端渲染完整时间线用。
pub fn list_messages(conn: &Connection, workspace_id: &str, limit: i64) -> Result<Vec<WorkspaceMessage>, WorkspaceError> {
    let mut stmt = conn.prepare(
        "SELECT id, workspace_id, from_agent_id, to_agent_id, content, created_at, images, thinking, thinking_blocks
         FROM workspace_messages WHERE workspace_id = ?1 ORDER BY created_at DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(rusqlite::params![workspace_id, limit], row_to_message)?;
    let mut messages: Vec<_> = rows.filter_map(|r| r.ok()).collect();
    messages.reverse();
    Ok(messages)
}

/// 跟某个 Agent 自身上下文相关的近期消息：直接发给它的、广播给 "all" 的，
/// 或者它之前自己发过的。最早的在前，用 `limit` 封顶，避免一个长期运行的
/// 工作组把每轮提示词无限撑大。
pub fn list_recent_messages_for_agent(
    conn: &Connection,
    workspace_id: &str,
    agent_id: &str,
    limit: i64,
) -> Result<Vec<WorkspaceMessage>, WorkspaceError> {
    let mut stmt = conn.prepare(
        "SELECT id, workspace_id, from_agent_id, to_agent_id, content, created_at, images, thinking, thinking_blocks
         FROM workspace_messages
         WHERE workspace_id = ?1 AND (to_agent_id = ?2 OR to_agent_id = 'all' OR from_agent_id = ?2)
         ORDER BY created_at DESC LIMIT ?3",
    )?;
    let rows = stmt.query_map(rusqlite::params![workspace_id, agent_id, limit], row_to_message)?;
    let mut messages: Vec<_> = rows.filter_map(|r| r.ok()).collect();
    messages.reverse();
    Ok(messages)
}
