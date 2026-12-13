// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 主库的行为测试（放在独立文件里，避免跟着 mod.rs 一起膨胀）

use super::*;

fn test_db() -> Database {
    let db = Database {
        path: ":memory:".to_string(),
        conn: rusqlite::Connection::open_in_memory().expect("open in-memory db"),
        attachments_dir: std::env::temp_dir().join(format!("baiyu-attachments-test-{}", uuid::Uuid::new_v4())),
    };
    db.init().expect("init schema");
    db
}

fn session(id: &str) -> ChatSession {
    ChatSession {
        id: id.into(),
        title: "测试会话".into(),
        messages: vec![],
        created_at: 1,
        updated_at: 1,
        provider: "openai".into(),
        model: "test-model".into(),
        api_config_id: "cfg".into(),
        working_directory: None,
        file_access_mode: "none".into(),
    }
}

fn assistant(id: &str, timestamp: i64, content: &str, tool_calls: Option<serde_json::Value>) -> ChatMessage {
    ChatMessage {
        id: id.into(),
        role: "assistant".into(),
        content: content.into(),
        timestamp,
        error: None,
        images: vec![],
        videos: vec![],
        thinking: None,
        thinking_blocks: None,
        token_usage: None,
        tool_calls,
    }
}

fn sample_tool_calls() -> serde_json::Value {
    serde_json::json!([
        { "callId": "call_1", "toolName": "baiyu_file_search", "arguments": "{\"query\":\"x\"}",
          "status": "done", "result": "{\"display_type\":\"preview\",\"preview\":\"ok\"}", "contentOffset": 14 },
        { "callId": "call_2", "toolName": "baiyu_file_read", "arguments": "{}",
          "status": "error", "result": "{\"error\":\"boom\"}", "contentOffset": 14 }
    ])
}

#[test]
fn tool_calls_round_trip_through_save_and_get() {
    let db = test_db();
    db.save_session(&session("s1")).unwrap();
    db.save_message("s1", &assistant("m1", 10, "我先搜一下。找到了。", Some(sample_tool_calls()))).unwrap();

    let messages = db.get_messages("s1").unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].tool_calls, Some(sample_tool_calls()), "工具调用记录必须原样取回，包括 contentOffset");
}

#[test]
fn messages_without_tool_calls_read_back_as_none() {
    let db = test_db();
    db.save_session(&session("s1")).unwrap();
    db.save_message("s1", &assistant("plain", 10, "没有调用工具", None)).unwrap();
    db.save_message("s1", &assistant("empty", 20, "空数组", Some(serde_json::json!([])))).unwrap();
    db.save_message("s1", &assistant("null", 30, "null 值", Some(serde_json::Value::Null))).unwrap();

    for message in db.get_messages("s1").unwrap() {
        assert_eq!(message.tool_calls, None, "{} 不应落库任何工具调用记录", message.id);
    }
    let stored: i64 = db
        .conn
        .query_row("SELECT COUNT(*) FROM messages WHERE tool_calls IS NOT NULL", [], |row| row.get(0))
        .unwrap();
    assert_eq!(stored, 0, "空记录统一存 NULL，不写 \"[]\"");
}

#[test]
fn saving_a_message_again_updates_its_tool_calls() {
    let db = test_db();
    db.save_session(&session("s1")).unwrap();
    db.save_message("s1", &assistant("m1", 10, "草稿", None)).unwrap();
    db.save_message("s1", &assistant("m1", 10, "终稿", Some(sample_tool_calls()))).unwrap();

    let messages = db.get_messages("s1").unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].content, "终稿");
    assert_eq!(messages[0].tool_calls, Some(sample_tool_calls()));
}

#[test]
fn init_adds_tool_calls_column_to_a_legacy_messages_table() {
    // 模拟升级前的旧库：messages 表没有 tool_calls 列，里面已有历史消息。
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(
        r#"
        CREATE TABLE messages (
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL,
            role TEXT NOT NULL,
            content TEXT NOT NULL,
            timestamp INTEGER NOT NULL,
            error TEXT,
            token_usage TEXT
        );
        INSERT INTO messages (id, session_id, role, content, timestamp, error, token_usage)
        VALUES ('old', 's1', 'assistant', '升级前的回复', 5, '', NULL);
        "#,
    )
    .unwrap();
    let db = Database {
        path: ":memory:".to_string(),
        conn,
        attachments_dir: std::env::temp_dir().join(format!("baiyu-attachments-test-{}", uuid::Uuid::new_v4())),
    };

    db.init().expect("迁移旧库不应失败");
    db.init().expect("迁移必须可重复执行");

    let messages = db.get_messages("s1").unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].content, "升级前的回复");
    assert_eq!(messages[0].tool_calls, None);
}

// ---- 图片/视频附件落盘 ----

/// 某条消息附件目录下现有的文件名（排序后）。
fn attachment_files(db: &Database, message_id: &str) -> Vec<String> {
    let mut names: Vec<String> = match std::fs::read_dir(db.message_attachment_dir(message_id)) {
        Ok(entries) => entries.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect(),
        Err(_) => vec![],
    };
    names.sort();
    names
}

