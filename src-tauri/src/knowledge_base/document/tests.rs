// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ????????????

use super::*;

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEST_FILE_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn write_office_zip(entries: &[(&str, &[u8])], extension: &str) -> PathBuf {
    let sequence = TEST_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "baiyu_knowledge_base_document_{}_{}_{}.{}",
        std::process::id(),
        sequence,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        extension
    ));
    let file = File::create(&path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    for (name, content) in entries {
        writer
            .start_file(*name, zip::write::FileOptions::default())
            .unwrap();
        writer.write_all(content).unwrap();
    }
    writer.finish().unwrap();
    path
}

#[tokio::test]
async fn parses_docx_with_non_utf8_xml_bytes() {
    let xml = b"<w:document><w:body><w:p><w:r><w:t>\xE5\x89\x8D\xFF\xE5\x90\x8E</w:t></w:r></w:p></w:body></w:document>";
    let path = write_office_zip(&[("word/document.xml", xml)], "docx");

    let result = parse_document(path.to_str().unwrap()).await;
    std::fs::remove_file(&path).unwrap();

    assert_eq!(result.unwrap(), "前�后");
}

#[tokio::test]
async fn parses_pptx_with_non_utf8_xml_bytes() {
    let xml = b"<p:sld><a:p><a:r><a:t>\xE5\x89\x8D\xFF\xE5\x90\x8E</a:t></a:r></a:p></p:sld>";
    let path = write_office_zip(&[("ppt/slides/slide1.xml", xml)], "pptx");

    let result = parse_document(path.to_str().unwrap()).await;
    std::fs::remove_file(&path).unwrap();

    assert!(result.unwrap().contains("前�后"));
}

#[tokio::test]
async fn reports_missing_docx_document_xml() {
    let path = write_office_zip(&[("word/styles.xml", b"<w:styles/>")], "docx");

    let result = parse_document(path.to_str().unwrap()).await;
    std::fs::remove_file(&path).unwrap();

    assert!(result
        .unwrap_err()
        .to_string()
        .contains("DOCX 缺少 Word 正文内容"));
}

#[tokio::test]
async fn reports_invalid_docx_zip() {
    let sequence = TEST_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "baiyu_knowledge_base_invalid_document_{}_{}.docx",
        std::process::id(),
        sequence
    ));
    std::fs::write(&path, b"not a zip archive").unwrap();

    let result = parse_document(path.to_str().unwrap()).await;
    std::fs::remove_file(&path).unwrap();

    assert!(result
        .unwrap_err()
        .to_string()
        .contains("无法解析 DOCX 文件（格式损坏或不是有效 ZIP）"));
}

#[tokio::test]
async fn reports_pptx_without_slides() {
    let path = write_office_zip(&[("ppt/presentation.xml", b"<p:presentation/>")], "pptx");

    let result = parse_document(path.to_str().unwrap()).await;
    std::fs::remove_file(&path).unwrap();

    assert!(result
        .unwrap_err()
        .to_string()
        .contains("PPTX 未找到可解析的幻灯片内容"));
}

#[tokio::test]
async fn reports_empty_extracted_office_text() {
    let xml = b"<w:document><w:body><w:p/></w:body></w:document>";
    let path = write_office_zip(&[("word/document.xml", xml)], "docx");

    let result = parse_document(path.to_str().unwrap()).await;
    std::fs::remove_file(&path).unwrap();

    assert!(result
        .unwrap_err()
        .to_string()
        .contains("未从文档中提取到可用于知识库的文本"));
}
