// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::search_text::tokenize_for_fts;
use super::types::*;

/// 基于 SQLite、用余弦相似度做检索的向量存储
pub struct VectorStore {
    db_path: String,
}

impl VectorStore {
    pub async fn new(db_path: &str) -> Result<Self, KnowledgeBaseError> {
        // 确保目录存在
        std::fs::create_dir_all(db_path)
            .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

        Ok(Self {
            db_path: db_path.to_string(),
        })
    }
    fn get_conn(&self) -> Result<rusqlite::Connection, KnowledgeBaseError> {
        let main_db_path = std::path::Path::new(&self.db_path)
            .parent()
            .map(|p| p.join("app.db"))
            .ok_or_else(|| KnowledgeBaseError::DatabaseError("Invalid db path".to_string()))?;
        rusqlite::Connection::open(&main_db_path)
            .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))
    }
}

/// 元数据用的 SQLite schema
pub fn init_sqlite_tables(conn: &rusqlite::Connection) -> Result<(), rusqlite::Error> {
    // 知识库表
    conn.execute(
        r#"
        CREATE TABLE IF NOT EXISTS knowledge_bases (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            description TEXT,
            embedding_api_config_id TEXT NOT NULL,
            chunk_size INTEGER NOT NULL DEFAULT 1000,
            chunk_overlap INTEGER NOT NULL DEFAULT 200,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            document_count INTEGER DEFAULT 0
        )
        "#,
        [],
    )?;

    // 迁移：若 chunk_size 和 chunk_overlap 列不存在则补上
    let table_info: Vec<String> = conn
        .prepare("PRAGMA table_info(knowledge_bases)")
        .unwrap()
        .query_map([], |row| row.get(1))
        .unwrap()
        .filter_map(|r| r.ok())
        .collect();
    
    // 若不存在则添加 embedding_provider（旧版遗留列）
    if !table_info.contains(&"embedding_provider".to_string()) {
        let _ = conn.execute(
            "ALTER TABLE knowledge_bases ADD COLUMN embedding_provider TEXT NOT NULL DEFAULT ''",
            [],
        );
    }
    
    // 若不存在则添加 embedding_model（旧版遗留列）
    if !table_info.contains(&"embedding_model".to_string()) {
        let _ = conn.execute(
            "ALTER TABLE knowledge_bases ADD COLUMN embedding_model TEXT NOT NULL DEFAULT ''",
            [],
        );
    }
    
    // 若不存在则添加 embedding_dim（旧版遗留列）
    if !table_info.contains(&"embedding_dim".to_string()) {
        let _ = conn.execute(
            "ALTER TABLE knowledge_bases ADD COLUMN embedding_dim INTEGER NOT NULL DEFAULT 1536",
            [],
        );
    }
    
    // 若不存在则添加 embedding_api_config_id
    if !table_info.contains(&"embedding_api_config_id".to_string()) {
        let _ = conn.execute(
            "ALTER TABLE knowledge_bases ADD COLUMN embedding_api_config_id TEXT NOT NULL DEFAULT ''",
            [],
        );
    }

    // 若不存在则添加 embedding_base_url
    if !table_info.contains(&"embedding_base_url".to_string()) {
        let _ = conn.execute(
            "ALTER TABLE knowledge_bases ADD COLUMN embedding_base_url TEXT NOT NULL DEFAULT ''",
            [],
        );
    }
    
    // 若不存在则添加 chunk_size 和 chunk_overlap
    if !table_info.contains(&"chunk_size".to_string()) {
        let _ = conn.execute(
            "ALTER TABLE knowledge_bases ADD COLUMN chunk_size INTEGER NOT NULL DEFAULT 1000",
            [],
        );
    }
    if !table_info.contains(&"chunk_overlap".to_string()) {
        let _ = conn.execute(
            "ALTER TABLE knowledge_bases ADD COLUMN chunk_overlap INTEGER NOT NULL DEFAULT 200",
            [],
        );
    }

    // 文档表
    conn.execute(
        r#"
        CREATE TABLE IF NOT EXISTS documents (
            id TEXT PRIMARY KEY,
            kb_id TEXT NOT NULL REFERENCES knowledge_bases(id) ON DELETE CASCADE,
            filename TEXT NOT NULL,
            file_type TEXT NOT NULL,
            file_size INTEGER,
            file_hash TEXT,
            content_preview TEXT,
            chunk_count INTEGER DEFAULT 0,
            status TEXT NOT NULL DEFAULT 'processing',
            error_message TEXT,
            created_at INTEGER NOT NULL
        )
        "#,
        [],
    )?;

    // chunks 表 —— 存放供关键词检索使用的实际文本内容
    conn.execute(
        r#"
        CREATE TABLE IF NOT EXISTS chunks (
            id TEXT PRIMARY KEY,
            document_id TEXT NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
            kb_id TEXT NOT NULL REFERENCES knowledge_bases(id) ON DELETE CASCADE,
            content TEXT NOT NULL,
            chunk_index INTEGER NOT NULL,
            token_count INTEGER,
            created_at INTEGER NOT NULL
        )
        "#,
        [],
    )?;

    // vectors 表 —— 存放 embedding 向量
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
    )?;

    // 用于全文检索的 FTS5 虚拟表（可选，取决于 FTS5 是否可用）。
    // 旧表使用 porter，只适合英文；现在文档在写入索引前先经中文分词，
    // 再交给 unicode61 索引。初始化时会自动重建旧索引，不触碰原文和向量。
    if let Err(e) = ensure_chinese_fts_index(conn) {
        log::warn!(
            "[KB] 中文关键词索引初始化失败，将在检索时回退到 LIKE: {}",
            e
        );
    }

    // 索引
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_kb_updated ON knowledge_bases(updated_at DESC)",
        [],
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_doc_kb ON documents(kb_id)",
        [],
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_chunk_doc ON chunks(document_id)",
        [],
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_chunk_kb ON chunks(kb_id)",
        [],
    )?;
    // 关键词检索用的索引
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_chunk_content ON chunks(content)",
        [],
    )?;
    // vectors 相关索引
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_vectors_kb ON vectors(kb_id)",
        [],
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_vectors_doc ON vectors(document_id)",
        [],
    )?;

    log::info!("Knowledge base SQLite tables initialized");
    Ok(())
}

