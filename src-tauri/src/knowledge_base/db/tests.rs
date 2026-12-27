// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ?????????

use super::*;


/// 对一组分数运行真正的有界堆筛选逻辑（push_capped + drain_sorted_desc），
/// 按顺序返回结果对应的 chunk_id。
fn heap_top_k(scores: &[f32], top_k: usize) -> Vec<String> {
    let mut heap = std::collections::BinaryHeap::new();
    for (i, &score) in scores.iter().enumerate() {
        push_capped(
            &mut heap,
            ScoredChunk {
                score,
                chunk_id: i.to_string(),
                document_id: "d".to_string(),
                content: String::new(),
            },
            top_k,
        );
    }
    drain_sorted_desc(heap).into_iter().map(|s| s.chunk_id).collect()
}

/// 朴素对照实现：给每一项打分，降序排序，取前 top_k 个。
fn naive_top_k(scores: &[f32], top_k: usize) -> Vec<String> {
    let mut idx: Vec<usize> = (0..scores.len()).collect();
    idx.sort_by(|&a, &b| {
        scores[b].partial_cmp(&scores[a]).unwrap_or(std::cmp::Ordering::Equal)
    });
    idx.into_iter().take(top_k).map(|i| i.to_string()).collect()
}

#[test]
fn heap_matches_naive_full_sort() {
    // 确定性的伪随机分数；各不相同，保证排序结果没有歧义。
    let n = 1000usize;
    let scores: Vec<f32> = (0..n)
        .map(|i| {
            let x = ((i as u64).wrapping_mul(2654435761) % 1_000_003) as f32;
            x / 1_000_003.0
        })
        .collect();

    for &top_k in &[1usize, 5, 20, 100] {
        let heap_ids = heap_top_k(&scores, top_k);
        let naive_ids = naive_top_k(&scores, top_k);
        assert_eq!(heap_ids, naive_ids, "mismatch at top_k={}", top_k);
    }
}

#[test]
fn nan_scores_are_evicted_before_real_results() {
    // 三个正常结果加若干 NaN 候选项；top_k=3 时所有 NaN 都应被淘汰，
    // 只留下正常分数的结果，且顺序正确。
    let scores = vec![f32::NAN, 0.9, f32::NAN, 0.1, 0.5, f32::NAN];
    let ids = heap_top_k(&scores, 3);
    assert_eq!(ids, vec!["1".to_string(), "4".to_string(), "3".to_string()]);
    // 各索引对应关系：1 -> 0.9, 4 -> 0.5, 3 -> 0.1
}

#[test]
fn top_k_larger_than_input_returns_all_sorted() {
    let scores = vec![0.2f32, 0.8, 0.5];
    let ids = heap_top_k(&scores, 10);
    assert_eq!(ids, vec!["1".to_string(), "2".to_string(), "0".to_string()]);
}
