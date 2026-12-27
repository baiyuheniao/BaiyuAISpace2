// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ???????????????????? chunk????????

use super::*;

impl Retriever {
    /// 从数据库获取知识库配置
    #[allow(dead_code)]
    pub(super) async fn get_knowledge_base(&self, kb_id: &str) -> Result<KnowledgeBase, KnowledgeBaseError> {
        let db_path = self.db_path.clone();
        let kb_id = kb_id.to_string();
        
        tokio::task::spawn_blocking(move || {
            let conn = rusqlite::Connection::open(&db_path)
                .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;
            
            conn.query_row(
                "SELECT id, name, description, embedding_api_config_id,
                 chunk_size, chunk_overlap, created_at, updated_at, document_count,
                 COALESCE(embedding_provider, ''), COALESCE(embedding_model, ''), COALESCE(embedding_base_url, '')
                 FROM knowledge_bases WHERE id = ?1",
                [&kb_id],
                |row| {
                    Ok(KnowledgeBase {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        description: row.get(2)?,
                        embedding_api_config_id: row.get(3)?,
                        chunk_size: row.get(4)?,
                        chunk_overlap: row.get(5)?,
                        created_at: row.get(6)?,
                        updated_at: row.get(7)?,
                        document_count: row.get(8)?,
                        embedding_provider: row.get(9)?,
                        embedding_model: row.get(10)?,
                        embedding_base_url: row.get(11)?,
                    })
                }
            ).map_err(|e| KnowledgeBaseError::NotFound(format!("Knowledge base not found: {}", e)))
        }).await.map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?
    }

    /// 用 SQLite 中的元数据丰富 chunk 结果
    /// 对应 #38 的修复：改用 JOIN 而不是 N+1 次查询
    pub(super) async fn enrich_chunks(
        &self,
        results: Vec<(String, String, String, f32)>, // (chunk_id, doc_id, content, score)
        kb_id: &str,
    ) -> Result<Vec<RetrievedChunk>, KnowledgeBaseError> {
        let db_path = self.db_path.clone();
        let kb_id = kb_id.to_string();

        tokio::task::spawn_blocking(move || {
            let conn = rusqlite::Connection::open(&db_path)
                .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

            if results.is_empty() {
                return Ok(Vec::new());
            }

            // 构建一条带 JOIN 的查询，一次性拿到所有元数据
            let placeholders: String = results.iter()
                .map(|_| "?")
                .collect::<Vec<_>>()
                .join(",");

            let chunk_ids: Vec<&str> = results.iter()
                .map(|(id, _, _, _)| id.as_str())
                .collect();

            let query = format!(
                r#"
                SELECT c.id, c.chunk_index, c.token_count,
                       COALESCE(d.filename, 'Unknown') as filename
                FROM chunks c
                LEFT JOIN documents d ON c.document_id = d.id
                WHERE c.id IN ({})
                "#,
                placeholders
            );

            let mut stmt = conn.prepare(&query)
                .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

            let metadata_rows: std::collections::HashMap<String, (i32, i32, String)> = stmt
                .query_map(rusqlite::params_from_iter(chunk_ids), |row| {
                    let id: String = row.get(0)?;
                    let chunk_index: i32 = row.get(1)?;
                    let token_count: i32 = row.get(2)?;
                    let filename: String = row.get(3)?;
                    Ok((id, (chunk_index, token_count, filename)))
                })
                .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?
                .filter_map(|r| r.ok())
                .collect();

            let chunks: Vec<RetrievedChunk> = results
                .into_iter()
                .map(|(chunk_id, doc_id, content, score)| {
                    let (chunk_index, token_count, filename) = metadata_rows
                        .get(&chunk_id)
                        .cloned()
                        .unwrap_or((0, 0, "Unknown".to_string()));

                    RetrievedChunk {
                        chunk: Chunk {
                            id: chunk_id,
                            document_id: doc_id.clone(),
                            kb_id: kb_id.clone(),
                            content,
                            chunk_index,
                            token_count,
                        },
                        score,
                        vector_score: Some(score),
                        keyword_score: None,
                        document_filename: filename,
                    }
                })
                .collect();

            Ok(chunks)
        }).await.map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?
    }

}
