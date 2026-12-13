// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ?????????? + ???? token ??

/// 分隔符按"粗粒度 → 细粒度"优先级排列。
///
/// Markdown 标题行（`\n# ` 等）排在最前，使同一标题下的内容优先聚在同一个块里。
/// 标题分隔符保留在左侧块末尾（含 `\n# ` 字符），对语义影响极小。
/// 之后依次是段落、句子、逗号、空格，最后由 `hard_split_by_chars` 兜底。
const SPLIT_SEPARATORS: &[&str] = &[
    "\n# ", "\n## ", "\n### ", "\n#### ", "\n##### ", "\n\n", "\n", "。", "！", "？", "；", ". ",
    "! ", "? ", "; ", "，", ", ", " ",
];

/// 按字符数（而非字节数）统计长度。UI 上"分块大小"标注的单位是字符数
/// （见 KnowledgeBaseView.vue「分块大小（字符数）」），中文字符在 UTF-8
/// 下占 3 字节，如果直接用 `str::len()`（字节数）跟 chunk_size 比较，
/// 中文文本实际分出来的块会只有用户设置值的 1/3 左右。
fn char_count(s: &str) -> usize {
    s.chars().count()
}

/// 返回 `s` 末尾 `n` 个字符对应的切片（按字符数而非字节数截取）
fn tail_chars(s: &str, n: usize) -> &str {
    let total = char_count(s);
    if n == 0 || total == 0 {
        return "";
    }
    if n >= total {
        return s;
    }
    let skip = total - n;
    let byte_idx = s
        .char_indices()
        .nth(skip)
        .map(|(b, _)| b)
        .unwrap_or(s.len());
    &s[byte_idx..]
}

/// 在 `text` 中按 `sep` 切分，并把分隔符保留在前一段末尾
fn split_keep_separator<'a>(text: &'a str, sep: &str) -> Vec<&'a str> {
    let mut result = Vec::new();
    let mut last = 0usize;
    while let Some(pos) = text[last..].find(sep) {
        let end = last + pos + sep.len();
        result.push(&text[last..end]);
        last = end;
    }
    if last < text.len() {
        result.push(&text[last..]);
    }
    result
}

/// 递归分割：依次尝试用从粗到细的分隔符切分文本。
fn recursive_split(text: &str, chunk_size: usize, sep_index: usize) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    if char_count(text) <= chunk_size {
        return vec![text.to_string()];
    }
    if sep_index >= SPLIT_SEPARATORS.len() {
        return hard_split_by_chars(text, chunk_size);
    }

    let sep = SPLIT_SEPARATORS[sep_index];
    if !text.contains(sep) {
        return recursive_split(text, chunk_size, sep_index + 1);
    }

    let parts = split_keep_separator(text, sep);
    let mut result = Vec::new();
    let mut current = String::new();

    for part in parts {
        if char_count(part) > chunk_size {
            if !current.is_empty() {
                result.push(std::mem::take(&mut current));
            }
            result.extend(recursive_split(part, chunk_size, sep_index + 1));
            continue;
        }
        if char_count(&current) + char_count(part) > chunk_size && !current.is_empty() {
            result.push(std::mem::take(&mut current));
        }
        current.push_str(part);
    }
    if !current.is_empty() {
        result.push(current);
    }

    result
}

/// 硬字符切分（最后一道兜底）
fn hard_split_by_chars(text: &str, chunk_size: usize) -> Vec<String> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    if chars.is_empty() {
        return Vec::new();
    }

    let mut result = Vec::new();
    let mut start = 0usize;

    while start < chars.len() {
        let end = (start + chunk_size).min(chars.len());
        let start_byte = chars[start].0;
        let end_byte = chars.get(end).map(|&(b, _)| b).unwrap_or(text.len());
        result.push(text[start_byte..end_byte].to_string());
        start = end;
    }

    result
}

/// 在切好的块之间补上重叠
fn apply_overlap(chunks: Vec<String>, chunk_overlap: usize) -> Vec<String> {
    if chunk_overlap == 0 || chunks.len() <= 1 {
        return chunks;
    }

    let mut result = Vec::with_capacity(chunks.len());
    for (i, chunk) in chunks.iter().enumerate() {
        if i == 0 {
            result.push(chunk.clone());
        } else {
            let tail = tail_chars(&chunks[i - 1], chunk_overlap);
            result.push(format!("{}{}", tail, chunk));
        }
    }
    result
}

/// 文本分块
pub fn split_text(text: &str, chunk_size: usize, chunk_overlap: usize) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let chunk_size = chunk_size.max(1);

    let chunks = recursive_split(trimmed, chunk_size, 0);
    let result = apply_overlap(chunks, chunk_overlap);

    log::debug!(
        "split_text: {} 字符 -> {} 块 (chunk_size={}, chunk_overlap={})",
        char_count(trimmed),
        result.len(),
        chunk_size,
        chunk_overlap
    );

    result
}

/// 估算 token 数量（粗略近似）
pub fn estimate_tokens(text: &str) -> i32 {
    let char_count = text.chars().count();
    (char_count / 3) as i32
}
