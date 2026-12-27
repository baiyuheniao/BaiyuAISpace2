// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ???????

use super::*;

/// 根据 embedding 配置 ID 从系统 keyring 中取出对应的 API Key
/// keyring 条目格式为：emb_{config_id}
pub(super) fn get_embedding_api_key(config_id: &str) -> Result<String, KnowledgeBaseError> {
    let entry = Entry::new(
        "BaiyuAISpace",
        &format!("api_keys_emb_{}", config_id),
    ).map_err(|e| KnowledgeBaseError::InvalidConfig(format!("Failed to access keyring: {}", e)))?;

    match entry.get_password() {
        Ok(key) => Ok(key),
        Err(keyring::Error::NoEntry) => {
            Err(KnowledgeBaseError::InvalidConfig(
                format!("Embedding API key not found for config: {}. Please set it in Settings.", config_id)
            ))
        }
        Err(e) => Err(KnowledgeBaseError::InvalidConfig(
            format!("Failed to retrieve API key: {}", e)
        )),
    }
}

/// 创建新知识库
#[tauri::command]
pub async fn create_knowledge_base(
    request: CreateKnowledgeBaseRequest,
    kb_state: State<'_, KbState>,
) -> Result<KnowledgeBase, KnowledgeBaseError> {
    log::info!("[KB] Creating knowledge base: {:?}", request);

    if request.embedding_provider.trim().is_empty() || request.embedding_model.trim().is_empty() {
        return Err(KnowledgeBaseError::InvalidConfig(
            "embedding_provider and embedding_model are required".to_string()
        ));
    }

    // 校验 chunk_overlap 必须小于 chunk_size
    let chunk_size = request.chunk_size.unwrap_or(1000);
    let chunk_overlap = request.chunk_overlap.unwrap_or(200);
    if chunk_overlap >= chunk_size {
        return Err(KnowledgeBaseError::InvalidConfig(
            format!("chunk_overlap ({}) must be less than chunk_size ({})", chunk_overlap, chunk_size)
        ));
    }

    let conn = rusqlite::Connection::open(&kb_state.db_path)
        .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

    let id = Uuid::new_v4().to_string();
    let now = chrono::Utc::now().timestamp_millis();

    log::info!("[KB] Inserting with chunk_size={}, chunk_overlap={}", chunk_size, chunk_overlap);

    let result = conn.execute(
        r#"
        INSERT INTO knowledge_bases
        (id, name, description, embedding_provider, embedding_model, embedding_dim, embedding_api_config_id, embedding_base_url, chunk_size, chunk_overlap, created_at, updated_at, document_count)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 0)
        "#,
        rusqlite::params![
            &id,
            &request.name,
            &request.description,
            &request.embedding_provider,
            &request.embedding_model,
            1536i32,     // embedding_dim —— 默认 1536
            &request.embedding_api_config_id,
            &request.embedding_base_url,
            chunk_size,
            chunk_overlap,
            now,
            now,
        ],
    );

    match result {
        Ok(rows) => {
            log::info!("[KB] Successfully created, rows affected: {}", rows);
        }
        Err(e) => {
            log::error!("[KB] Failed to insert: {}", e);
            return Err(KnowledgeBaseError::DatabaseError(e.to_string()));
        }
    }

    log::info!("Created knowledge base: {} ({})", request.name, id);

    Ok(KnowledgeBase {
        id,
        name: request.name,
        description: request.description,
        embedding_api_config_id: request.embedding_api_config_id,
        embedding_provider: request.embedding_provider,
        embedding_model: request.embedding_model,
        embedding_base_url: request.embedding_base_url,
        chunk_size,
        chunk_overlap,
        created_at: now,
        updated_at: now,
        document_count: 0,
    })
}

/// 列出所有知识库
#[tauri::command]
pub async fn list_knowledge_bases(
    kb_state: State<'_, KbState>,
) -> Result<Vec<KnowledgeBase>, KnowledgeBaseError> {
    let conn = rusqlite::Connection::open(&kb_state.db_path)
        .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

    let mut stmt = conn.prepare(
        "SELECT id, name, description, embedding_api_config_id,
         chunk_size, chunk_overlap, created_at, updated_at, document_count,
         COALESCE(embedding_provider, ''), COALESCE(embedding_model, ''), COALESCE(embedding_base_url, '')
         FROM knowledge_bases ORDER BY updated_at DESC"
    ).map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

    let rows = stmt.query_map([], |row| {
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
    }).map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

    let mut bases = Vec::new();
    for row in rows {
        bases.push(row.map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?);
    }

    Ok(bases)
}

/// 删除知识库
#[tauri::command]
pub async fn delete_knowledge_base(
    kb_id: String,
    kb_state: State<'_, KbState>,
) -> Result<(), KnowledgeBaseError> {
    let conn = rusqlite::Connection::open(&kb_state.db_path)
        .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

    // 检查知识库是否存在
    let exists: bool = conn.query_row(
        "SELECT COUNT(*) FROM knowledge_bases WHERE id = ?1",
        [&kb_id],
        |row| row.get(0),
    ).map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

    if !exists {
        return Err(KnowledgeBaseError::NotFound(format!("Knowledge base not found: {}", kb_id)));
    }

    // 从 SQLite 中删除（级联删除会自动清掉关联的 documents 和 chunks）
    conn.execute(
        "DELETE FROM knowledge_bases WHERE id = ?1",
        [&kb_id],
    ).map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

    // 删除向量表
    kb_state.vector_store.drop_kb_table(&kb_id).await?;

    log::info!("Deleted knowledge base: {}", kb_id);
    Ok(())
}
