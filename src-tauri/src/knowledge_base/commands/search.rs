// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ????????

use super::*;

/// 检索知识库
///
/// # 对应 #32 的修复：
/// - API Key 改为通过 embedding_api_config_id 从安全存储中读取
#[tauri::command]
pub async fn search_knowledge_base(
    request: RetrievalRequest,
    kb_state: State<'_, KbState>,
) -> Result<RetrievalResult, KnowledgeBaseError> {
    // 从知识库中获取 embedding API 配置
    let (embedding_api_config_id, embedding_provider, embedding_model, embedding_base_url) = {
        let conn = rusqlite::Connection::open(&kb_state.db_path)
            .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

        let (config_id, provider, model, base_url): (String, String, String, String) = conn
            .query_row(
                "SELECT embedding_api_config_id, COALESCE(embedding_provider, ''), COALESCE(embedding_model, ''), COALESCE(embedding_base_url, '') FROM knowledge_bases WHERE id = ?1",
                [&request.kb_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => {
                    KnowledgeBaseError::NotFound(request.kb_id.clone())
                }
                other => KnowledgeBaseError::DatabaseError(other.to_string()),
            })?;

        // 仅对创建于 embedding_provider/model 字段引入之前的旧知识库，
        // 才回退到 OpenAI 默认值。
        if provider.is_empty() || model.is_empty() {
            (config_id, "openai".to_string(), "text-embedding-3-small".to_string(), String::new())
        } else {
            (config_id, provider, model, base_url)
        }
    };

    // 从安全存储中读取 API Key（#32）
    let api_key = get_embedding_api_key(&embedding_api_config_id)?;

    let retriever = Retriever::new(kb_state.vector_store.clone(), kb_state.db_path.clone());
    let mut result = retriever.retrieve(request.clone(), &embedding_provider, &embedding_model, &embedding_base_url, &api_key).await?;

    // 可选的 reranker 精排环节
    if let Some(ref config_id) = request.reranker_config_id {
        if !result.chunks.is_empty() {
            match get_reranker_api_key(config_id) {
                Ok(reranker_key) => {
                    let base_url = request.reranker_base_url.as_deref().unwrap_or("");
                    let model = request.reranker_model.as_deref().unwrap_or("");
                    let top_n = request.rerank_top_n.unwrap_or(request.top_k) as usize;
                    let unranked_chunks = result.chunks.clone();
                    match crate::knowledge_base::reranker::rerank_chunks(
                        &request.query,
                        result.chunks,
                        top_n,
                        &reranker_key,
                        model,
                        base_url,
                    ).await {
                        Ok(reranked) => {
                            result.total_chunks = reranked.len() as i32;
                            result.chunks = reranked;
                        }
                        Err(e) => {
                            log::warn!("[KB] Reranker failed, returning unranked results: {}", e);
                            result.chunks = unranked_chunks;
                            result.total_chunks = result.chunks.len() as i32;
                            result.warnings.push(RetrievalWarning {
                                code: "reranker_fallback".to_string(),
                                message:
                                    "Reranker 精排暂时不可用，已自动使用原始检索结果。"
                                        .to_string(),
                            });
                        }
                    }
                }
                Err(e) => {
                    log::warn!("[KB] Could not load reranker API key: {}", e);
                    result.warnings.push(RetrievalWarning {
                        code: "reranker_fallback".to_string(),
                        message:
                            "Reranker 配置不可用，已自动使用原始检索结果，请检查精排配置。"
                                .to_string(),
                    });
                }
            }
        }
    }

    Ok(result)
}

/// 从系统 keyring 中取出 reranker 的 API Key
fn get_reranker_api_key(config_id: &str) -> Result<String, KnowledgeBaseError> {
    let entry = Entry::new(
        "BaiyuAISpace",
        &format!("api_keys_reranker_{}", config_id),
    ).map_err(|e| KnowledgeBaseError::InvalidConfig(format!("Failed to access keyring: {}", e)))?;

    match entry.get_password() {
        Ok(key) => Ok(key),
        Err(keyring::Error::NoEntry) => Err(KnowledgeBaseError::InvalidConfig(
            format!("Reranker API key not found for config: {}", config_id)
        )),
        Err(e) => Err(KnowledgeBaseError::InvalidConfig(
            format!("Failed to retrieve reranker API key: {}", e)
        )),
    }
}
