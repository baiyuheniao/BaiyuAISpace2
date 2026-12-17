// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::types::*;
use crate::util::hide_console_window;
use sha2::{Digest, Sha256};
use std::path::Path;

/// 支持的文档格式枚举
#[derive(Debug, Clone, Copy)]
pub enum DocumentFormat {
    Pdf,
    Word,
    Pptx,
    Excel,
    Markdown,
    Html,
    Txt,
}

#[allow(dead_code)]
impl DocumentFormat {
    /// 根据文件扩展名获取文档格式
    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_lowercase().as_str() {
            "pdf" => Some(DocumentFormat::Pdf),
            "docx" => Some(DocumentFormat::Word),
            "pptx" => Some(DocumentFormat::Pptx),
            "xlsx" | "xls" | "csv" => Some(DocumentFormat::Excel),
            "md" | "markdown" => Some(DocumentFormat::Markdown),
            "html" | "htm" => Some(DocumentFormat::Html),
            "txt" | "text" | "rs" | "js" | "ts" | "py" | "java" | "c" | "cpp" | "h" | "go" => {
                Some(DocumentFormat::Txt)
            }
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            DocumentFormat::Pdf => "pdf",
            DocumentFormat::Word => "docx",
            DocumentFormat::Pptx => "pptx",
            DocumentFormat::Excel => "xlsx",
            DocumentFormat::Markdown => "md",
            DocumentFormat::Html => "html",
            DocumentFormat::Txt => "txt",
        }
    }
}

/// 解析文档内容为纯文本
pub async fn parse_document(file_path: &str) -> Result<String, KnowledgeBaseError> {
    let path = Path::new(file_path);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    let format = DocumentFormat::from_extension(&ext).ok_or_else(|| {
        let hint = match ext.as_str() {
            "doc" => "不支持旧版 .doc 格式，请在 Word 中另存为 .docx 后重新导入".to_string(),
            "ppt" => "不支持旧版 .ppt 格式，请在 PowerPoint 中另存为 .pptx 后重新导入".to_string(),
            other => format!("不支持的格式: .{}", other),
        };
        KnowledgeBaseError::DocumentParseError(hint)
    })?;

    let content = match format {
        DocumentFormat::Pdf => parse_pdf(file_path).await?,
        DocumentFormat::Word => parse_word(file_path).await?,
        DocumentFormat::Pptx => parse_pptx(file_path).await?,
        DocumentFormat::Excel => parse_excel(file_path).await?,
        DocumentFormat::Html => {
            let raw = tokio::fs::read_to_string(file_path)
                .await
                .map_err(|e| KnowledgeBaseError::DocumentParseError(e.to_string()))?;
            strip_html_tags(&raw)
        }
        DocumentFormat::Markdown | DocumentFormat::Txt => tokio::fs::read_to_string(file_path)
            .await
            .map_err(|e| KnowledgeBaseError::DocumentParseError(e.to_string()))?,
    };

    let content = clean_text(&content);
    if content.is_empty() {
        return Err(KnowledgeBaseError::DocumentParseError(
            "未从文档中提取到可用于知识库的文本".into(),
        ));
    }

    Ok(content)
}

// ============ PDF ============

/// 计算文件哈希
pub async fn calculate_file_hash(file_path: &str) -> Result<String, KnowledgeBaseError> {
    let bytes = tokio::fs::read(file_path)
        .await
        .map_err(|e| KnowledgeBaseError::DocumentParseError(e.to_string()))?;

    let hash = Sha256::digest(&bytes);
    Ok(format!("{:x}", hash))
}

// ============ ??? ============
//
// - parsers: ?????????PDF / Word / PPT / Excel?
// - split: ??? token ??

mod parsers;
mod split;

use parsers::*;
pub use split::*;

#[cfg(test)]
mod tests;
