// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

/**
 * 数据库模块
 * 
 * 功能说明:
 * - SQLite 数据库初始化和表结构创建
 * - 会话 (Session) 管理 (CRUD)
 * - 消息 (Message) 管理
 * - MCP 服务器配置存储
 * - 数据库迁移支持
 * 
 * 数据库表:
 * - sessions: 聊天会话表
 * - messages: 消息表 (关联 sessions)
 * - mcp_servers: MCP 服务器配置表
 */

use crate::types::{ChatMessage, ChatSession, ContextCompaction, MCPServer, MCPServerType, Skill};
use keyring::Entry;
use std::sync::Arc;
use tauri::Manager;

const MCP_KEYRING_SERVICE: &str = "mcp_api_key";

pub struct Database {
    pub path: String,
    pub conn: rusqlite::Connection,
}

impl Database {
    /**
     * 创建新的数据库实例
     * 
     * @param app_handle: Tauri 应用句柄
     * @return Database 实例
     */
    pub fn new(app_handle: &tauri::AppHandle) -> Self {
        let app_dir = app_handle
            .path()
            .app_data_dir()
            .expect("Failed to get app data dir");
        std::fs::create_dir_all(&app_dir).expect("Failed to create app data dir");
        let db_path = app_dir.join("app.db");
        
        let conn = rusqlite::Connection::open(&db_path).expect("Failed to open database");
        
        Self {
            path: db_path.to_str().unwrap().to_string(),
            conn,
        }
    }

    /**
     * 初始化数据库表结构
     * 
     * 创建以下表:
     * - sessions: 聊天会话
     * - messages: 消息 (外键关联 sessions)
     * - mcp_servers: MCP 服务器配置
     * 
     * 同时创建索引以优化查询性能
     */
    pub fn init(&self) -> Result<(), Box<dyn std::error::Error>> {
        self.conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;

        self.conn.execute(
            r#"
            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                provider TEXT NOT NULL,
                model TEXT NOT NULL,
                api_config_id TEXT NOT NULL DEFAULT '',
                working_directory TEXT,
                file_access_mode TEXT NOT NULL DEFAULT 'none',
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            )
            "#,
            [],
        )?;

        let has_column = self.conn.query_row(
            "SELECT 1 FROM pragma_table_info('sessions') WHERE name = 'api_config_id'",
            [],
            |_| Ok(true),
        )
        .unwrap_or(false);
        if !has_column {
            self.conn.execute(
                "ALTER TABLE sessions ADD COLUMN api_config_id TEXT NOT NULL DEFAULT ''",
                [],
            )?;
            log::info!("Database migration: added api_config_id column");
        }
        let has_working_directory = self.conn.query_row("SELECT 1 FROM pragma_table_info('sessions') WHERE name = 'working_directory'", [], |_| Ok(true)).unwrap_or(false);
        if !has_working_directory { self.conn.execute("ALTER TABLE sessions ADD COLUMN working_directory TEXT", [])?; }
        let has_file_access_mode = self.conn.query_row("SELECT 1 FROM pragma_table_info('sessions') WHERE name = 'file_access_mode'", [], |_| Ok(true)).unwrap_or(false);
        if !has_file_access_mode { self.conn.execute("ALTER TABLE sessions ADD COLUMN file_access_mode TEXT NOT NULL DEFAULT 'none'", [])?; }

        self.conn.execute(
            r#"
            CREATE TABLE IF NOT EXISTS messages (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                role TEXT NOT NULL,
                content TEXT NOT NULL,
                timestamp INTEGER NOT NULL,
                error TEXT,
                token_usage TEXT,
                thinking TEXT,
                thinking_blocks TEXT,
                FOREIGN KEY (session_id) REFERENCES sessions(id) ON DELETE CASCADE
            )
            "#,
            [],
        )?;

