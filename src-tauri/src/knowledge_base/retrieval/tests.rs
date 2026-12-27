// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ??????????

use super::*;
use crate::knowledge_base::search_text::tokenize_for_fts;


fn setup_keyword_db() -> rusqlite::Connection {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(
        r#"
        CREATE TABLE documents (
            id TEXT PRIMARY KEY,
            filename TEXT NOT NULL
        );
        CREATE TABLE chunks (
            id TEXT PRIMARY KEY,
            document_id TEXT NOT NULL,
            kb_id TEXT NOT NULL,
            content TEXT NOT NULL,
            chunk_index INTEGER NOT NULL,
            token_count INTEGER NOT NULL
        );
        CREATE VIRTUAL TABLE chunks_fts USING fts5(
            kb_id UNINDEXED,
            content,
            tokenize='unicode61 remove_diacritics 2'
        );
        INSERT INTO documents (id, filename) VALUES ('doc-1', '英语教材.docx');
        "#,
    )
    .unwrap();

    let chunks = [
        (
            "chunk-irrelevant",
            "spaceship 是由 space 和 ship 构成的合成词。",
            0,
        ),
        (
            "chunk-answer",
            "⑤ better（词性：动词；词义：改善，使更好）。",
            1,
        ),
    ];
    for (id, content, index) in chunks {
        conn.execute(
            "INSERT INTO chunks (id, document_id, kb_id, content, chunk_index, token_count)
             VALUES (?1, 'doc-1', 'kb-1', ?2, ?3, 20)",
            rusqlite::params![id, content, index],
        )
        .unwrap();
        let rowid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO chunks_fts (rowid, kb_id, content) VALUES (?1, 'kb-1', ?2)",
            rusqlite::params![rowid, tokenize_for_fts(content)],
        )
        .unwrap();
    }

    conn
}

#[test]
fn chinese_fts_question_finds_answer_without_exact_sentence_match() {
    let conn = setup_keyword_db();
    let chunks = Retriever::search_with_fts_blocking(
        &conn,
        "kb-1",
        "根据教材，第16题中第二个 better 是什么词性、意思是什么？",
        5,
    )
    .unwrap();

    assert!(!chunks.is_empty());
    assert_eq!(chunks[0].chunk.id, "chunk-answer");
    assert!(chunks[0].keyword_score.unwrap_or_default() > 0.0);
}

#[test]
fn like_fallback_matches_individual_chinese_terms() {
    let conn = setup_keyword_db();
    let chunks =
        Retriever::search_with_like_blocking(&conn, "kb-1", "请回答 better 的词性和意思", 5)
            .unwrap();

    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].chunk.id, "chunk-answer");
}
