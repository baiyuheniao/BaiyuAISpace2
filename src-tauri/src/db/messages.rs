// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 聊天消息与上下文压缩快照的读写

use super::*;

impl Database {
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
        // 空数组等同于没有记录，统一存 NULL，避免给每条普通回复都落一个 "[]"。
        let tool_calls = message
            .tool_calls
            .as_ref()
            .filter(|value| !value.is_null() && value.as_array().map_or(true, |items| !items.is_empty()))
            .map(serde_json::to_string)
            .transpose()?;
        let thinking_blocks = message
            .thinking_blocks
            .as_ref()
            .filter(|blocks| !blocks.is_empty())
            .map(serde_json::to_string)
            .transpose()?;
        let attachments = self.store_message_attachments(message)?;
        self.conn.execute(
            r#"
            INSERT INTO messages (
                id, session_id, role, content, timestamp, error, token_usage,
                tool_calls, attachments, thinking, thinking_blocks
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(id) DO UPDATE SET
                content = excluded.content,
                error = excluded.error,
                token_usage = excluded.token_usage,
                tool_calls = excluded.tool_calls,
                -- 这次保存没带附件（比如只是回写助手回复）时保留原有附件，不当作"清空"
                attachments = COALESCE(excluded.attachments, messages.attachments),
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
                tool_calls,
                attachments,
                message.thinking,
                thinking_blocks,
            ],
        )?;

        self.conn.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            [&chrono::Utc::now().timestamp_millis().to_string(), session_id],
        )?;

        // 清单已经安全落库，这时才清理上一版附件文件。
        if let Some(manifest) = attachments.as_deref() {
            self.prune_message_attachments(&message.id, manifest);
        }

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
        self.remove_message_attachments(message_id);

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
        self.get_messages_with(session_id, true)
    }

    /// `include_attachments` 为 false 时不读附件文件（图片/视频留空），用于一次返回
    /// 所有会话的列表——不能为了列表把整个媒体库都读成 base64 传给前端。
    pub fn get_messages_with(
        &self,
        session_id: &str,
        include_attachments: bool,
    ) -> Result<Vec<ChatMessage>, Box<dyn std::error::Error>> {
        log::info!("[get_messages] Querying messages for session_id: {}, db_path: {}", session_id, self.path);
        
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, role, content, timestamp, error, token_usage, tool_calls, attachments, thinking, thinking_blocks
            FROM messages
            WHERE session_id = ?
            ORDER BY timestamp ASC
            "#,
        )?;

        let rows = stmt.query_map([session_id], |row| {
            let error: Option<String> = row.get(4)?;
            let token_usage_json: Option<String> = row.get(5)?;
            let tool_calls_json: Option<String> = row.get(6)?;
            let attachments_json: Option<String> = row.get(7)?;
            let thinking: Option<String> = row.get(8)?;
            let thinking_blocks_json: Option<String> = row.get(9)?;
            let id: String = row.get(0)?;
            let (images, videos) = match attachments_json.as_deref() {
                Some(manifest) if include_attachments => self.load_message_attachments(&id, manifest),
                _ => (vec![], vec![]),
            };
            Ok(ChatMessage {
                id,
                role: row.get(1)?,
                content: row.get(2)?,
                timestamp: row.get(3)?,
                error: if error.as_deref() == Some("") { None } else { error },
                images,
                videos,
                // 空字符串当作没有思考内容，避免前端拿到 Some("") 又当成有思考去回传
                thinking: thinking.filter(|t| !t.is_empty()),
                thinking_blocks: thinking_blocks_json
                    .as_deref()
                    .and_then(|value| serde_json::from_str(value).ok())
                    .filter(|blocks: &Vec<serde_json::Value>| !blocks.is_empty()),
                token_usage: token_usage_json.as_deref().and_then(|value| serde_json::from_str(value).ok()),
                tool_calls: tool_calls_json.as_deref().and_then(|value| serde_json::from_str(value).ok()),
            })
        })?;

        let messages: Result<Vec<_>, _> = rows.collect();
        log::info!("get_messages for session {}: {} messages", session_id, messages.as_ref().map(|m| m.len()).unwrap_or(0));
        Ok(messages?)
    }

}
