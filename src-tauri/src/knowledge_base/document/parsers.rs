// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ?????????PDF / Word / PPT / Excel

use super::*;

/// 尝试通过外部 pdftotext（poppler-utils）提取文本
async fn try_pdftotext(file_path: &str) -> Result<String, ()> {
    let mut cmd = tokio::process::Command::new("pdftotext");
    cmd.args(["-layout", file_path, "-"]);
    hide_console_window(&mut cmd);
    match cmd.output().await {
        Ok(result) if result.status.success() => {
            let text = String::from_utf8_lossy(&result.stdout).to_string();
            if !text.trim().is_empty() {
                Ok(text)
            } else {
                Err(())
            }
        }
        _ => Err(()),
    }
}

/// 解析 PDF 文件
/// 外部 pdftotext（版式/表格精度更高）与内置 pdf-extract（纯 Rust）都跑一遍，取字符数明显更多的
/// 那份。单跑 pdftotext 不够：PATH 上的 `pdftotext.exe` 未必是 poppler——Windows 上常见的是随
/// Git for Windows 等工具分发的 xpdf 衍生版本，遇到内嵌 CJK 字体会静默丢字（命令正常返回、非空，
/// 但中文整段消失），不会触发任何错误，也就永远走不到下面的回退分支。
pub(super) async fn parse_pdf(file_path: &str) -> Result<String, KnowledgeBaseError> {
    let path_owned = file_path.to_string();
    let extract_result =
        tokio::task::spawn_blocking(move || pdf_extract::extract_text(&path_owned))
            .await
            .map_err(|e| KnowledgeBaseError::DocumentParseError(e.to_string()))?;

    let pdftotext_result = try_pdftotext(file_path).await.ok();

    match (pdftotext_result, extract_result) {
        (Some(pt), Ok(pe)) => {
            let pt_chars = pt.chars().filter(|c| !c.is_whitespace()).count();
            let pe_chars = pe.chars().filter(|c| !c.is_whitespace()).count();
            // pdf_extract 抽出的非空白字符明显更多（阈值 1.5x），说明 pdftotext 大概率丢字了
            if pe_chars > pt_chars * 3 / 2 {
                Ok(pe)
            } else {
                Ok(pt)
            }
        }
        (Some(pt), Err(_)) => Ok(pt),
        (None, Ok(pe)) => Ok(pe),
        (None, Err(e)) => Err(KnowledgeBaseError::DocumentParseError(format!(
            "PDF 解析失败: {e}"
        ))),
    }
}

// ============ Word / DOCX ============

/// 解析 Word 文档（.docx）
pub(super) async fn parse_word(file_path: &str) -> Result<String, KnowledgeBaseError> {
    let bytes = tokio::fs::read(file_path)
        .await
        .map_err(|e| KnowledgeBaseError::DocumentParseError(format!("读取 DOCX 失败: {}", e)))?;

    let cursor = std::io::Cursor::new(&bytes);
    let mut archive = zip::ZipArchive::new(cursor).map_err(|_| {
        KnowledgeBaseError::DocumentParseError(
            "无法解析 DOCX 文件（格式损坏或不是有效 ZIP）".into(),
        )
    })?;

    let file = archive.by_name("word/document.xml").map_err(|_| {
        KnowledgeBaseError::DocumentParseError(
            "DOCX 缺少 Word 正文内容（word/document.xml）".into(),
        )
    })?;
    let xml_content = read_zip_entry_lossy(file, "DOCX 正文 XML")?;

    Ok(extract_text_from_docx_xml(&xml_content))
}