        let has_token_usage = self.conn.query_row(
            "SELECT 1 FROM pragma_table_info('messages') WHERE name = 'token_usage'",
            [],
            |_| Ok(true),
        ).unwrap_or(false);
        if !has_token_usage {
            self.conn.execute("ALTER TABLE messages ADD COLUMN token_usage TEXT", [])?;
        }

        // 思考内容（reasoning 文本 + Anthropic 思考块原文）同样入库：之前只存在
        // 前端内存里，重启应用后历史消息就丢掉了思考，于是「回传历史思考内容」
        // 在重启后自然失效（Anthropic 还要求回传的块“完整且未修改”，丢掉一部分
        // 反而会让后面的块也失效）。两列都存文本：thinking 是纯文本，
        // thinking_blocks 是块的 JSON 数组字符串。
        for column in ["thinking", "thinking_blocks"] {
            let exists = self.conn.query_row(
                &format!("SELECT 1 FROM pragma_table_info('messages') WHERE name = '{column}'"),
                [],
                |_| Ok(true),
            ).unwrap_or(false);
            if !exists {
                self.conn.execute(&format!("ALTER TABLE messages ADD COLUMN {column} TEXT"), [])?;
                log::info!("Database migration: added messages.{column} column");
            }
        }

        // 压缩记录与原消息分表保存：UI/导出继续读取完整消息，模型请求才按这个
        // 记录把旧历史替换成摘要。这避免“为省 token 而丢聊天记录”。
        self.conn.execute(
            r#"
            CREATE TABLE IF NOT EXISTS context_compactions (
                session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
                summary TEXT NOT NULL,
                preserve_from_timestamp INTEGER NOT NULL,
                created_at INTEGER NOT NULL
            )
            "#,
            [],
        )?;

        self.conn.execute(
            r#"
            CREATE TABLE IF NOT EXISTS mcp_servers (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                description TEXT,
                server_type TEXT NOT NULL,
                command TEXT,
                args TEXT,
                env TEXT,
                port INTEGER,
                url TEXT,
                api_key TEXT,
                enabled BOOLEAN NOT NULL DEFAULT 1,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            )
            "#,
            [],
        )?;

        self.conn.execute(
            r#"
            CREATE TABLE IF NOT EXISTS skills (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                instructions TEXT NOT NULL DEFAULT '',
                bound_mcp_server_ids TEXT NOT NULL DEFAULT '[]',
                enabled BOOLEAN NOT NULL DEFAULT 1,
                resource_files TEXT NOT NULL DEFAULT '[]',
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            )
            "#,
            [],
        )?;

