// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::types::*;
use rusqlite::Connection;

/// 打开连接时设置 busy-timeout，这样一次写入如果撞上另一个连接短暂持有写锁
/// 的窗口，会重试最多 5 秒，而不是立刻以 `SQLITE_BUSY` 失败——本模块里每个
/// 业务操作都各自打开一个短生命周期的连接（见 `delete_workspace` 的文档注释），
/// 所以两个 Agent 的循环同时触发写入，是真实会发生的场景，不是纸上谈兵。
pub fn open_conn(path: &str) -> Result<Connection, WorkspaceError> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(conn)
}

/// 若 Workspace 相关表不存在则创建，并对老版本安装做增量迁移（`ALTER TABLE
/// ... ADD COLUMN`，执行前先查一遍 `PRAGMA table_info` 做保护）追平到当前 schema。
pub fn init_workspace_tables(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.execute(
        r#"
        CREATE TABLE IF NOT EXISTS workspaces (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            description TEXT NOT NULL DEFAULT '',
            max_agents INTEGER NOT NULL DEFAULT 5,
            working_directory TEXT,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        )
        "#,
        [],
    )?;

    conn.execute(
        r#"
        CREATE TABLE IF NOT EXISTS workspace_agents (
            id TEXT PRIMARY KEY,
            workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
            name TEXT NOT NULL,
            role TEXT NOT NULL DEFAULT 'sub',
            provider TEXT NOT NULL,
            model TEXT NOT NULL,
            base_url TEXT NOT NULL DEFAULT '',
            api_config_id TEXT NOT NULL DEFAULT '',
            system_prompt TEXT NOT NULL DEFAULT '',
            mcp_server_ids TEXT NOT NULL DEFAULT '[]',
            knowledge_base_ids TEXT NOT NULL DEFAULT '[]',
            active_skill_ids TEXT NOT NULL DEFAULT '[]',
            status TEXT NOT NULL DEFAULT 'idle',
            file_access_mode TEXT NOT NULL DEFAULT 'read',
            private_working_directory TEXT,
            isolation_mode TEXT NOT NULL DEFAULT 'shared',
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        )
        "#,
        [],
    )?;

    conn.execute(
        r#"
        CREATE TABLE IF NOT EXISTS workspace_messages (
            id TEXT PRIMARY KEY,
            workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
            from_agent_id TEXT NOT NULL,
            to_agent_id TEXT NOT NULL,
            content TEXT NOT NULL,
            created_at INTEGER NOT NULL
        )
        "#,
        [],
    )?;

    conn.execute(
        r#"
        CREATE TABLE IF NOT EXISTS workspace_logs (
            id TEXT PRIMARY KEY,
            workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
            agent_id TEXT,
            kind TEXT NOT NULL,
            content TEXT NOT NULL,
            created_at INTEGER NOT NULL
        )
        "#,
        [],
    )?;

    conn.execute(
        r#"
        CREATE TABLE IF NOT EXISTS workspace_pending_events (
            id TEXT PRIMARY KEY,
            workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
            agent_id TEXT NOT NULL,
            agent_name TEXT NOT NULL,
            kind TEXT NOT NULL,
            payload TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            resolved_at INTEGER
        )
        "#,
        [],
    )?;

    conn.execute(
        r#"
        CREATE TABLE IF NOT EXISTS workspace_agent_tasks (
            id TEXT PRIMARY KEY,
            agent_id TEXT NOT NULL REFERENCES workspace_agents(id) ON DELETE CASCADE,
            content TEXT NOT NULL,
            done INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        )
        "#,
        [],
    )?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_workspace_agents_workspace ON workspace_agents(workspace_id)",
        [],
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_workspace_agent_tasks_agent ON workspace_agent_tasks(agent_id, created_at)",
        [],
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_workspace_messages_workspace ON workspace_messages(workspace_id, created_at)",
        [],
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_workspace_messages_to ON workspace_messages(workspace_id, to_agent_id, created_at)",
        [],
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_workspace_logs_workspace ON workspace_logs(workspace_id, created_at)",
        [],
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_workspace_pending_events_open ON workspace_pending_events(workspace_id, resolved_at)",
        [],
    )?;

    // 给早于这批列存在时创建的安装做增量迁移。
    let agent_columns: Vec<String> = conn
        .prepare("PRAGMA table_info(workspace_agents)")?
        .query_map([], |row| row.get(1))?
        .filter_map(|r| r.ok())
        .collect();
    let workspace_columns: Vec<String> = conn.prepare("PRAGMA table_info(workspaces)")?.query_map([], |row| row.get(1))?.filter_map(|r| r.ok()).collect();
    if !workspace_columns.contains(&"working_directory".to_string()) { conn.execute("ALTER TABLE workspaces ADD COLUMN working_directory TEXT", [])?; }
    if !agent_columns.contains(&"file_access_mode".to_string()) { conn.execute("ALTER TABLE workspace_agents ADD COLUMN file_access_mode TEXT NOT NULL DEFAULT 'read'", [])?; }
    if !agent_columns.contains(&"private_working_directory".to_string()) { conn.execute("ALTER TABLE workspace_agents ADD COLUMN private_working_directory TEXT", [])?; }
    if !agent_columns.contains(&"isolation_mode".to_string()) { conn.execute("ALTER TABLE workspace_agents ADD COLUMN isolation_mode TEXT NOT NULL DEFAULT 'shared'", [])?; }
    if !agent_columns.contains(&"deleted_at".to_string()) {
        conn.execute("ALTER TABLE workspace_agents ADD COLUMN deleted_at INTEGER", [])?;
    }
    if !agent_columns.contains(&"rag_top_k".to_string()) {
        conn.execute("ALTER TABLE workspace_agents ADD COLUMN rag_top_k INTEGER NOT NULL DEFAULT 5", [])?;
    }
    if !agent_columns.contains(&"rag_retrieval_mode".to_string()) {
        conn.execute(
            "ALTER TABLE workspace_agents ADD COLUMN rag_retrieval_mode TEXT NOT NULL DEFAULT 'hybrid'",
            [],
        )?;
    }
    if !agent_columns.contains(&"scratchpad".to_string()) {
        conn.execute("ALTER TABLE workspace_agents ADD COLUMN scratchpad TEXT NOT NULL DEFAULT ''", [])?;
    }
    if !agent_columns.contains(&"rag_reranker_config_id".to_string()) {
        conn.execute("ALTER TABLE workspace_agents ADD COLUMN rag_reranker_config_id TEXT", [])?;
    }
    if !agent_columns.contains(&"rag_reranker_base_url".to_string()) {
        conn.execute("ALTER TABLE workspace_agents ADD COLUMN rag_reranker_base_url TEXT", [])?;
    }
    if !agent_columns.contains(&"rag_reranker_model".to_string()) {
        conn.execute("ALTER TABLE workspace_agents ADD COLUMN rag_reranker_model TEXT", [])?;
    }
    if !agent_columns.contains(&"rag_rerank_top_n".to_string()) {
        conn.execute("ALTER TABLE workspace_agents ADD COLUMN rag_rerank_top_n INTEGER", [])?;
    }
    if !agent_columns.contains(&"require_tool_approval".to_string()) {
        conn.execute(
            "ALTER TABLE workspace_agents ADD COLUMN require_tool_approval INTEGER NOT NULL DEFAULT 1",
            [],
        )?;
    }
    if !agent_columns.contains(&"enable_thinking".to_string()) {
        conn.execute("ALTER TABLE workspace_agents ADD COLUMN enable_thinking INTEGER NOT NULL DEFAULT 0", [])?;
    }
    if !agent_columns.contains(&"max_tool_rounds".to_string()) {
        conn.execute("ALTER TABLE workspace_agents ADD COLUMN max_tool_rounds INTEGER NOT NULL DEFAULT 20", [])?;
    }
    if !agent_columns.contains(&"history_limit".to_string()) {
        conn.execute("ALTER TABLE workspace_agents ADD COLUMN history_limit INTEGER NOT NULL DEFAULT 40", [])?;
    }
    if !agent_columns.contains(&"max_tokens".to_string()) {
        conn.execute("ALTER TABLE workspace_agents ADD COLUMN max_tokens INTEGER", [])?;
    }
    if !agent_columns.contains(&"tool_whitelist".to_string()) {
        conn.execute("ALTER TABLE workspace_agents ADD COLUMN tool_whitelist TEXT NOT NULL DEFAULT '[]'", [])?;
    }
    // 每个 Agent 自己决定要不要把历史思考回传给服务商（跟普通聊天页那个
    // 全局开关分开：Agent 各用各的服务商/模型，有的支持有的不）
    if !agent_columns.contains(&"include_thinking_history".to_string()) {
        conn.execute(
            "ALTER TABLE workspace_agents ADD COLUMN include_thinking_history INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }

    let message_columns: Vec<String> = conn
        .prepare("PRAGMA table_info(workspace_messages)")?
        .query_map([], |row| row.get(1))?
        .filter_map(|r| r.ok())
        .collect();
    if !message_columns.contains(&"images".to_string()) {
        conn.execute("ALTER TABLE workspace_messages ADD COLUMN images TEXT NOT NULL DEFAULT '[]'", [])?;
    }
    // 思考内容随消息一起落库：Agent 每次唤醒的历史都是从这个表重建的，
    // 不存下来就没有“历史思考”可回传。thinking 是 reasoning 文本，
    // thinking_blocks 是 Anthropic 思考块原文（含 signature）的 JSON 数组。
    if !message_columns.contains(&"thinking".to_string()) {
        conn.execute("ALTER TABLE workspace_messages ADD COLUMN thinking TEXT", [])?;
    }
    if !message_columns.contains(&"thinking_blocks".to_string()) {
        conn.execute("ALTER TABLE workspace_messages ADD COLUMN thinking_blocks TEXT", [])?;
    }

    log::info!("Workspace SQLite tables initialized");
    Ok(())
}

// ============ 子模块 ============
//
// 每张表一个文件，函数保持原来的自由函数风格（都是 pub，直接对 conn 操作）。

mod agents;
mod logs;
mod messages;
mod pending_events;
mod tasks;
mod workspaces;

pub use agents::*;
pub use logs::*;
pub use messages::*;
pub use pending_events::*;
pub use tasks::*;
pub use workspaces::*;

#[cfg(test)]
mod tests;
