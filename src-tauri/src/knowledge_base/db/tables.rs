// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ?????????????? / ?????????????

use super::*;

impl VectorStore {
    /// 为某个知识库创建向量表
    #[allow(dead_code)]
    pub async fn create_kb_table(&self, kb_id: &str, dim: i32) -> Result<(), KnowledgeBaseError> {
        let conn = self.get_conn()?;

        // 若不存在则创建 vectors 表
        conn.execute(
            r#"
            CREATE TABLE IF NOT EXISTS vectors (
                chunk_id TEXT PRIMARY KEY,
                document_id TEXT NOT NULL,
                kb_id TEXT NOT NULL,
                vector BLOB NOT NULL,
                FOREIGN KEY (chunk_id) REFERENCES chunks(id) ON DELETE CASCADE
            )
            "#,
            [],
        )
        .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

        // 创建索引以加快查询
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_vectors_kb ON vectors(kb_id)",
            [],
        )
        .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_vectors_doc ON vectors(document_id)",
            [],
        )
        .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

        log::info!("Created vector table for knowledge base: {} (dim: {})", kb_id, dim);
        Ok(())
    }

    /// 插入向量 —— 包了一层 `spawn_blocking`，避免文档导入时批量 SQLite 写入
    /// 阻塞异步执行器。
    pub async fn insert_vectors(
        &self,
        kb_id: &str,
        vectors: Vec<(String, String, String, Vec<f32>)>, // (chunk_id, document_id, content, vector)
    ) -> Result<(), KnowledgeBaseError> {
        let db_path = self.db_path.clone();
        let kb_id = kb_id.to_string();

        tokio::task::spawn_blocking(move || {
            let main_db_path = std::path::Path::new(&db_path)
                .parent()
                .map(|p| p.join("app.db"))
                .ok_or_else(|| KnowledgeBaseError::DatabaseError("Invalid db path".to_string()))?;

            let conn = rusqlite::Connection::open(&main_db_path)
                .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

            let count = vectors.len();
            for (chunk_id, document_id, _content, vector) in vectors {
                let vector_bytes = vector_to_bytes(&vector);
                conn.execute(
                    r#"
                    INSERT OR REPLACE INTO vectors (chunk_id, document_id, kb_id, vector)
                    VALUES (?1, ?2, ?3, ?4)
                    "#,
                    rusqlite::params![chunk_id, document_id, kb_id, vector_bytes],
                )
                .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;
            }

            log::info!("Inserted {} vectors for knowledge base: {}", count, kb_id);
            Ok(())
        })
        .await
        .map_err(|e| KnowledgeBaseError::DatabaseError(format!("spawn_blocking failed: {}", e)))?
    }

    /// 单个知识库的向量数超过这个值时，记一条提示日志说明本次是精确全量扫描。
    /// 这个阈值绝不会排除任何数据 —— 它只是提示：如果查询延迟在这个规模下已经
    /// 让用户能感知到，或许值得考虑上 ANN 索引。
    pub(super) const LARGE_KB_SCAN_HINT: u64 = 200_000;

    /// 按 document_id 删除向量
    pub async fn delete_document_vectors(
        &self,
        kb_id: &str,
        document_id: &str,
    ) -> Result<(), KnowledgeBaseError> {
        let conn = self.get_conn()?;
        conn.execute(
            "DELETE FROM vectors WHERE kb_id = ?1 AND document_id = ?2",
            [kb_id, document_id],
        )
        .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;
        log::info!("Deleted vectors for document: {} in {}", document_id, kb_id);
        Ok(())
    }

    /// 清空某个知识库的向量数据
    pub async fn drop_kb_table(&self, kb_id: &str) -> Result<(), KnowledgeBaseError> {
        let conn = self.get_conn()?;
        conn.execute("DELETE FROM vectors WHERE kb_id = ?1", [kb_id])
            .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;
        log::info!("Dropped vectors for knowledge base: {}", kb_id);
        Ok(())
    }

}