fn user_with_attachments(id: &str) -> ChatMessage {
    ChatMessage {
        id: id.into(),
        role: "user".into(),
        content: "看看这张图和这段视频".into(),
        timestamp: 1,
        error: None,
        images: vec![
            ImageAttachment { data: "iVBORw0KGgo=".into(), media_type: "image/png".into() },
            ImageAttachment { data: "/9j/4AAQ".into(), media_type: "image/jpeg".into() },
        ],
        videos: vec![VideoAttachment { data: "AAAAGGZ0eXA=".into(), media_type: "video/mp4".into() }],
        thinking: None,
        thinking_blocks: None,
        token_usage: None,
        tool_calls: None,
    }
}

#[test]
fn attachments_round_trip_as_files_and_not_as_base64_in_the_database() {
    let db = test_db();
    db.save_session(&session("s1")).unwrap();
    db.save_message("s1", &user_with_attachments("m1")).unwrap();

    let loaded = &db.get_messages("s1").unwrap()[0];
    assert_eq!(loaded.images.len(), 2);
    assert_eq!(loaded.images[0].data, "iVBORw0KGgo=");
    assert_eq!(loaded.images[0].media_type, "image/png");
    assert_eq!(loaded.images[1].media_type, "image/jpeg");
    assert_eq!(loaded.videos.len(), 1);
    assert_eq!(loaded.videos[0].data, "AAAAGGZ0eXA=");

    let manifest: String = db.conn.query_row("SELECT attachments FROM messages WHERE id = 'm1'", [], |r| r.get(0)).unwrap();
    assert!(!manifest.contains("iVBORw0KGgo"), "数据库里只能有文件清单，不能有 base64 内容");
    assert_eq!(attachment_files(&db, "m1").len(), 3, "两张图一段视频，各一个文件");
}

#[test]
fn messages_without_attachments_have_no_files_and_read_back_empty() {
    let db = test_db();
    db.save_session(&session("s1")).unwrap();
    db.save_message("s1", &assistant("m1", 1, "纯文字", None)).unwrap();

    let loaded = &db.get_messages("s1").unwrap()[0];
    assert!(loaded.images.is_empty() && loaded.videos.is_empty());
    assert!(!db.message_attachment_dir("m1").exists());
}

#[test]
fn resaving_a_message_without_attachments_keeps_the_existing_ones() {
    let db = test_db();
    db.save_session(&session("s1")).unwrap();
    db.save_message("s1", &user_with_attachments("m1")).unwrap();

    let mut resaved = user_with_attachments("m1");
    resaved.content = "改过的文字".into();
    resaved.images.clear();
    resaved.videos.clear();
    db.save_message("s1", &resaved).unwrap();

    let loaded = &db.get_messages("s1").unwrap()[0];
    assert_eq!(loaded.content, "改过的文字");
    assert_eq!(loaded.images.len(), 2, "没带附件的回写不能把已有附件清空");
    assert_eq!(loaded.videos.len(), 1);
}

#[test]
fn deleting_a_message_or_a_session_removes_its_attachment_files() {
    let db = test_db();
    db.save_session(&session("s1")).unwrap();
    db.save_message("s1", &user_with_attachments("m1")).unwrap();
    db.save_message("s1", &user_with_attachments("m2")).unwrap();

    db.delete_message("m1").unwrap();
    assert!(!db.message_attachment_dir("m1").exists());
    assert!(db.message_attachment_dir("m2").exists());

    db.delete_session("s1").unwrap();
    assert!(!db.message_attachment_dir("m2").exists(), "删除会话时它所有消息的附件也要清掉");
}

#[test]
fn a_missing_attachment_file_is_skipped_instead_of_failing_the_load() {
    let db = test_db();
    db.save_session(&session("s1")).unwrap();
    db.save_message("s1", &user_with_attachments("m1")).unwrap();
    let png = attachment_files(&db, "m1").into_iter().find(|f| f.starts_with("img0-") && f.ends_with(".png")).expect("png file");
    std::fs::remove_file(db.message_attachment_dir("m1").join(png)).unwrap();

    let loaded = &db.get_messages("s1").unwrap()[0];
    assert_eq!(loaded.images.len(), 1);
    assert_eq!(loaded.images[0].media_type, "image/jpeg");
    assert_eq!(loaded.videos.len(), 1);
}

#[test]
fn hostile_message_ids_cannot_escape_the_attachments_directory() {
    let db = test_db();
    let dir = db.message_attachment_dir("../../etc/passwd");
    assert!(dir.starts_with(&db.attachments_dir), "{}", dir.display());
    assert!(!dir.to_string_lossy().contains(".."));
}

#[test]
fn clear_all_removes_every_attachment_file() {
    let db = test_db();
    db.save_session(&session("s1")).unwrap();
    db.save_message("s1", &user_with_attachments("m1")).unwrap();
    db.clear_all().unwrap();
    assert!(!db.attachments_dir.exists());
}

