// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::types::*;
use super::db::VectorStore;
use super::embedding::generate_single_embedding;
use super::search_text::{build_fts_query, extract_query_terms, keyword_coverage};
use rusqlite::types::Value;
use std::sync::Arc;

pub struct Retriever {
    vector_store: Arc<VectorStore>,
    db_path: String,
}

impl Retriever {
    pub fn new(vector_store: Arc<VectorStore>, db_path: String) -> Self {
        Self { vector_store, db_path }
    }

    /// 检索出相关 chunk，然后可选地为每条结果扩展句子窗口上下文
    /// （来自同一文档的相邻 chunk）。
    pub async fn retrieve(
        &self,
        request: RetrievalRequest,
        embedding_provider: &str,
        embedding_model: &str,
        embedding_base_url: &str,
        api_key: &str,
    ) -> Result<RetrievalResult, KnowledgeBaseError> {
        let window_size = request.window_size;

        let mut result = match request.retrieval_mode {
            RetrievalMode::Vector => {
                self.vector_search(&request, embedding_provider, embedding_model, embedding_base_url, api_key).await
            }
            RetrievalMode::Keyword => {
                self.keyword_search(&request).await
            }
            RetrievalMode::Hybrid => {
                self.hybrid_search(&request, embedding_provider, embedding_model, embedding_base_url, api_key).await
            }
        }?;

        if window_size > 0 && !result.chunks.is_empty() {
            result.chunks = self.expand_windows(result.chunks, window_size).await?;
        }

        Ok(result)
    }

    /// 为每个检索到的 chunk 扩展最多 `window` 个相邻 chunk（左右各取，同一文档内，
    /// 按 chunk_index 排序）。命中 chunk 的内容会被替换为拼接后的窗口内容，
    /// 让 LLM 获得更丰富的上下文，同时不影响任何分数或排名。
    async fn expand_windows(
        &self,
        chunks: Vec<RetrievedChunk>,
        window: i32,
    ) -> Result<Vec<RetrievedChunk>, KnowledgeBaseError> {
        let db_path = self.db_path.clone();

        // 在移动 `chunks` 之前先收集好各项标识
        let targets: Vec<(String, String, i32)> = chunks
            .iter()
            .map(|c| (c.chunk.id.clone(), c.chunk.document_id.clone(), c.chunk.chunk_index))
            .collect();

        let expanded = tokio::task::spawn_blocking(move || {
            let conn = rusqlite::Connection::open(&db_path)
                .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

            let mut stmt = conn
                .prepare(
                    "SELECT content FROM chunks \
                     WHERE document_id = ?1 AND chunk_index BETWEEN ?2 AND ?3 \
                     ORDER BY chunk_index ASC",
                )
                .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

            let mut map: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();

            for (chunk_id, doc_id, chunk_index) in &targets {
                let contents: Vec<String> = stmt
                    .query_map(
                        rusqlite::params![doc_id, chunk_index - window, chunk_index + window],
                        |row| row.get(0),
                    )
                    .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?
                    .filter_map(|r| r.ok())
                    .collect();

                map.insert(chunk_id.clone(), contents.join("\n"));
            }

            Ok::<_, KnowledgeBaseError>(map)
        })
        .await
        .map_err(|e| KnowledgeBaseError::DatabaseError(format!("spawn_blocking: {}", e)))??;

        let result = chunks
            .into_iter()
            .map(|mut c| {
                if let Some(content) = expanded.get(&c.chunk.id) {
                    c.chunk.content = content.clone();
                }
                c
            })
            .collect();

        Ok(result)
    }
}

/// 用检索到的 chunk 为 LLM 构建上下文
#[allow(dead_code)]
pub fn build_context(chunks: &[RetrievedChunk], query: &str) -> String {
    if chunks.is_empty() {
        return query.to_string();
    }
    
    let mut context_parts = vec![
        "基于以下参考文档回答问题：".to_string(),
        String::new(),
    ];
    
    for (i, chunk) in chunks.iter().enumerate() {
        context_parts.push(format!(
            "[文档 {}: {}]\n{}",
            i + 1,
            chunk.document_filename,
            chunk.chunk.content
        ));
        context_parts.push(String::new());
    }
    
    context_parts.push("---".to_string());
    context_parts.push(String::new());
    context_parts.push(format!("问题：{}", query));
    
    context_parts.join("\n")
}

// ============ ??? ============
//
// - search: ???? / ??????FTS + LIKE ???/ ??
// - chunks: ??????????????? chunk ???????

mod chunks;
mod search;

#[cfg(test)]
mod tests;
