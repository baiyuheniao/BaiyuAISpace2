// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ???????????FTS + LIKE ????????

use super::*;

impl Retriever {
    /// 纯向量相似度检索
    pub(super) async fn vector_search(
        &self,
        request: &RetrievalRequest,
        embedding_provider: &str,
        embedding_model: &str,
        embedding_base_url: &str,
        api_key: &str,
    ) -> Result<RetrievalResult, KnowledgeBaseError> {
        // 使用传入的 embedding 配置生成查询向量
        let query_vector = generate_single_embedding(
            &request.query,
            embedding_provider,
            api_key,
            embedding_model,
            embedding_base_url,
        ).await?;

        // 在向量存储中检索
        let results = self.vector_store
            .search(&request.kb_id, query_vector, request.top_k)
            .await?;

        // 转换为带完整元数据的 RetrievedChunk
        let chunks = self.enrich_chunks(results, &request.kb_id).await?;

        // 按相似度阈值过滤
        let filtered_chunks: Vec<_> = chunks
            .into_iter()
            .filter(|c| c.score >= request.similarity_threshold)
            .collect();

        Ok(RetrievalResult {
            query: request.query.clone(),
            total_chunks: filtered_chunks.len() as i32,
            chunks: filtered_chunks,
            warnings: Vec::new(),
        })
    }