fn ensure_chinese_fts_index(conn: &rusqlite::Connection) -> Result<(), rusqlite::Error> {
    const CREATE_FTS_SQL: &str = r#"
        CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(
            kb_id UNINDEXED,
            content,
            tokenize='unicode61 remove_diacritics 2'
        )
    "#;

    let existing_sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'chunks_fts'",
            [],
            |row| row.get(0),
        )
        .ok();

    let chunks_count: i64 = conn.query_row("SELECT COUNT(*) FROM chunks", [], |row| row.get(0))?;
    let indexed_count: i64 = if existing_sql.is_some() {
        conn.query_row("SELECT COUNT(*) FROM chunks_fts", [], |row| row.get(0))
            .unwrap_or(-1)
    } else {
        -1
    };

    let uses_chinese_index = existing_sql
        .as_deref()
        .map(|sql| sql.to_ascii_lowercase().contains("unicode61"))
        .unwrap_or(false);
    let needs_rebuild = !uses_chinese_index || indexed_count != chunks_count;

    if !needs_rebuild {
        return Ok(());
    }

    conn.execute("DROP TABLE IF EXISTS chunks_fts", [])?;
    conn.execute(CREATE_FTS_SQL, [])?;

    let rows: Vec<(i64, String, String)> = {
        let mut stmt = conn.prepare("SELECT rowid, kb_id, content FROM chunks ORDER BY rowid")?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };

    let mut insert =
        conn.prepare("INSERT INTO chunks_fts (rowid, kb_id, content) VALUES (?1, ?2, ?3)")?;
    for (rowid, kb_id, content) in &rows {
        let search_text = tokenize_for_fts(content);
        insert.execute(rusqlite::params![rowid, kb_id, search_text])?;
    }

    log::info!(
        "[KB] 中文关键词索引已重建，共写入 {} 个分块（无需重新生成向量）",
        rows.len()
    );
    Ok(())
}

// ============ ??? ============
//
// - tables: ?????????????/?????????????
// - search: ?????????? top-k?

mod search;
mod tables;

use search::*;

#[cfg(test)]
mod tests;