        self.conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_sessions_updated_at ON sessions(updated_at DESC)",
            [],
        )?;
        self.conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_messages_session_id ON messages(session_id)",
            [],
        )?;
        self.conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_messages_timestamp ON messages(timestamp)",
            [],
        )?;
        self.conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_mcp_servers_enabled ON mcp_servers(enabled)",
            [],
        )?;
        self.conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_skills_enabled ON skills(enabled)",
            [],
        )?;

        log::info!("Database initialized at: {}", self.path);
        Ok(())
    }

    /**
     * 保存会话到数据库
     * 
     * @param session: 要保存的会话对象
     */
    pub fn save_session(&self, session: &ChatSession) -> Result<(), Box<dyn std::error::Error>> {
        self.conn.execute(
            r#"
            INSERT INTO sessions (id, title, provider, model, api_config_id, working_directory, file_access_mode, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            ON CONFLICT(id) DO UPDATE SET
                title = excluded.title,
                provider = excluded.provider,
                model = excluded.model,
                api_config_id = excluded.api_config_id,
                working_directory = excluded.working_directory,
                file_access_mode = excluded.file_access_mode,
                updated_at = excluded.updated_at
            "#,
            rusqlite::params![
                &session.id,
                &session.title,
                &session.provider,
                &session.model,
                &session.api_config_id,
                &session.working_directory,
                &session.file_access_mode,
                session.created_at,
                session.updated_at,
            ],
        )?;

        log::info!("Session saved: {}", session.id);
        Ok(())
    }

    /**
     * 删除会话
     * 
     * @param session_id: 要删除的会话 ID
     */
    pub fn delete_session(&self, session_id: &str) -> Result<(), Box<dyn std::error::Error>> {
        self.conn.execute(
            "DELETE FROM sessions WHERE id = ?1",
            [session_id],
        )?;

        log::info!("Session deleted: {}", session_id);
        Ok(())
    }

    /**
     * 获取所有会话
     * 按最后更新时间倒序排列
     * 
     * @return 会话列表 (包含消息)
     */
    pub fn get_sessions(&self) -> Result<Vec<ChatSession>, Box<dyn std::error::Error>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, title, provider, model, api_config_id, working_directory, file_access_mode, created_at, updated_at
            FROM sessions 
            ORDER BY updated_at DESC
            "#,
        )?;

        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
            ))
        })?;

        let mut sessions = Vec::new();
        for row in rows {
            let (id, title, provider, model, api_config_id, working_directory, file_access_mode, created_at, updated_at) = row?;
            let messages = self.get_messages(&id)?;
            
            sessions.push(ChatSession {
                id,
                title,
                provider,
                model,
                api_config_id,
                working_directory,
                file_access_mode,
                created_at,
                updated_at,
                messages,
            });
        }

        log::info!("Loaded {} sessions", sessions.len());
        for s in &sessions {
            log::debug!("Session {} has {} messages", s.id, s.messages.len());
        }
        Ok(sessions)
    }

    /**
     * 保存消息到数据库
     * 同时更新会话的 updated_at 时间戳
     * 
     * @param session_id: 所属会话 ID
     * @param message: 要保存的消息
     */
    pub fn save_message(
        &self,
        session_id: &str,
        message: &ChatMessage,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let token_usage = message.token_usage.as_ref().map(serde_json::to_string).transpose()?;
        // 思考块以 JSON 数组字符串落库（空数组存 NULL，保持老数据形状一致）
        let thinking_blocks = message
            .thinking_blocks
            .as_ref()
            .filter(|blocks| !blocks.is_empty())
            .map(serde_json::to_string)
            .transpose()?;
        self.conn.execute(
            r#"
            INSERT INTO messages (id, session_id, role, content, timestamp, error, token_usage, thinking, thinking_blocks)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(id) DO UPDATE SET
                content = excluded.content,
                error = excluded.error,
                token_usage = excluded.token_usage,
                thinking = excluded.thinking,
                thinking_blocks = excluded.thinking_blocks
            "#,
            rusqlite::params![
                message.id,
                session_id,
                message.role,
                message.content,
                message.timestamp,
                message.error.as_deref().unwrap_or(""),
                token_usage,
                message.thinking,
                thinking_blocks,
            ],
        )?;

        self.conn.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            [&chrono::Utc::now().timestamp_millis().to_string(), session_id],
        )?;

        log::info!("[save_message] saved message {} for session {}", message.id, session_id);
        Ok(())
    }

    /**
     * 删除单条消息
     * 用于消息编辑（截断编辑点之后的旧消息）和重新生成（删除待重生成的回复）
     *
     * @param message_id: 要删除的消息 ID
     */
    pub fn delete_message(&self, message_id: &str) -> Result<(), Box<dyn std::error::Error>> {
        self.conn.execute(
            "DELETE FROM messages WHERE id = ?1",
            [message_id],
        )?;

        log::info!("Message deleted: {}", message_id);
        Ok(())
    }

    /**
     * 获取指定会话的所有消息
     * 按时间戳升序排列
     *
     * @param session_id: 会话 ID
     * @return 消息列表
     */
    pub fn get_messages(
        &self,
        session_id: &str,
    ) -> Result<Vec<ChatMessage>, Box<dyn std::error::Error>> {
        log::info!("[get_messages] Querying messages for session_id: {}, db_path: {}", session_id, self.path);
        
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, role, content, timestamp, error, token_usage, thinking, thinking_blocks
            FROM messages 
            WHERE session_id = ? 
            ORDER BY timestamp ASC
            "#,
        )?;
        
        let rows = stmt.query_map([session_id], |row| {
            let error: Option<String> = row.get(4)?;
            let token_usage_json: Option<String> = row.get(5)?;
            let thinking: Option<String> = row.get(6)?;
            let thinking_blocks_json: Option<String> = row.get(7)?;
            Ok(ChatMessage {
                id: row.get(0)?,
                role: row.get(1)?,
                content: row.get(2)?,
                timestamp: row.get(3)?,
                error: if error.as_deref() == Some("") { None } else { error },
                images: vec![],
                videos: vec![],
                // 空字符串当作没有思考内容，避免前端拿到 Some("") 又当成有思考去回传
                thinking: thinking.filter(|t| !t.is_empty()),
                thinking_blocks: thinking_blocks_json
                    .as_deref()
                    .and_then(|value| serde_json::from_str(value).ok())
                    .filter(|blocks: &Vec<serde_json::Value>| !blocks.is_empty()),
                token_usage: token_usage_json.as_deref().and_then(|value| serde_json::from_str(value).ok()),
            })
        })?;

        let messages: Result<Vec<_>, _> = rows.collect();
        log::info!("get_messages for session {}: {} messages", session_id, messages.as_ref().map(|m| m.len()).unwrap_or(0));
        Ok(messages?)
    }

    /// 读取某个会话当前生效的压缩快照。缺失代表该会话仍按完整历史发送。
    pub fn get_context_compaction(
        &self,
        session_id: &str,
    ) -> Result<Option<ContextCompaction>, Box<dyn std::error::Error>> {
        let mut stmt = self.conn.prepare(
            "SELECT summary, preserve_from_timestamp, created_at FROM context_compactions WHERE session_id = ?1",
        )?;
        let mut rows = stmt.query([session_id])?;
        Ok(rows.next()?.map(|row| -> rusqlite::Result<ContextCompaction> {
            Ok(ContextCompaction {
                summary: row.get(0)?,
                preserve_from_timestamp: row.get(1)?,
                created_at: row.get(2)?,
            })
        }).transpose()?)
    }

    /// 新摘要覆盖旧摘要，但永远不覆盖 `messages` 表中的原始对话。
    pub fn save_context_compaction(
        &self,
        session_id: &str,
        compaction: &ContextCompaction,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.conn.execute(
            r#"
            INSERT INTO context_compactions (session_id, summary, preserve_from_timestamp, created_at)
            VALUES (?1, ?2, ?3, ?4)
            ON CONFLICT(session_id) DO UPDATE SET
                summary = excluded.summary,
                preserve_from_timestamp = excluded.preserve_from_timestamp,
                created_at = excluded.created_at
            "#,
            rusqlite::params![session_id, compaction.summary, compaction.preserve_from_timestamp, compaction.created_at],
        )?;
        Ok(())
    }

    /**
     * 保存 MCP 服务器配置
     * 
     * @param server: MCP 服务器配置
     */
    pub fn save_mcp_server(&self, server: &MCPServer) -> Result<(), Box<dyn std::error::Error>> {
        let args_json = serde_json::to_string(&server.args)?;
        let env_json = serde_json::to_string(&server.env)?;
        let server_type = match server.server_type {
            MCPServerType::Stdio => "stdio",
            MCPServerType::SSE => "sse",
            MCPServerType::HTTP => "http",
        }
        .to_string();
        
        let now = chrono::Utc::now().timestamp_millis();
        let port = server.port.map(|p| p as i64);
        
        if let Some(ref api_key) = server.api_key {
            if !api_key.is_empty() {
                let entry = Entry::new(MCP_KEYRING_SERVICE, &format!("{}_{}", server.id, "api_key"))
                    .map_err(|e| { log::error!("创建密钥链条目失败（详情：{}）", e); "保存 API 密钥失败，请检查系统密钥链权限".to_string() })?;
                entry.set_password(api_key)
                    .map_err(|e| { log::error!("写入密钥链失败（详情：{}）", e); "保存 API 密钥失败，请检查系统密钥链权限".to_string() })?;
            }
        }
        
        let has_api_key_in_keyring = server.api_key.as_ref().map(|k| !k.is_empty()).unwrap_or(false);
        
        self.conn.execute(
            r#"
            INSERT OR REPLACE INTO mcp_servers 
            (id, name, description, server_type, command, args, env, port, url, api_key, enabled, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
            "#,
            rusqlite::params![
                &server.id,
                &server.name,
                &server.description,
                &server_type,
                &server.command,
                &args_json,
                &env_json,
                &port,
                &server.url,
                if has_api_key_in_keyring { Some("__KEYRING__") } else { None },
                &server.enabled,
                &now,
                &now,
            ],
        )?;

        log::info!("MCP server saved: {} (API key stored in keyring)", server.id);
        Ok(())
    }

    fn get_mcp_api_key_from_keyring(server_id: &str) -> Option<String> {
        let entry = Entry::new(MCP_KEYRING_SERVICE, &format!("{}_{}", server_id, "api_key")).ok()?;
        entry.get_password().ok()
    }

    pub fn get_mcp_servers(&self) -> Result<Vec<MCPServer>, Box<dyn std::error::Error>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, name, description, server_type, command, args, env, port, url, api_key, enabled, created_at, updated_at
            FROM mcp_servers 
            ORDER BY name ASC
            "#,
        )?;

        let rows = stmt.query_map([], |row| {
            let server_type_str: String = row.get(3)?;
            let server_type = match server_type_str.as_str() {
                "stdio" => MCPServerType::Stdio,
                "sse" => MCPServerType::SSE,
                "http" => MCPServerType::HTTP,
                _ => MCPServerType::Stdio,
            };
            
            let args_json: String = row.get(5)?;
            let env_json: String = row.get(6)?;
            let api_key_placeholder: Option<String> = row.get(9)?;
            
            let api_key = api_key_placeholder
                .filter(|k| k == "__KEYRING__")
                .and_then(|_| {
                    let id: Result<String, _> = row.get(0);
                    id.ok().and_then(|id_str| Self::get_mcp_api_key_from_keyring(&id_str))
                });
            
            Ok(MCPServer {
                id: row.get(0)?,
                name: row.get(1)?,
                description: row.get(2)?,
                server_type,
                command: row.get(4)?,
                args: serde_json::from_str(&args_json).unwrap_or_default(),
                env: serde_json::from_str(&env_json).unwrap_or_default(),
                port: row.get::<_, Option<i64>>(7)?.map(|p| p as u16),
                url: row.get(8)?,
                api_key,
                enabled: row.get(10)?,
                created_at: row.get(11)?,
                updated_at: row.get(12)?,
            })
        })?;

        let servers: Result<Vec<_>, _> = rows.collect();
        Ok(servers?)
    }

    /**
     * 删除 MCP 服务器配置
     * 
     * @param server_id: 要删除的服务器 ID
     */
    pub fn delete_mcp_server(&self, server_id: &str) -> Result<(), Box<dyn std::error::Error>> {
        if let Ok(entry) = Entry::new(MCP_KEYRING_SERVICE, &format!("{}_{}", server_id, "api_key")) {
            let _ = entry.delete_credential();
        }
        
        self.conn.execute(
            "DELETE FROM mcp_servers WHERE id = ?1",
            [server_id],
        )?;

        log::info!("MCP server deleted: {} (including keyring entry)", server_id);
        Ok(())
    }

    /**
     * 保存 Skill 配置 (新建或更新)
     */
    pub fn save_skill(&self, skill: &Skill) -> Result<(), Box<dyn std::error::Error>> {
        let bound_servers_json = serde_json::to_string(&skill.bound_mcp_server_ids)?;
        let resource_files_json = serde_json::to_string(&skill.resource_files)?;

        self.conn.execute(
            r#"
            INSERT OR REPLACE INTO skills
            (id, name, description, instructions, bound_mcp_server_ids, enabled, resource_files, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            "#,
            rusqlite::params![
                &skill.id,
                &skill.name,
                &skill.description,
                &skill.instructions,
                &bound_servers_json,
                &skill.enabled,
                &resource_files_json,
                &skill.created_at,
                &skill.updated_at,
            ],
        )?;

        log::info!("Skill saved: {}", skill.id);
        Ok(())
    }

    /**
     * 获取所有 Skill
     */
    pub fn get_skills(&self) -> Result<Vec<Skill>, Box<dyn std::error::Error>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, name, description, instructions, bound_mcp_server_ids, enabled, resource_files, created_at, updated_at
            FROM skills
            ORDER BY name ASC
            "#,
        )?;

        let rows = stmt.query_map([], |row| {
            let bound_servers_json: String = row.get(4)?;
            let resource_files_json: String = row.get(6)?;

            Ok(Skill {
                id: row.get(0)?,
                name: row.get(1)?,
                description: row.get(2)?,
                instructions: row.get(3)?,
                bound_mcp_server_ids: serde_json::from_str(&bound_servers_json).unwrap_or_default(),
                enabled: row.get(5)?,
                resource_files: serde_json::from_str(&resource_files_json).unwrap_or_default(),
                created_at: row.get(7)?,
                updated_at: row.get(8)?,
            })
        })?;

        let skills: Result<Vec<_>, _> = rows.collect();
        Ok(skills?)
    }

    /**
     * 删除 Skill
     */
    pub fn delete_skill(&self, skill_id: &str) -> Result<(), Box<dyn std::error::Error>> {
        self.conn.execute(
            "DELETE FROM skills WHERE id = ?1",
            [skill_id],
        )?;

        log::info!("Skill deleted: {}", skill_id);
        Ok(())
    }

    /**
     * 清空数据库：删除所有会话、消息、MCP 服务器配置、Skill。
     * 不涉及知识库 / 协作团队 / 定时任务，那些是各自独立的 SQLite 文件。
     */
    pub fn clear_all(&self) -> Result<(), Box<dyn std::error::Error>> {
        // MCP 服务器的 API Key 存在系统密钥链里，delete 前先逐个清理，
        // 避免只删表行、密钥链里留下孤儿凭据。
        let mut stmt = self.conn.prepare("SELECT id FROM mcp_servers")?;
        let server_ids: Vec<String> = stmt
            .query_map([], |row| row.get(0))?
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);
        for server_id in &server_ids {
            if let Ok(entry) = Entry::new(MCP_KEYRING_SERVICE, &format!("{}_{}", server_id, "api_key")) {
                let _ = entry.delete_credential();
            }
        }

        self.conn.execute("DELETE FROM messages", [])?;
        self.conn.execute("DELETE FROM sessions", [])?;
        self.conn.execute("DELETE FROM mcp_servers", [])?;
        self.conn.execute("DELETE FROM skills", [])?;
        self.conn.execute_batch("VACUUM")?;
        log::info!("Database cleared: all sessions, messages, mcp_servers, skills removed");
        Ok(())
    }
}