    /// 纯关键词检索，使用 SQLite FTS 或 LIKE
    pub(super) async fn keyword_search(
        &self,
        request: &RetrievalRequest,
    ) -> Result<RetrievalResult, KnowledgeBaseError> {
        let db_path = self.db_path.clone();
        let kb_id = request.kb_id.clone();
        let query = request.query.clone();
        let top_k = request.top_k;
        
        // 在阻塞任务中执行 SQLite 操作
        let chunks = tokio::task::spawn_blocking(move || {
            let conn = rusqlite::Connection::open(&db_path)
                .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

            // 优先尝试 FTS5，失败则回退到 LIKE 查询
            match Self::search_with_fts_blocking(&conn, &kb_id, &query, top_k) {
                Ok(chunks) if !chunks.is_empty() => Ok(chunks),
                Ok(_) => Self::search_with_like_blocking(&conn, &kb_id, &query, top_k),
                Err(e) => {
                    log::warn!("[KB] FTS5 检索失败，回退到 LIKE: {}", e);
                    Self::search_with_like_blocking(&conn, &kb_id, &query, top_k)
                }
            }
        }).await.map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))??;

        Ok(RetrievalResult {
            query: request.query.clone(),
            total_chunks: chunks.len() as i32,
            chunks,
            warnings: Vec::new(),
        })
    }

    /// 混合检索：结合向量与关键词
    pub(super) async fn hybrid_search(
        &self,
        request: &RetrievalRequest,
        embedding_provider: &str,
        embedding_model: &str,
        embedding_base_url: &str,
        api_key: &str,
    ) -> Result<RetrievalResult, KnowledgeBaseError> {
        // 两种方式都用更大的 top_k 取结果，便于后续融合。
        // 把 similarity_threshold 清零，这样 vector_search 就不会在候选项还没机会被
        // RRF 中的关键词排名"捞回来"之前就被预先过滤掉 —— 向量相似度低但关键词精确
        // 命中的 chunk 应该能在合并阶段存活下来。
        // RRF 分数（约 0.001–0.033）和余弦相似度（0–1）不是同一量纲，无法直接比较，
        // 所以我们在合并后的输出上也跳过阈值过滤。
        let mut vector_request = request.clone();
        vector_request.top_k = request.top_k * 2;
        vector_request.similarity_threshold = 0.0;

        let mut keyword_request = request.clone();
        keyword_request.top_k = request.top_k * 2;

        let vector_result = self.vector_search(&vector_request, embedding_provider, embedding_model, embedding_base_url, api_key).await?;
        let keyword_result = self.keyword_search(&keyword_request).await?;

        // 使用 RRF 合并并重新排序
        let merged = self.merge_results(
            vector_result.chunks,
            keyword_result.chunks,
            request.top_k,
        );

        // 阈值要作用在原始的余弦分数（vector_score）上，而不是 RRF 分数 —— RRF
        // 的值（约 0.001–0.033）和 similarity_threshold（0–1）不可比较。一个 chunk
        // 只要满足以下任一条件即算通过：向量相似度高于阈值，或者它命中了关键词
        // （关键词命中本身就是一种相关性信号）。
        let filtered: Vec<_> = merged
            .into_iter()
            .filter(|c| {
                c.vector_score.map_or(false, |vs| vs >= request.similarity_threshold)
                    || c.keyword_score.is_some()
            })
            .collect();

        Ok(RetrievalResult {
            query: request.query.clone(),
            total_chunks: filtered.len() as i32,
            chunks: filtered,
            warnings: Vec::new(),
        })
    }

    /// 使用 FTS5（全文检索）进行搜索 —— 阻塞版本
    /// 对应 #37 的修复：对用户查询中的 FTS5 特殊字符做转义
    pub(super) fn search_with_fts_blocking(
        conn: &rusqlite::Connection,
        kb_id: &str,
        query: &str,
        top_k: i32,
    ) -> Result<Vec<RetrievedChunk>, KnowledgeBaseError> {
        // 检查 FTS 表是否存在
        let fts_exists: bool = conn.query_row(
            "SELECT name FROM sqlite_master WHERE type='table' AND name='chunks_fts'",
            [],
            |_| Ok(true)
        ).unwrap_or(false);

        if !fts_exists {
            return Err(KnowledgeBaseError::RetrievalError("FTS5 not available".to_string()));
        }

        // 构建 FTS 查询：转义特殊字符，并把每个词用双引号包起来
        // FTS5 的特殊字符包括：" * ( ) : ^ [ ] { } + - AND OR NOT NEAR
        let Some((fts_query, terms)) = build_fts_query(query) else {
            return Ok(Vec::new());
        };
        let candidate_limit = top_k.max(1).saturating_mul(4);

        let mut stmt = conn.prepare(
            r#"
            SELECT c.id, c.document_id, c.content, c.chunk_index, c.token_count, d.filename,
                   bm25(chunks_fts) AS fts_rank
            FROM chunks_fts
            JOIN chunks c ON chunks_fts.rowid = c.rowid
            JOIN documents d ON c.document_id = d.id
            WHERE chunks_fts.kb_id = ?1 AND chunks_fts MATCH ?2
            ORDER BY fts_rank
            LIMIT ?3
            "#
        ).map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

        let rows = stmt.query_map(
            rusqlite::params![kb_id, &fts_query, candidate_limit],
            |row| {
                let content: String = row.get(2)?;
                let coverage = keyword_coverage(&content, &terms);
                Ok((
                    RetrievedChunk {
                        chunk: Chunk {
                            id: row.get(0)?,
                            document_id: row.get(1)?,
                            kb_id: kb_id.to_string(),
                            content,
                            chunk_index: row.get(3)?,
                            token_count: row.get(4)?,
                        },
                        score: coverage,
                        vector_score: None,
                        keyword_score: Some(coverage),
                        document_filename: row.get(5)?,
                    },
                    row.get::<_, f64>(6)?,
                ))
            }
        ).map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

        let mut ranked = Vec::new();
        for row in rows {
            ranked.push(row.map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?);
        }

        ranked.sort_by(|(a, a_rank), (b, b_rank)| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    a_rank
                        .partial_cmp(b_rank)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        });
        ranked.truncate(top_k.max(0) as usize);

        Ok(ranked.into_iter().map(|(chunk, _)| chunk).collect())
    }

    /// 使用 LIKE 查询进行搜索（FTS 不可用时的回退方案）—— 阻塞版本
    /// 对应 #37 的修复：对用户查询中的 LIKE 通配符做转义
    pub(super) fn search_with_like_blocking(
        conn: &rusqlite::Connection,
        kb_id: &str,
        query: &str,
        top_k: i32,
    ) -> Result<Vec<RetrievedChunk>, KnowledgeBaseError> {
        // 构建带通配符的 LIKE 模式，同时转义 LIKE 的特殊字符
        let terms = extract_query_terms(query);
        if terms.is_empty() {
            return Ok(Vec::new());
        }

        let candidate_limit = top_k.max(1).saturating_mul(8);
        let conditions = (0..terms.len())
            .map(|index| format!("c.content LIKE ?{} ESCAPE '\\'", index + 2))
            .collect::<Vec<_>>()
            .join(" OR ");
        let limit_param = terms.len() + 2;
        let sql = format!(
            r#"
            SELECT c.id, c.document_id, c.content, c.chunk_index, c.token_count, d.filename
            FROM chunks c
            JOIN documents d ON c.document_id = d.id
            WHERE c.kb_id = ?1 AND ({})
            LIMIT ?{}
            "#,
            conditions, limit_param
        );
        let mut stmt = conn.prepare(
            &sql
        ).map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

        let mut values = Vec::with_capacity(terms.len() + 2);
        values.push(Value::Text(kb_id.to_string()));
        for term in &terms {
            let escaped = term
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            values.push(Value::Text(format!("%{}%", escaped)));
        }
        values.push(Value::Integer(candidate_limit as i64));

        let rows = stmt.query_map(
            rusqlite::params_from_iter(values.iter()),
            |row| {
                let content: String = row.get(2)?;
                let coverage = keyword_coverage(&content, &terms);
                Ok(RetrievedChunk {
                    chunk: Chunk {
                        id: row.get(0)?,
                        document_id: row.get(1)?,
                        kb_id: kb_id.to_string(),
                        content,
                        chunk_index: row.get(3)?,
                        token_count: row.get(4)?,
                    },
                    score: coverage,
                    vector_score: None,
                    keyword_score: Some(coverage),
                    document_filename: row.get(5)?,
                })
            }
        ).map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

        let mut chunks = Vec::new();
        for row in rows {
            chunks.push(row.map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?);
        }

        chunks.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        chunks.truncate(top_k.max(0) as usize);

        Ok(chunks)
    }

    /// 使用 RRF（Reciprocal Rank Fusion，倒数排名融合）合并向量与关键词检索结果
    pub(super) fn merge_results(
        &self,
        vector_chunks: Vec<RetrievedChunk>,
        keyword_chunks: Vec<RetrievedChunk>,
        top_k: i32,
    ) -> Vec<RetrievedChunk> {
        let k = 60.0; // RRF 常数
        let mut scores: std::collections::HashMap<String, (RetrievedChunk, f32)> = std::collections::HashMap::new();
        
        // 加入向量分数
        for (rank, chunk) in vector_chunks.iter().enumerate() {
            let rrf_score = 1.0 / (k + rank as f32);
            scores.entry(chunk.chunk.id.clone())
                .and_modify(|(_, score)| *score += rrf_score)
                .or_insert_with(|| {
                    let mut c = chunk.clone();
                    c.vector_score = chunk.vector_score.or(Some(chunk.score));
                    (c, rrf_score)
                });
        }
        
        // 加入关键词分数
        for (rank, chunk) in keyword_chunks.iter().enumerate() {
            let rrf_score = 1.0 / (k + rank as f32);
            scores.entry(chunk.chunk.id.clone())
                .and_modify(|(c, score)| {
                    *score += rrf_score;
                    c.keyword_score = chunk.keyword_score.or(Some(chunk.score));
                })
                .or_insert_with(|| {
                    let mut c = chunk.clone();
                    c.keyword_score = chunk.keyword_score.or(Some(chunk.score));
                    (c, rrf_score)
                });
        }
        
        // 按 RRF 分数排序并取前 top_k 个
        let mut results: Vec<_> = scores.into_iter()
            .map(|(_, (mut chunk, score))| {
                chunk.score = score;
                chunk
            })
            .collect();
        
        results.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        results.truncate(top_k as usize);
        
        results
    }
}