#[test]
fn a_failed_replacement_keeps_the_previous_attachments_and_manifest() {
    let db = test_db();
    db.save_session(&session("s1")).unwrap();
    db.save_message("s1", &user_with_attachments("m1")).unwrap();
    let before = attachment_files(&db, "m1");

    // 新附件全部无法解码 => 没有任何东西可存，旧附件必须原样保留
    let mut broken = user_with_attachments("m1");
    broken.images = vec![ImageAttachment { data: "不是base64!!".into(), media_type: "image/png".into() }];
    broken.videos.clear();
    db.save_message("s1", &broken).unwrap();

    let loaded = &db.get_messages("s1").unwrap()[0];
    assert_eq!(loaded.images.len(), 2, "替换失败不能丢掉原有附件");
    assert_eq!(loaded.videos.len(), 1);
    assert_eq!(attachment_files(&db, "m1"), before);
}

#[test]
fn replacing_attachments_installs_the_new_set_and_prunes_the_old_files() {
    let db = test_db();
    db.save_session(&session("s1")).unwrap();
    db.save_message("s1", &user_with_attachments("m1")).unwrap();

    let mut replaced = user_with_attachments("m1");
    replaced.images = vec![ImageAttachment { data: "R0lGODlh".into(), media_type: "image/gif".into() }];
    replaced.videos.clear();
    db.save_message("s1", &replaced).unwrap();

    let loaded = &db.get_messages("s1").unwrap()[0];
    assert_eq!(loaded.images.len(), 1);
    assert_eq!(loaded.images[0].media_type, "image/gif");
    assert!(loaded.videos.is_empty());
    let files = attachment_files(&db, "m1");
    assert_eq!(files.len(), 1, "旧文件不能残留: {:?}", files);
    assert!(files[0].ends_with(".gif"));
}

#[test]
fn old_attachments_survive_until_the_new_manifest_is_committed() {
    let db = test_db();
    db.save_session(&session("s1")).unwrap();
    db.save_message("s1", &user_with_attachments("m1")).unwrap();

    // 模拟"新文件已写好，但数据库里的清单还没更新就退出/失败"：只做写文件这一步
    let mut replaced = user_with_attachments("m1");
    replaced.images = vec![ImageAttachment { data: "R0lGODlh".into(), media_type: "image/gif".into() }];
    replaced.videos.clear();
    let new_manifest = db.store_message_attachments(&replaced).unwrap();
    assert!(new_manifest.is_some());

    // 数据库仍是旧清单，旧文件一个都不能少，读出来还是原来的两张图和一段视频
    let loaded = &db.get_messages("s1").unwrap()[0];
    assert_eq!(loaded.images.len(), 2);
    assert_eq!(loaded.images[0].media_type, "image/png");
    assert_eq!(loaded.videos.len(), 1);

    // 之后正常保存一次：新清单落库，多余的文件（包括上面遗留的）被清掉
    db.save_message("s1", &replaced).unwrap();
    let loaded = &db.get_messages("s1").unwrap()[0];
    assert_eq!(loaded.images.len(), 1);
    assert_eq!(attachment_files(&db, "m1").len(), 1);
}

#[test]
fn session_list_skips_attachment_bytes_but_single_session_includes_them() {
    let db = test_db();
    db.save_session(&session("s1")).unwrap();
    db.save_message("s1", &user_with_attachments("m1")).unwrap();

    let listed = &db.get_sessions().unwrap()[0].messages[0];
    assert_eq!(listed.content, "看看这张图和这段视频", "列表照常带文字");
    assert!(listed.images.is_empty() && listed.videos.is_empty(), "列表不能把所有附件读成 base64");

    let full = db.get_session("s1").unwrap().expect("session exists");
    assert_eq!(full.messages[0].images.len(), 2);
    assert_eq!(full.messages[0].videos.len(), 1);
    assert!(db.get_session("missing").unwrap().is_none());
}

#[test]
fn thinking_and_blocks_round_trip_through_the_database() {
    let db = test_db();
    db.save_session(&session("s1")).unwrap();
    let mut message = assistant("m1", 10, "答案是 42", None);
    message.thinking = Some("先算一下".to_string());
    message.thinking_blocks = Some(vec![serde_json::json!({
        "type": "thinking", "thinking": "先算一下", "signature": "sig-abc"
    })]);
    db.save_message("s1", &message).expect("save");

    let messages = db.get_messages("s1").expect("read");
    assert_eq!(messages[0].thinking.as_deref(), Some("先算一下"));
    let blocks = messages[0].thinking_blocks.as_ref().expect("思考块必须入库并读回");
    assert_eq!(blocks[0]["signature"], "sig-abc", "签名必须原样存回来");
}

#[test]
fn empty_thinking_is_stored_as_null_not_as_an_empty_value() {
    let db = test_db();
    db.save_session(&session("s1")).unwrap();
    let mut message = assistant("m1", 10, "答案", None);
    message.thinking = Some(String::new());
    message.thinking_blocks = Some(vec![]);
    db.save_message("s1", &message).expect("save");

    let messages = db.get_messages("s1").expect("read");
    assert_eq!(messages[0].thinking, None);
    assert_eq!(messages[0].thinking_blocks, None);
}
