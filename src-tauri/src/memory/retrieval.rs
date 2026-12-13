// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//! 检索：中文分词 + BM25 + 向量余弦

use super::*;

fn terms(s: &str) -> Vec<String> {
    static CUT: once_cell::sync::Lazy<jieba_rs::Jieba> =
        once_cell::sync::Lazy::new(jieba_rs::Jieba::new);
    CUT.cut(&s.to_lowercase(), false)
        .into_iter()
        .filter(|s| s.chars().any(char::is_alphanumeric))
        .map(str::to_string)
        .collect()
}
pub(super) fn bm25(query: &str, entries: &[Entry]) -> Vec<f64> {
    let docs: Vec<Vec<String>> = entries.iter().map(|e| terms(&e.content)).collect();
    let avg = (docs.iter().map(Vec::len).sum::<usize>() as f64 / docs.len().max(1) as f64).max(1.0);
    let mut q = terms(query);
    q.sort();
    q.dedup();
    docs.iter()
        .map(|doc| {
            q.iter()
                .map(|term| {
                    let tf = doc.iter().filter(|t| *t == term).count() as f64;
                    let df = docs.iter().filter(|d| d.contains(term)).count() as f64;
                    let idf = (1.0 + (docs.len() as f64 - df + 0.5) / (df + 0.5)).ln();
                    idf * tf * 2.2 / (tf + 1.2 * (0.25 + 0.75 * doc.len() as f64 / avg))
                })
                .sum()
        })
        .collect()
}
pub(super) fn cosine(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() || a.iter().chain(b).any(|x| !x.is_finite()) {
        return 0.0;
    }
    let dot: f64 = a.iter().zip(b).map(|(x, y)| *x as f64 * *y as f64).sum();
    let norm = a.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt()
        * b.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
    if norm > 0.0 {
        dot / norm
    } else {
        0.0
    }
}

pub async fn search(
    app: &AppHandle,
    ctx: &Context,
    query: &str,
    include_dreams: bool,
) -> Result<Vec<Hit>, String> {
    let state = app.state::<MemoryState>();
    search_state(&state, ctx, query, include_dreams).await
}

pub(super) async fn search_state(
    state: &MemoryState,
    ctx: &Context,
    query: &str,
    include_dreams: bool,
) -> Result<Vec<Hit>, String> {
    let settings = state.settings();
    if !settings.enabled {
        return Ok(vec![]);
    }
    let entries: Vec<_> = state
        .entries()?
        .into_iter()
        .filter(|e| ctx.permits(e) && (include_dreams || e.kind != "dream"))
        .collect();
    let query = cap(&redact(query), 2000);
    let mut scores = bm25(&query, &entries);
    // 向量配置是显式选择的；不配置或调用失败仍可使用本地中文 BM25。
    if let Some(config) = settings
        .embedding
        .filter(|_| !entries.is_empty() && !query.trim().is_empty())
    {
        let signature = serde_json::to_string(&config).map_err(err)?;
        let cached: HashMap<String, Vec<f32>> = {
            let db = state.db.lock().map_err(err)?;
            let mut stmt = db.prepare("SELECT v.id,v.vector FROM memory_vectors v JOIN memory_entries e ON e.id=v.id WHERE v.signature=?1 AND v.content=e.content").map_err(err)?;
            let rows = stmt
                .query_map([&signature], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(err)?;
            rows.filter_map(Result::ok)
                .filter_map(|(id, v)| serde_json::from_str(&v).ok().map(|v| (id, v)))
                .collect()
        };
        let missing: Vec<_> = entries
            .iter()
            .filter(|e| !cached.contains_key(&e.id))
            .take(32)
            .collect();
        let texts = std::iter::once(query.clone())
            .chain(missing.iter().map(|e| e.content.clone()))
            .collect();
        let key =
            llm::get_api_key_for_config(&config.provider, &format!("emb_{}", config.api_config_id))
                .map_err(err);
        if let Ok(key) = key {
            let result = crate::knowledge_base::embedding::generate_embeddings(
                texts,
                &config.provider,
                &key,
                &config.model,
                &config.base_url,
            )
            .await;
            if let Ok(vectors) = result {
                if vectors.len() == missing.len() + 1 {
                    let mut available = cached;
                    {
                        let db = state.db.lock().map_err(err)?;
                        for (e, v) in missing.iter().zip(vectors.iter().skip(1)) {
                            // 请求期间可能被用户遗忘或修改；只缓存仍一致的记录。
                            db.execute("INSERT OR REPLACE INTO memory_vectors SELECT id,?2,content,?3 FROM memory_entries WHERE id=?1 AND content=?4", params![e.id,signature,serde_json::to_string(v).map_err(err)?,e.content]).map_err(err)?;
                            available.insert(e.id.clone(), v.clone());
                        }
                    }
                    for (i, e) in entries.iter().enumerate() {
                        if let Some(v) = available.get(&e.id) {
                            let similarity = cosine(&vectors[0], v);
                            if similarity > 0.35 {
                                scores[i] += similarity * 2.0;
                            }
                        }
                    }
                }
            } else {
                log::warn!("记忆向量检索暂不可用，已回退本地关键词检索");
            }
        }
    }
    // 异步检索结束后重读，避免注入已被遗忘的内容。
    let current = state.entries()?;
    let mut hits: Vec<_> = entries
        .into_iter()
        .zip(scores)
        .filter(|(e, s)| {
            (*s > 0.0 || query.trim().is_empty())
                && current
                    .iter()
                    .any(|c| c.id == e.id && c.content == e.content)
        })
        .map(|(entry, score)| {
            let age = (now() - entry.updated_at).max(0) as f64 / 86400000.0;
            Hit {
                stale: age > settings.stale_days as f64,
                entry,
                score: score * (1.0 + 0.15 / (1.0 + age)),
            }
        })
        .collect();
    hits.sort_by(|a, b| b.score.total_cmp(&a.score));
    hits.truncate(12);
    Ok(hits)
}