/// 数据库状态封装结构
/// 用于在 Tauri 应用中共享数据库实例
pub struct DbState(pub Arc<tokio::sync::Mutex<Database>>);

#[cfg(test)]
mod tests {
    use super::*;

    /// 内存库 + 一条会话，够 save_message/get_messages 用
    fn memory_db() -> Database {
        let db = Database {
            path: ":memory:".to_string(),
            conn: rusqlite::Connection::open_in_memory().expect("open in-memory db"),
        };
        db.init().expect("init schema");
        db.conn
            .execute(
                "INSERT INTO sessions (id,title,provider,model,api_config_id,created_at,updated_at) \
                 VALUES ('s1','标题','anthropic','claude-opus-4-8','',0,0)",
                [],
            )
            .expect("insert session");
        db
    }

    fn message_with_thinking() -> ChatMessage {
        ChatMessage {
            id: "m1".to_string(),
            role: "assistant".to_string(),
            content: "答案是 42".to_string(),
            timestamp: 1,
            error: None,
            images: vec![],
            videos: vec![],
            thinking: Some("先算一下".to_string()),
            thinking_blocks: Some(vec![serde_json::json!({
                "type": "thinking", "thinking": "先算一下", "signature": "sig-abc"
            })]),
            token_usage: None,
        }
    }