/// 读取 Office ZIP 内的 XML。现实中少量 Office 文件会夹带非 UTF-8 字节；
/// 以替换字符保留可读取的正文，避免单个坏字节让整份文档无法导入。
fn read_zip_entry_lossy(
    mut file: zip::read::ZipFile<'_>,
    entry_description: &str,
) -> Result<String, KnowledgeBaseError> {
    use std::io::Read;

    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|e| {
        KnowledgeBaseError::DocumentParseError(format!("读取 {entry_description} 失败: {e}"))
    })?;

    match String::from_utf8(bytes) {
        Ok(xml) => Ok(xml),
        Err(error) => {
            let byte_count = error.as_bytes().len();
            log::warn!(
                "{entry_description} 含非 UTF-8 字节，已使用容错解码继续提取文本（{byte_count} 字节）"
            );
            Ok(String::from_utf8_lossy(error.as_bytes()).into_owned())
        }
    }
}

/// 从 DOCX XML 中提取纯文本，保留段落换行及表格结构（单元格用 Tab 分隔，行用换行）。
///
/// 用哨兵字符串标记结构边界，避免直接替换 `</w:p>` 为 `\n` 时位置错乱的问题。
/// 判断逻辑：行结束（TR）优先于单元格结束（TC）优先于段落结束（PP）。
fn extract_text_from_docx_xml(xml: &str) -> String {
    const CELL_END: &str = "\x02TC\x02";
    const ROW_END: &str = "\x02TR\x02";
    const PARA_END: &str = "\x02PP\x02";

    let xml = xml
        .replace("<w:br/>", "\n")
        .replace("<w:br />", "\n")
        .replace("</w:tc>", CELL_END)
        .replace("</w:tr>", ROW_END)
        .replace("</w:p>", PARA_END);

    let mut result = String::new();
    for chunk in xml.split("<w:t") {
        if let Some(end) = chunk.find("</w:t>") {
            if let Some(start) = chunk.find('>') {
                result.push_str(&chunk[start + 1..end]);
            }
            let after = &chunk[end..];
            // 行结束优先级最高；同一行内单元格结束 → 制表符；否则段落结束 → 换行。
            if after.contains(ROW_END) {
                result.push('\n');
            } else if after.contains(CELL_END) {
                result.push('\t');
            } else if after.contains(PARA_END) {
                result.push('\n');
            }
        }
    }
    result
}

// ============ PowerPoint / PPTX ============

/// 解析 PowerPoint 文档（.pptx）
pub(super) async fn parse_pptx(file_path: &str) -> Result<String, KnowledgeBaseError> {
    let bytes = tokio::fs::read(file_path)
        .await
        .map_err(|e| KnowledgeBaseError::DocumentParseError(e.to_string()))?;

    tokio::task::spawn_blocking(move || {
        let cursor = std::io::Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).map_err(|_| {
            KnowledgeBaseError::DocumentParseError(
                "无法解析 PPTX 文件（格式损坏或不是有效 ZIP）".into(),
            )
        })?;

        // 收集幻灯片文件名并按页码排序
        let mut slide_names: Vec<String> = (0..archive.len())
            .filter_map(|i| archive.by_index(i).ok().map(|f| f.name().to_string()))
            .filter(|n| n.starts_with("ppt/slides/slide") && n.ends_with(".xml"))
            .collect();
        slide_names.sort();
        if slide_names.is_empty() {
            return Err(KnowledgeBaseError::DocumentParseError(
                "PPTX 未找到可解析的幻灯片内容".into(),
            ));
        }

        let mut result = String::new();
        for (idx, name) in slide_names.iter().enumerate() {
            let file = archive.by_name(name).map_err(|e| {
                KnowledgeBaseError::DocumentParseError(format!("读取 PPTX 幻灯片内容失败: {e}"))
            })?;
            let xml = read_zip_entry_lossy(file, "PPTX 幻灯片 XML")?;
            result.push_str(&format!("--- 第 {} 页 ---\n", idx + 1));
            result.push_str(&extract_text_from_pptx_xml(&xml));
            result.push('\n');
        }
        Ok(result)
    })
    .await
    .map_err(|e| KnowledgeBaseError::DocumentParseError(e.to_string()))?
}

