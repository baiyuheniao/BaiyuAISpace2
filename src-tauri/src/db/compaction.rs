// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 上下文压缩快照的读写

use super::*;

impl Database {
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

}