    #[test]
    fn thinking_and_blocks_round_trip_through_the_database() {
        let db = memory_db();
        db.save_message("s1", &message_with_thinking()).expect("save");

        let messages = db.get_messages("s1").expect("read");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].thinking.as_deref(), Some("先算一下"));
        let blocks = messages[0].thinking_blocks.as_ref().expect("思考块必须入库并读回");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0]["signature"], "sig-abc", "签名必须原样存回来");
    }

    #[test]
    fn empty_thinking_is_stored_as_null_not_as_an_empty_value() {
        let db = memory_db();
        let mut message = message_with_thinking();
        message.id = "m2".to_string();
        message.thinking = Some(String::new());
        message.thinking_blocks = Some(vec![]);
        db.save_message("s1", &message).expect("save");

        let messages = db.get_messages("s1").expect("read");
        assert_eq!(messages[0].thinking, None, "空字符串当成没有思考内容");
        assert_eq!(
            messages[0].thinking_blocks, None,
            "空数组不入库：否则前端会以为有思考块要回传"
        );
    }

    #[test]
    fn migration_adds_thinking_columns_to_an_old_messages_table() {
        // 老版本库：messages 表只有 token_usage，没有思考两列
        let conn = rusqlite::Connection::open_in_memory().expect("open in-memory db");
        conn.execute_batch(
            r#"
            CREATE TABLE sessions (
                id TEXT PRIMARY KEY, title TEXT NOT NULL, provider TEXT NOT NULL, model TEXT NOT NULL,
                api_config_id TEXT NOT NULL DEFAULT '', working_directory TEXT,
                file_access_mode TEXT NOT NULL DEFAULT 'none', created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
            );
            CREATE TABLE messages (
                id TEXT PRIMARY KEY, session_id TEXT NOT NULL, role TEXT NOT NULL, content TEXT NOT NULL,
                timestamp INTEGER NOT NULL, error TEXT, token_usage TEXT
            );
            INSERT INTO sessions (id,title,provider,model,api_config_id,created_at,updated_at)
                VALUES ('s1','标题','openai','gpt-4o','',0,0);
            INSERT INTO messages (id,session_id,role,content,timestamp)
                VALUES ('old','s1','assistant','旧消息',1);
            "#,
        )
        .expect("legacy schema");

        let db = Database { path: ":memory:".to_string(), conn };
        db.init().expect("迁移应该能在老库上跑通");

        // 老消息读回来仍然可用，只是没有思考内容
        let messages = db.get_messages("s1").expect("read");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].content, "旧消息");
        assert_eq!(messages[0].thinking, None);

        // 迁移后新消息能正常带上思考
        db.save_message("s1", &message_with_thinking()).expect("save after migration");
        let messages = db.get_messages("s1").expect("read after migration");
        assert!(messages.iter().any(|m| m.thinking.as_deref() == Some("先算一下")));
    }
}