/// 从 PPTX 幻灯片 XML（DrawingML）中提取纯文本（保留段落换行）
fn extract_text_from_pptx_xml(xml: &str) -> String {
    const PARA_END: &str = "\x02PARA\x02";
    let xml = xml.replace("</a:p>", PARA_END);
    let mut result = String::new();
    for chunk in xml.split("<a:t") {
        if let Some(end) = chunk.find("</a:t>") {
            if let Some(start) = chunk.find('>') {
                result.push_str(&chunk[start + 1..end]);
            }
            if chunk[end..].contains(PARA_END) {
                result.push('\n');
            }
        }
    }
    result
}

// ============ Excel / XLSX / XLS / CSV ============

/// 解析 Excel 文件（.xlsx、.xls 用 calamine；.csv 直接读文本）
pub(super) async fn parse_excel(file_path: &str) -> Result<String, KnowledgeBaseError> {
    let ext = Path::new(file_path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");

    if ext.eq_ignore_ascii_case("csv") {
        return tokio::fs::read_to_string(file_path)
            .await
            .map_err(|e| KnowledgeBaseError::DocumentParseError(e.to_string()));
    }

    let path_owned = file_path.to_string();
    tokio::task::spawn_blocking(move || {
        use calamine::{open_workbook_auto, Reader};
        let mut workbook = open_workbook_auto(&path_owned)
            .map_err(|e| KnowledgeBaseError::DocumentParseError(format!("Excel 解析失败: {e}")))?;
        let sheet_names = workbook.sheet_names().to_vec();
        let mut result = String::new();
        for sheet_name in sheet_names {
            result.push_str(&format!("=== {} ===\n", sheet_name));
            if let Ok(range) = workbook.worksheet_range(&sheet_name) {
                for row in range.rows() {
                    let cells: Vec<String> = row.iter().map(|c| c.to_string()).collect();
                    result.push_str(&cells.join("\t"));
                    result.push('\n');
                }
            }
            result.push('\n');
        }
        Ok(result)
    })
    .await
    .map_err(|e| KnowledgeBaseError::DocumentParseError(e.to_string()))?
}

// ============ 通用工具 ============

/// 剥离 HTML 标签并解码常见实体，同时保留块级元素之间应有的空白。
///
/// 处理了 script/style 内容的移除、块级元素的换行，以及表格单元格的制表符。
pub(super) fn strip_html_tags(html: &str) -> String {
    let mut result = String::new();
    let mut in_tag = false;
    let mut tag_buf = String::new();
    let mut skip_content = false; // 表示当前处于 <script> 或 <style> 标签内部

    for c in html.chars() {
        match c {
            '<' => {
                in_tag = true;
                tag_buf.clear();
            }
            '>' if in_tag => {
                in_tag = false;
                let tag = tag_buf.trim().to_lowercase();
                let tag_name = tag.split_whitespace().next().unwrap_or("");
                let is_closing = tag_name.starts_with('/');
                let base = tag_name.trim_start_matches('/');

                if is_closing && (base == "script" || base == "style") {
                    skip_content = false;
                } else if !is_closing && (base == "script" || base == "style") {
                    skip_content = true;
                } else if !skip_content {
                    match base {
                        "br" => result.push('\n'),
                        "td" | "th" => result.push('\t'),
                        "p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "li" | "tr"
                        | "blockquote" | "pre" | "article" | "section" | "header" | "footer"
                        | "nav" | "main" => {
                            result.push('\n');
                        }
                        _ => {}
                    }
                }
                tag_buf.clear();
            }
            c if in_tag => tag_buf.push(c),
            c if !skip_content => result.push(c),
            _ => {}
        }
    }

    // 解码常见 HTML 实体（单次遍历完成，替换顺序经过安排以避免重复解码）
    result
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .replace("&#160;", " ")
}

/// 清理并规范化文本
pub(super) fn clean_text(text: &str) -> String {
    text.lines()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
        .split("\n\n\n")
        .collect::<Vec<_>>()
        .join("\n\n")
}
