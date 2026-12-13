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

use crate::llm::{ImageAttachment, VideoAttachment};
use base64::Engine as _;
use crate::types::{ChatMessage, ChatSession, ContextCompaction, MCPServer, MCPServerType, Skill};
use keyring::Entry;
use std::sync::Arc;
use tauri::Manager;

const MCP_KEYRING_SERVICE: &str = "mcp_api_key";

pub struct Database {
    pub path: String,
    pub conn: rusqlite::Connection,
    /// 消息附件（图片/视频）的落盘目录，每条消息一个子目录。数据库里只存文件清单，
    /// 不存 base64，避免 SQLite 文件随附件迅速膨胀。
    pub attachments_dir: std::path::PathBuf,
}

/// `messages.attachments` 列里保存的单个附件清单项。
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredAttachment {
    /// "image" 或 "video"
    kind: String,
    media_type: String,
    /// 相对该消息附件目录的文件名
    file: String,
}

fn extension_for(media_type: &str) -> &'static str {
    match media_type {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        _ => "bin",
    }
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
            attachments_dir: app_dir.join("attachments"),
        }
    }

    /// 某条消息的附件目录。消息 ID 来自前端，只保留字母数字和 `-`/`_`，防止路径穿越。
    fn message_attachment_dir(&self, message_id: &str) -> std::path::PathBuf {
        let safe: String = message_id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        self.attachments_dir.join(safe)
    }

    fn remove_message_attachments(&self, message_id: &str) {
        let dir = self.message_attachment_dir(message_id);
        if dir.exists() {
            if let Err(e) = std::fs::remove_dir_all(&dir) {
                log::warn!("删除消息附件目录失败 {}: {}", dir.display(), e);
            }
        }
    }

    /// 把消息的图片/视频写成文件，返回要存进数据库的清单 JSON；没有附件返回 None。
    /// 单个附件解码或写入失败只记日志并跳过，不让整条消息保存失败。
    ///
    /// 新文件的名字里带一段本次保存独有的随机串，所以永远不会覆盖或删除旧文件：
    /// 在数据库里的清单更新成功之前，旧清单指向的旧文件原封不动，任何一步失败或
    /// 应用中途退出，都只会留下多余的新文件，不会让旧附件丢失。多余的文件由
    /// `prune_message_attachments` 在清单更新成功之后清理。
    fn store_message_attachments(&self, message: &ChatMessage) -> Result<Option<String>, Box<dyn std::error::Error>> {
        if message.images.is_empty() && message.videos.is_empty() {
            return Ok(None);
        }
        let dir = self.message_attachment_dir(&message.id);
        std::fs::create_dir_all(&dir)?;
        let generation = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();

        let mut stored: Vec<StoredAttachment> = Vec::new();
        let items = message
            .images
            .iter()
            .map(|a| ("image", "img", &a.data, &a.media_type))
            .chain(message.videos.iter().map(|a| ("video", "vid", &a.data, &a.media_type)));
        for (index, (kind, prefix, data, media_type)) in items.enumerate() {
            let file = format!("{}{}-{}.{}", prefix, index, generation, extension_for(media_type));
            let bytes = match base64::engine::general_purpose::STANDARD.decode(data) {
                Ok(bytes) => bytes,
                Err(e) => {
                    log::warn!("附件 base64 解码失败，已跳过 (message {}): {}", message.id, e);
                    continue;
                }
            };
            if let Err(e) = std::fs::write(dir.join(&file), bytes) {
                log::warn!("附件写入失败，已跳过 (message {}): {}", message.id, e);
                let _ = std::fs::remove_file(dir.join(&file));
                continue;
            }
            stored.push(StoredAttachment { kind: kind.to_string(), media_type: media_type.clone(), file });
        }
        if stored.is_empty() {
            // 一个都没存成：返回 None，SQL 会保留旧清单，旧文件也没动过。
            return Ok(None);
        }
        Ok(Some(serde_json::to_string(&stored)?))
    }

    /// 清单已经写进数据库之后，删掉该消息目录里清单没有引用的文件（上一版附件、
    /// 以及此前中断留下的多余文件）。
    fn prune_message_attachments(&self, message_id: &str, manifest: &str) {
        let Ok(items) = serde_json::from_str::<Vec<StoredAttachment>>(manifest) else { return };
        let keep: std::collections::HashSet<String> = items.into_iter().map(|i| i.file).collect();
        let dir = self.message_attachment_dir(message_id);
        let Ok(entries) = std::fs::read_dir(&dir) else { return };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !keep.contains(&name) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// 按清单把附件文件读回前端使用的 base64 结构；缺失的文件直接略过。
    fn load_message_attachments(&self, message_id: &str, manifest: &str) -> (Vec<ImageAttachment>, Vec<VideoAttachment>) {
        let mut images = Vec::new();
        let mut videos = Vec::new();
        let Ok(items) = serde_json::from_str::<Vec<StoredAttachment>>(manifest) else {
            return (images, videos);
        };
        let dir = self.message_attachment_dir(message_id);
        for item in items {
            // 清单里的文件名只会是我们自己生成的，这里仍然只认单层文件名。
            if item.file.contains('/') || item.file.contains('\\') || item.file.contains("..") {
                continue;
            }
            let Ok(bytes) = std::fs::read(dir.join(&item.file)) else {
                log::warn!("附件文件缺失 (message {}): {}", message_id, item.file);
                continue;
            };
            let data = base64::engine::general_purpose::STANDARD.encode(bytes);
            match item.kind.as_str() {
                "image" => images.push(ImageAttachment { data, media_type: item.media_type }),
                "video" => videos.push(VideoAttachment { data, media_type: item.media_type }),
                _ => {}
            }
        }
        (images, videos)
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

        // 助手回复触发的工具调用记录（JSON 文本）。旧库没有这一列，按需补上；
        // 补列前已存在的消息该列为 NULL，读出来就是"没有工具调用记录"。
        let has_tool_calls = self.conn.query_row(
            "SELECT 1 FROM pragma_table_info('messages') WHERE name = 'tool_calls'",
            [],
            |_| Ok(true),
        ).unwrap_or(false);
        if !has_tool_calls {
            self.conn.execute("ALTER TABLE messages ADD COLUMN tool_calls TEXT", [])?;
        }

        // 图片/视频附件的文件清单（JSON 文本），文件本身在 attachments 目录下。
        let has_attachments = self.conn.query_row(
            "SELECT 1 FROM pragma_table_info('messages') WHERE name = 'attachments'",
            [],
            |_| Ok(true),
        ).unwrap_or(false);
        if !has_attachments {
            self.conn.execute("ALTER TABLE messages ADD COLUMN attachments TEXT", [])?;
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
        if self.attachments_dir.exists() {
            if let Err(e) = std::fs::remove_dir_all(&self.attachments_dir) {
                log::warn!("清空附件目录失败 {}: {}", self.attachments_dir.display(), e);
            }
        }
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

// ============ 子模块 ============
//
// - sessions: 会话
// - messages: 消息与附件
// - compaction: 上下文压缩快照
// - mcp_servers: MCP 服务器配置
// - skills: Skill

mod compaction;
mod mcp_servers;
mod messages;
mod sessions;
mod skills;

#[cfg(test)]
mod tests;
