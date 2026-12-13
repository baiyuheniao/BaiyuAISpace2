// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 聊天会话的增删查

use super::*;

impl Database {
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
        // 级联删除消息行之前先记下消息 ID，之后才能清理它们的附件文件。
        let mut stmt = self.conn.prepare("SELECT id FROM messages WHERE session_id = ?1")?;
        let message_ids: Vec<String> = stmt
            .query_map([session_id], |row| row.get(0))?
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);

        self.conn.execute(
            "DELETE FROM sessions WHERE id = ?1",
            [session_id],
        )?;
        for message_id in &message_ids {
            self.remove_message_attachments(message_id);
        }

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
            // 列表不带附件内容；需要附件时用 get_session 单独取某个会话。
            let messages = self.get_messages_with(&id, false)?;
            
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

    /// 读取单个会话（含消息及其图片/视频附件）。打开某个会话时用它，而不是把所有
    /// 会话的附件都读一遍。
    pub fn get_session(&self, session_id: &str) -> Result<Option<ChatSession>, Box<dyn std::error::Error>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, title, provider, model, api_config_id, working_directory, file_access_mode, created_at, updated_at
            FROM sessions
            WHERE id = ?1
            "#,
        )?;
        let mut rows = stmt.query([session_id])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let id: String = row.get(0)?;
        let messages = self.get_messages(&id)?;
        Ok(Some(ChatSession {
            id,
            title: row.get(1)?,
            provider: row.get(2)?,
            model: row.get(3)?,
            api_config_id: row.get(4)?,
            working_directory: row.get(5)?,
            file_access_mode: row.get(6)?,
            created_at: row.get(7)?,
            updated_at: row.get(8)?,
            messages,
        }))
    }

}
