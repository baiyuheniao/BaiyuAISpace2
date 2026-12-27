// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::types::*;
use super::document::{parse_document, calculate_file_hash, split_text, estimate_tokens};
use super::embedding::generate_embeddings;
use super::db::{VectorStore, init_sqlite_tables};
use super::retrieval::Retriever;
use super::search_text::tokenize_for_fts;
use tauri::State;
use std::sync::Arc;

use uuid::Uuid;
use keyring::Entry;

pub struct KbState {
    pub vector_store: Arc<VectorStore>,
    pub db_path: String,
}

/// 初始化知识库相关数据表
pub fn init_knowledge_base(conn: &rusqlite::Connection) -> Result<(), rusqlite::Error> {
    init_sqlite_tables(conn)
}

// ============ ??? ============
//
// - knowledge_bases: ???????
// - documents: ??????? + ??????????????
// - search: ????

mod documents;
mod knowledge_bases;
mod search;

pub use documents::*;
pub use knowledge_bases::*;
pub use search::*;
