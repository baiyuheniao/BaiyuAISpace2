// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ?????????? top-k?

use super::*;

impl VectorStore {
    /// 在知识库的全部向量上做精确余弦相似度检索（不会有任何文档被预先排除在候选之外）。
    ///
    /// 包了一层 `spawn_blocking`，避免阻塞式的 SQLite I/O 卡住异步执行器。内存占用
    /// 通过固定大小的最小堆流式处理每一行，而不是把所有打分结果都物化进一个 Vec，
    /// 把峰值内存限制在 O(top_k) —— 不再随知识库规模增长而增长。
    pub async fn search(
        &self,
        kb_id: &str,
        query_vector: Vec<f32>,
        top_k: i32,
    ) -> Result<Vec<(String, String, String, f32)>, KnowledgeBaseError> {
        let db_path = self.db_path.clone();
        let kb_id = kb_id.to_string();

        tokio::task::spawn_blocking(move || {
            // top_k 非正数意味着"不需要任何结果"。
            if top_k <= 0 {
                return Ok(Vec::new());
            }
            let top_k = top_k as usize;

            let main_db_path = std::path::Path::new(&db_path)
                .parent()
                .map(|p| p.join("app.db"))
                .ok_or_else(|| KnowledgeBaseError::DatabaseError("Invalid db path".to_string()))?;

            let conn = rusqlite::Connection::open(&main_db_path)
                .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

            let mut stmt = conn
                .prepare(
                    r#"
                    SELECT v.chunk_id, v.document_id, c.content, v.vector
                    FROM vectors v
                    JOIN chunks c ON v.chunk_id = c.id
                    WHERE v.kb_id = ?1
                    "#,
                )
                .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

            // `query_map` 是惰性游标 —— 每次只取到一行，不会把所有行都物化进内存。
            // 我们对每一行算出分数后只在最小堆里保留当前的 top_k，因此峰值内存维持在 O(top_k)。
            let rows = stmt
                .query_map([&kb_id], |row| {
                    let chunk_id: String = row.get(0)?;
                    let document_id: String = row.get(1)?;
                    let content: String = row.get(2)?;
                    let vector_bytes: Vec<u8> = row.get(3)?;
                    Ok((chunk_id, document_id, content, vector_bytes))
                })
                .map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;

            // 保存当前最好的 top_k 个结果的最小堆。`Reverse` 让 BinaryHeap（本身是
            // 最大堆）表现得像最小堆，最小的分数会在堆顶，一旦超过 top_k 就淘汰它。
            let mut heap: std::collections::BinaryHeap<std::cmp::Reverse<ScoredChunk>> =
                std::collections::BinaryHeap::with_capacity(top_k + 1);

            let mut scanned: u64 = 0;
            for row in rows {
                let (chunk_id, document_id, content, vector_bytes) =
                    row.map_err(|e| KnowledgeBaseError::DatabaseError(e.to_string()))?;
                scanned += 1;

                let vector = bytes_to_vector(&vector_bytes);
                let score = cosine_similarity(&query_vector, &vector);
                // `vector`（每行里占用内存最大的分配）在此处被释放。

                push_capped(
                    &mut heap,
                    ScoredChunk { score, chunk_id, document_id, content },
                    top_k,
                );
            }

            if scanned > Self::LARGE_KB_SCAN_HINT {
                log::info!(
                    "[KB] Exact full scan over {} vectors in '{}' (complete, no exclusion). \
                     Consider an ANN index if query latency becomes noticeable at this scale.",
                    scanned, kb_id
                );
            }

            let results: Vec<(String, String, String, f32)> = drain_sorted_desc(heap)
                .into_iter()
                .map(|s| (s.chunk_id, s.document_id, s.content, s.score))
                .collect();

            log::info!(
                "Vector search for {} scanned {} vectors, returned {} results",
                kb_id,
                scanned,
                results.len()
            );
            Ok(results)
        })
        .await
        .map_err(|e| KnowledgeBaseError::DatabaseError(format!("spawn_blocking failed: {}", e)))?
    }
}

/// 向量检索过程中，top-k 最小堆里保存的一个打分候选项。
/// 排序只依据 `score`；NaN 分数（来自格式异常的 embedding）会被视为最小值，
/// 因此总是最先被淘汰，不会挤占正常结果的位置。
pub(super) struct ScoredChunk {
    pub(super) score: f32,
    pub(super) chunk_id: String,
    pub(super) document_id: String,
    pub(super) content: String,
}

impl PartialEq for ScoredChunk {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}
impl Eq for ScoredChunk {}
impl PartialOrd for ScoredChunk {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for ScoredChunk {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        // 把 NaN 严格当作最小值处理，这样 NaN 候选项总会先于任何有效打分的候选项
        // 被淘汰，绝不会顶替掉一个真实的结果。
        match self.score.partial_cmp(&other.score) {
            Some(ord) => ord,
            None => match (self.score.is_nan(), other.score.is_nan()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                (false, false) => Ordering::Equal, // 对有限的 f32 而言这个分支不可能走到
            },
        }
    }
}

/// 把一个候选项推入有界的 top-k 最小堆，一旦堆的大小超过 `top_k` 就淘汰当前最低分的那个。
/// 使峰值内存维持在 O(top_k)。
pub(super) fn push_capped(
    heap: &mut std::collections::BinaryHeap<std::cmp::Reverse<ScoredChunk>>,
    item: ScoredChunk,
    top_k: usize,
) {
    heap.push(std::cmp::Reverse(item));
    if heap.len() > top_k {
        heap.pop();
    }
}

/// 把 top-k 最小堆导出为一个按分数降序排列（最好的排在最前）的 Vec。
pub(super) fn drain_sorted_desc(
    heap: std::collections::BinaryHeap<std::cmp::Reverse<ScoredChunk>>,
) -> Vec<ScoredChunk> {
    let mut scored: Vec<ScoredChunk> = heap.into_iter().map(|r| r.0).collect();
    scored.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    scored
}

/// 把向量（f32 数组）转换为字节序列
pub(super) fn vector_to_bytes(vector: &[f32]) -> Vec<u8> {
    vector
        .iter()
        .flat_map(|&f| f.to_le_bytes())
        .collect()
}

/// 把字节序列转换回向量（f32 数组）
pub(super) fn bytes_to_vector(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|chunk| {
            let mut arr = [0u8; 4];
            arr.copy_from_slice(chunk);
            f32::from_le_bytes(arr)
        })
        .collect()
}

/// 计算两个向量之间的余弦相似度
pub(super) fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() {
        return 0.0;
    }

    let dot_product: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
    let norm_a: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let norm_b: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();

    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }

    dot_product / (norm_a * norm_b)
}
