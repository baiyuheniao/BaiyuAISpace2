// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//! 记忆系统的行为测试

use super::*;

async fn mock_server(response: Value) -> (String, Arc<Mutex<Vec<Value>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let captured = Arc::new(Mutex::new(vec![]));
    let output = captured.clone();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut data = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = socket.read(&mut buf).await.unwrap();
            if n == 0 {
                return;
            }
            data.extend_from_slice(&buf[..n]);
            if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                let header = String::from_utf8_lossy(&data[..end]);
                let len: usize = header
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        if k.eq_ignore_ascii_case("content-length") {
                            v.trim().parse().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap();
                if data.len() >= end + 4 + len {
                    output
                        .lock()
                        .unwrap()
                        .push(serde_json::from_slice(&data[end + 4..end + 4 + len]).unwrap());
                    break;
                }
            }
        }
        let body = response.to_string();
        let http=format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body);
        socket.write_all(http.as_bytes()).await.unwrap();
    });
    (url, captured)
}
fn configure(s: &MemoryState, settings: Settings) {
    s.db.lock()
        .unwrap()
        .execute(
            "INSERT OR REPLACE INTO memory_config VALUES(1,?1)",
            [serde_json::to_string(&settings).unwrap()],
        )
        .unwrap();
}
#[tokio::test]
async fn vector_request_contains_only_permitted_redacted_memory() {
    let (url, captured) = mock_server(
        json!({"data":[{"index":0,"embedding":[1.0,0.0]},{"index":1,"embedding":[1.0,0.0]}]}),
    )
    .await;
    let s = MemoryState::from_connection(Connection::open_in_memory().unwrap()).unwrap();
    let ctx = Context::agent("one", "a");
    s.capture(&ctx, "a", "喜欢咖啡\npassword=do-not-send")
        .unwrap();
    s.capture(&Context::agent("two", "b"), "b", "其他场景私有内容")
        .unwrap();
    configure(
        &s,
        Settings {
            embedding: Some(ModelConfig {
                provider: "local".into(),
                model: "test".into(),
                api_config_id: "test".into(),
                base_url: url,
            }),
            ..Settings::default()
        },
    );
    let hits = search_state(&s, &ctx, "饮品", false).await.unwrap();
    assert_eq!(hits.len(), 1);
    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let body = requests[0].to_string();
    assert!(!body.contains("do-not-send"));
    assert!(!body.contains("其他场景私有内容"));
    assert!(body.contains("喜欢咖啡"));
}
#[tokio::test]
async fn dreams_are_idle_only_scoped_unconfirmed_and_not_in_normal_search() {
    let (url,captured)=mock_server(json!({"choices":[{"message":{"content":"建议：确认行程，置信度 0.6，仅为待核实建议。"}}]})).await;
    let s = MemoryState::from_connection(Connection::open_in_memory().unwrap()).unwrap();
    let ctx = Context::agent("one", "a");
    s.capture(&ctx, "one", "安排明天行程").unwrap();
    configure(
        &s,
        Settings {
            dreaming: true,
            dream_model: Some(ModelConfig {
                provider: "local".into(),
                model: "test".into(),
                api_config_id: "test".into(),
                base_url: url,
            }),
            ..Settings::default()
        },
    );
    dream_state(&s).await.unwrap();
    assert!(captured.lock().unwrap().is_empty());
    s.last_activity.store(now() - 301000, Ordering::Relaxed);
    dream_state(&s).await.unwrap();
    let entries = s.entries().unwrap();
    let dream = entries.iter().find(|e| e.kind == "dream").unwrap();
    assert!(!dream.confirmed);
    assert_eq!(dream.owner, ctx.session);
    assert!(search_state(&s, &ctx, "建议", false)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(search_state(&s, &ctx, "建议", true).await.unwrap().len(), 1);
    assert!(search_state(&s, &Context::agent("two", "b"), "建议", true)
        .await
        .unwrap()
        .is_empty());
    dream_state(&s).await.unwrap();
    assert_eq!(captured.lock().unwrap().len(), 1);
}
#[test]
fn persistence_and_forgetting_remove_vector_and_derived_dream() {
    let path =
        std::env::temp_dir().join(format!("baiyu-memory-test-{}.sqlite", uuid::Uuid::new_v4()));
    let ctx = Context::agent("workspace", "agent");
    let id;
    {
        let s = MemoryState::open(&path).unwrap();
        s.capture(&ctx, "source", "安排下周会议").unwrap();
        id = s.entries().unwrap()[0].id.clone();
        s.put(Entry {
            id: "dream".into(),
            scope: "session".into(),
            owner: ctx.session.clone(),
            kind: "dream".into(),
            content: "会议建议".into(),
            source: id.clone(),
            updated_at: now(),
            confirmed: false,
        })
        .unwrap();
        s.db.lock()
            .unwrap()
            .execute(
                "INSERT INTO memory_vectors VALUES(?1,'model','安排下周会议','[1,0]')",
                [&id],
            )
            .unwrap();
    }
    {
        let s = MemoryState::open(&path).unwrap();
        assert_eq!(s.entries().unwrap().len(), 2);
        assert_eq!(s.forget(&[id]).unwrap(), 2);
        assert!(s.entries().unwrap().is_empty());
        let count: i64 =
            s.db.lock()
                .unwrap()
                .query_row("SELECT count(*) FROM memory_vectors", [], |r| r.get(0))
                .unwrap();
        assert_eq!(count, 0);
    }
    std::fs::remove_file(path).unwrap();
}
#[test]
fn scope_separates_agents_and_workspaces() {
    let a = Context::agent("one", "a");
    let b = Context::agent("two", "b");
    let e = Entry {
        id: "x".into(),
        scope: "workspace".into(),
        owner: a.workspace.clone(),
        kind: "note".into(),
        content: "偏好".into(),
        source: "a".into(),
        updated_at: now(),
        confirmed: false,
    };
    assert!(a.permits(&e));
    assert!(!b.permits(&e));
    assert!(a.owner("../../").is_err());
}
#[test]
fn forgotten_capture_cannot_return_and_audit_has_no_content() {
    let s = MemoryState::from_connection(Connection::open_in_memory().unwrap()).unwrap();
    let c = Context::agent("w", "a");
    s.capture(&c, "msg", "偏好短回答\nAPI_KEY=example-secret")
        .unwrap();
    let rows = s.entries().unwrap();
    assert!(!rows[0].content.contains("example-secret"));
    s.forget(&[rows[0].id.clone()]).unwrap();
    s.capture(&c, "msg", "偏好短回答").unwrap();
    assert!(s.entries().unwrap().is_empty());
    let db = s.db.lock().unwrap();
    let columns: i64 = db
        .query_row(
            "SELECT count(*) FROM pragma_table_info('memory_audit') WHERE name='content'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(columns, 0);
}
#[test]
fn keyword_retrieval_supports_chinese_and_vectors_reject_wrong_dimensions() {
    let mut e = Entry {
        id: "x".into(),
        scope: "user".into(),
        owner: "global".into(),
        kind: "note".into(),
        content: "用户喜欢简洁的中文回答".into(),
        source: "test".into(),
        updated_at: now(),
        confirmed: true,
    };
    let a = e.clone();
    e.content = "明天去公园散步".into();
    let scores = bm25("中文回答", &[a, e]);
    assert!(scores[0] > scores[1]);
    assert_eq!(cosine(&[1.0], &[1.0, 2.0]), 0.0);
    assert_eq!(estimate_tokens("中文abcd"), 3);
}
