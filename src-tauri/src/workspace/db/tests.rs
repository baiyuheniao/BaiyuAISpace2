// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 建表与读写的行为测试

use super::*;


fn setup() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    init_workspace_tables(&conn).unwrap();
    conn
}

fn sample_agent(workspace_id: &str, role: AgentRole, name: &str) -> WorkspaceAgent {
    WorkspaceAgent {
        id: uuid::Uuid::new_v4().to_string(),
        workspace_id: workspace_id.to_string(),
        name: name.to_string(),
        role,
        provider: "openai".to_string(),
        model: "gpt-4o".to_string(),
        base_url: String::new(),
        api_config_id: "cfg-1".to_string(),
        system_prompt: "be helpful".to_string(),
        mcp_server_ids: vec!["mcp-1".to_string()],
        knowledge_base_ids: vec![],
        active_skill_ids: vec![],
        status: AgentStatus::Idle,
        file_access_mode: "read".to_string(),
        private_working_directory: None,
        isolation_mode: "shared".to_string(),
        rag_top_k: 5,
        rag_retrieval_mode: "hybrid".to_string(),
        rag_reranker_config_id: None,
        rag_reranker_base_url: None,
        rag_reranker_model: None,
        rag_rerank_top_n: None,
        scratchpad: String::new(),
        require_tool_approval: true,
        enable_thinking: false,
        include_thinking_history: false,
        // 刻意用非默认值，任何列错位/漏写都会让往返断言直接失败
        max_tool_rounds: 12,
        history_limit: 25,
        max_tokens: Some(4096),
        tool_whitelist: vec!["write_file".to_string()],
        deleted_at: None,
        created_at: 1000,
        updated_at: 1000,
    }
}

#[test]
fn workspace_round_trips_through_insert_get_list() {
    let conn = setup();
    let ws = Workspace {
        id: "ws-1".to_string(),
        name: "Test WS".to_string(),
        description: "desc".to_string(),
        max_agents: 3,
        working_directory: None,
        created_at: 100,
        updated_at: 100,
    };
    insert_workspace(&conn, &ws).unwrap();

    let fetched = get_workspace(&conn, "ws-1").unwrap().expect("workspace should exist");
    assert_eq!(fetched.name, "Test WS");
    assert_eq!(fetched.max_agents, 3);

    let all = list_workspaces(&conn).unwrap();
    assert_eq!(all.len(), 1);

    assert!(get_workspace(&conn, "missing").unwrap().is_none());
}

#[test]
fn agent_round_trip_preserves_role_and_json_id_lists() {
    let conn = setup();
    insert_workspace(
        &conn,
        &Workspace { id: "ws-1".into(), name: "WS".into(), description: "".into(), max_agents: 5, working_directory: None, created_at: 0, updated_at: 0 },
    )
    .unwrap();

    let agent = sample_agent("ws-1", AgentRole::Main, "Main");
    insert_agent(&conn, &agent).unwrap();

    let fetched = get_agent(&conn, &agent.id).unwrap().expect("agent should exist");
    assert_eq!(fetched.role, AgentRole::Main);
    assert_eq!(fetched.mcp_server_ids, vec!["mcp-1".to_string()]);
    assert_eq!(fetched.status, AgentStatus::Idle);
    assert_eq!(fetched.system_prompt, "be helpful");
}

#[test]
fn count_agents_tracks_inserts_for_the_max_agents_safety_cap() {
    let conn = setup();
    insert_workspace(
        &conn,
        &Workspace { id: "ws-1".into(), name: "WS".into(), description: "".into(), max_agents: 2, working_directory: None, created_at: 0, updated_at: 0 },
    )
    .unwrap();

    assert_eq!(count_agents(&conn, "ws-1").unwrap(), 0);
    insert_agent(&conn, &sample_agent("ws-1", AgentRole::Main, "A")).unwrap();
    insert_agent(&conn, &sample_agent("ws-1", AgentRole::Sub, "B")).unwrap();
    assert_eq!(count_agents(&conn, "ws-1").unwrap(), 2);
}

#[test]
fn update_agent_status_persists_new_status() {
    let conn = setup();
    insert_workspace(
        &conn,
        &Workspace { id: "ws-1".into(), name: "WS".into(), description: "".into(), max_agents: 5, working_directory: None, created_at: 0, updated_at: 0 },
    )
    .unwrap();
    let agent = sample_agent("ws-1", AgentRole::Sub, "A");
    insert_agent(&conn, &agent).unwrap();

    update_agent_status(&conn, &agent.id, AgentStatus::Running).unwrap();
    let fetched = get_agent(&conn, &agent.id).unwrap().unwrap();
    assert_eq!(fetched.status, AgentStatus::Running);
}

#[test]
fn list_recent_messages_for_agent_includes_direct_broadcast_and_own_sent_messages() {
    let conn = setup();
    insert_workspace(
        &conn,
        &Workspace { id: "ws-1".into(), name: "WS".into(), description: "".into(), max_agents: 5, working_directory: None, created_at: 0, updated_at: 0 },
    )
    .unwrap();
    let msgs = [
        ("user", "agent-a", "hello A"),
        ("agent-a", "user", "hi back"),
        ("agent-b", "all", "broadcast to everyone"),
        ("agent-b", "agent-c", "not relevant to A"),
    ];
    for (i, (from, to, content)) in msgs.iter().enumerate() {
        insert_message(
            &conn,
            &WorkspaceMessage {
                id: format!("m{}", i),
                workspace_id: "ws-1".to_string(),
                from_agent_id: from.to_string(),
                to_agent_id: to.to_string(),
                content: content.to_string(),
                created_at: i as i64,
                images: vec![],
                thinking: None,
                thinking_blocks: None,
            },
        )
        .unwrap();
    }

    let relevant = list_recent_messages_for_agent(&conn, "ws-1", "agent-a", 10).unwrap();
    let contents: Vec<_> = relevant.iter().map(|m| m.content.as_str()).collect();
    assert_eq!(contents, vec!["hello A", "hi back", "broadcast to everyone"]);
}

#[test]
fn delete_workspace_removes_agents_messages_and_logs_without_relying_on_fk_cascade() {
    let conn = setup();
    insert_workspace(
        &conn,
        &Workspace { id: "ws-1".into(), name: "WS".into(), description: "".into(), max_agents: 5, working_directory: None, created_at: 0, updated_at: 0 },
    )
    .unwrap();
    let agent = sample_agent("ws-1", AgentRole::Main, "A");
    insert_agent(&conn, &agent).unwrap();
    insert_message(
        &conn,
        &WorkspaceMessage { id: "m1".into(), workspace_id: "ws-1".into(), from_agent_id: "user".into(), to_agent_id: agent.id.clone(), content: "hi".into(), created_at: 0, images: vec![], thinking: None, thinking_blocks: None },
    )
    .unwrap();
    insert_log(
        &conn,
        &WorkspaceLogEntry { id: "l1".into(), workspace_id: "ws-1".into(), agent_id: Some(agent.id.clone()), kind: "agent_created".into(), content: "created".into(), created_at: 0 },
    )
    .unwrap();

    delete_workspace(&conn, "ws-1").unwrap();

    assert!(get_workspace(&conn, "ws-1").unwrap().is_none());
    assert!(list_agents(&conn, "ws-1").unwrap().is_empty());
    assert!(list_messages(&conn, "ws-1", 10).unwrap().is_empty());
    assert!(list_logs(&conn, "ws-1", 10).unwrap().is_empty());
}

#[test]
fn deleted_agent_is_excluded_from_list_and_count_but_still_resolvable_by_id() {
    let conn = setup();
    insert_workspace(
        &conn,
        &Workspace { id: "ws-1".into(), name: "WS".into(), description: "".into(), max_agents: 5, working_directory: None, created_at: 0, updated_at: 0 },
    )
    .unwrap();
    let agent = sample_agent("ws-1", AgentRole::Sub, "A");
    insert_agent(&conn, &agent).unwrap();
    assert_eq!(count_agents(&conn, "ws-1").unwrap(), 1);

    delete_agent(&conn, &agent.id).unwrap();

    assert_eq!(count_agents(&conn, "ws-1").unwrap(), 0);
    assert!(list_agents(&conn, "ws-1").unwrap().is_empty());
    // 仍然能按 id 查到——历史消息/日志需要这个名字。
    let fetched = get_agent(&conn, &agent.id).unwrap().expect("soft-deleted agent should still be gettable by id");
    assert!(fetched.deleted_at.is_some());
    assert_eq!(fetched.name, "A");
}

#[test]
fn update_agent_persists_edits_without_touching_status() {
    let conn = setup();
    insert_workspace(
        &conn,
        &Workspace { id: "ws-1".into(), name: "WS".into(), description: "".into(), max_agents: 5, working_directory: None, created_at: 0, updated_at: 0 },
    )
    .unwrap();
    let agent = sample_agent("ws-1", AgentRole::Sub, "A");
    insert_agent(&conn, &agent).unwrap();
    update_agent_status(&conn, &agent.id, AgentStatus::Running).unwrap();

    update_agent(
        &conn,
        &UpdateAgentRequest {
            id: agent.id.clone(),
            name: "A-renamed".to_string(),
            provider: "deepseek".to_string(),
            model: "deepseek-v4".to_string(),
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_config_id: "cfg-2".to_string(),
            system_prompt: "be terse".to_string(),
            mcp_server_ids: vec![],
            knowledge_base_ids: vec!["kb-1".to_string()],
            active_skill_ids: vec![],
            rag_top_k: 8,
            rag_retrieval_mode: "vector".to_string(),
            rag_reranker_config_id: Some("rerank-cfg-1".to_string()),
            rag_reranker_base_url: Some("https://api.cohere.com".to_string()),
            rag_reranker_model: Some("rerank-multilingual-v3.0".to_string()),
            rag_rerank_top_n: Some(3),
            require_tool_approval: false,
            enable_thinking: true,
            include_thinking_history: true,
            max_tool_rounds: 33,
            history_limit: 60,
            max_tokens: Some(9000),
            tool_whitelist: vec!["exec_cmd".to_string()],
            file_access_mode: None,
            isolation_mode: None,
        },
    )
    .unwrap();

    let fetched = get_agent(&conn, &agent.id).unwrap().unwrap();
    assert_eq!(fetched.name, "A-renamed");
    assert_eq!(fetched.max_tool_rounds, 33);
    assert_eq!(fetched.history_limit, 60);
    assert_eq!(fetched.max_tokens, Some(9000));
    assert_eq!(fetched.tool_whitelist, vec!["exec_cmd".to_string()]);
    assert_eq!(fetched.provider, "deepseek");
    assert_eq!(fetched.rag_top_k, 8);
    assert_eq!(fetched.rag_retrieval_mode, "vector");
    assert_eq!(fetched.knowledge_base_ids, vec!["kb-1".to_string()]);
    assert_eq!(fetched.rag_reranker_config_id, Some("rerank-cfg-1".to_string()));
    assert_eq!(fetched.rag_rerank_top_n, Some(3));
    assert!(!fetched.require_tool_approval);
    assert!(fetched.enable_thinking);
    // 编辑不会改动状态——运行中的循环重新加载的是配置，不是状态。
    assert_eq!(fetched.status, AgentStatus::Running);

    assert!(matches!(
        update_agent(
            &conn,
            &UpdateAgentRequest {
                id: "missing".to_string(),
                name: "x".to_string(),
                provider: "x".to_string(),
                model: "x".to_string(),
                base_url: "".to_string(),
                api_config_id: "".to_string(),
                system_prompt: "".to_string(),
                mcp_server_ids: vec![],
                knowledge_base_ids: vec![],
                active_skill_ids: vec![],
                rag_top_k: 5,
                rag_retrieval_mode: "hybrid".to_string(),
                rag_reranker_config_id: None,
                rag_reranker_base_url: None,
                rag_reranker_model: None,
                rag_rerank_top_n: None,
                require_tool_approval: true,
                enable_thinking: false,
        include_thinking_history: false,
                max_tool_rounds: 20,
                history_limit: 40,
                max_tokens: None,
                tool_whitelist: vec![],
                file_access_mode: None,
                isolation_mode: None,
            },
        ),
        Err(WorkspaceError::AgentNotFound(_))
    ));
}

#[test]
fn agent_message_thinking_round_trips_and_switch_persists() {
    let conn = setup();
    insert_workspace(
        &conn,
        &Workspace { id: "ws-1".into(), name: "WS".into(), description: "".into(), max_agents: 5, working_directory: None, created_at: 0, updated_at: 0 },
    )
    .unwrap();
    // 开关落库：老行的默认值是 0（关），新写的能读到 true
    let mut agent = sample_agent("ws-1", AgentRole::Sub, "A");
    assert!(!agent.include_thinking_history, "默认关闭");
    agent.include_thinking_history = true;
    insert_agent(&conn, &agent).unwrap();
    let fetched = get_agent(&conn, &agent.id).unwrap().unwrap();
    assert!(fetched.include_thinking_history, "每个 Agent 的开关得存住");

    // Agent 消息上的思考（文本 + Anthropic 原始块）可溯回：唤醒时
    // build_chat_history 靠它把上一轮的推理带回模型
    let mut message = WorkspaceMessage {
        id: "m1".into(),
        workspace_id: "ws-1".into(),
        from_agent_id: agent.id.clone(),
        to_agent_id: "user".into(),
        content: "回复".into(),
        images: vec![],
        thinking: Some("先想一下".into()),
        thinking_blocks: Some(vec![serde_json::json!({"type": "thinking", "thinking": "先想一下", "signature": "sig-x"})]),
        created_at: 1,
    };
    insert_message(&conn, &message).unwrap();

    let listed = list_recent_messages_for_agent(&conn, "ws-1", &agent.id, 10).unwrap();
    let stored = listed.iter().find(|m| m.id == "m1").expect("消息应该能列出来");
    assert_eq!(stored.thinking.as_deref(), Some("先想一下"));
    let blocks = stored.thinking_blocks.as_ref().expect("思考块必须入库");
    assert_eq!(blocks[0]["signature"], "sig-x", "签名要原样存回来");

    // 空思考不入库成空数组——否则回放时会以为“有块要回传”
    message.id = "m2".into();
    message.thinking = Some(String::new());
    message.thinking_blocks = Some(vec![]);
    insert_message(&conn, &message).unwrap();
    let listed = list_recent_messages_for_agent(&conn, "ws-1", &agent.id, 10).unwrap();
    let blank = listed.iter().find(|m| m.id == "m2").expect("消息应该能列出来");
    assert_eq!(blank.thinking, None);
    assert_eq!(blank.thinking_blocks, None);
}

#[test]
fn scratchpad_round_trips_and_defaults_to_empty() {
    let conn = setup();
    insert_workspace(
        &conn,
        &Workspace { id: "ws-1".into(), name: "WS".into(), description: "".into(), max_agents: 5, working_directory: None, created_at: 0, updated_at: 0 },
    )
    .unwrap();
    let agent = sample_agent("ws-1", AgentRole::Sub, "A");
    insert_agent(&conn, &agent).unwrap();

    assert_eq!(get_scratchpad(&conn, &agent.id).unwrap(), "");
    set_scratchpad(&conn, &agent.id, "已联系客户，等回复").unwrap();
    assert_eq!(get_scratchpad(&conn, &agent.id).unwrap(), "已联系客户，等回复");
}

#[test]
fn pending_events_round_trip_and_resolve_excludes_from_unresolved_list() {
    let conn = setup();
    insert_workspace(
        &conn,
        &Workspace { id: "ws-1".into(), name: "WS".into(), description: "".into(), max_agents: 5, working_directory: None, created_at: 0, updated_at: 0 },
    )
    .unwrap();

    let event = WorkspacePendingEvent {
        id: "evt-1".to_string(),
        workspace_id: "ws-1".to_string(),
        agent_id: "agent-a".to_string(),
        agent_name: "A".to_string(),
        kind: "sleep".to_string(),
        payload: serde_json::json!({ "reason": "done for now" }),
        created_at: 100,
        resolved_at: None,
    };
    insert_pending_event(&conn, &event).unwrap();

    let unresolved = list_unresolved_pending_events(&conn, "ws-1").unwrap();
    assert_eq!(unresolved.len(), 1);
    assert_eq!(unresolved[0].payload["reason"], "done for now");

    resolve_pending_event(&conn, "evt-1").unwrap();
    assert!(list_unresolved_pending_events(&conn, "ws-1").unwrap().is_empty());
}

#[test]
fn tasks_round_trip_ordered_and_toggle_done() {
    let conn = setup();
    insert_workspace(
        &conn,
        &Workspace { id: "ws-1".into(), name: "WS".into(), description: "".into(), max_agents: 5, working_directory: None, created_at: 0, updated_at: 0 },
    )
    .unwrap();
    let agent = sample_agent("ws-1", AgentRole::Sub, "A");
    insert_agent(&conn, &agent).unwrap();

    insert_task(&conn, &WorkspaceAgentTask { id: "t1".into(), agent_id: agent.id.clone(), content: "查资料".into(), done: false, created_at: 1, updated_at: 1 }).unwrap();
    insert_task(&conn, &WorkspaceAgentTask { id: "t2".into(), agent_id: agent.id.clone(), content: "写总结".into(), done: false, created_at: 2, updated_at: 2 }).unwrap();

    let tasks = list_tasks(&conn, &agent.id).unwrap();
    assert_eq!(tasks.iter().map(|t| t.content.as_str()).collect::<Vec<_>>(), vec!["查资料", "写总结"]);
    assert!(tasks.iter().all(|t| !t.done));

    set_task_done(&conn, "t1", true).unwrap();
    let tasks = list_tasks(&conn, &agent.id).unwrap();
    assert!(tasks[0].done);
    assert!(!tasks[1].done);

    delete_task(&conn, "t2").unwrap();
    assert_eq!(list_tasks(&conn, &agent.id).unwrap().len(), 1);

    assert!(matches!(set_task_done(&conn, "missing", true), Err(WorkspaceError::NotFound(_))));
}

#[test]
fn delete_workspace_also_removes_agent_tasks() {
    let conn = setup();
    insert_workspace(
        &conn,
        &Workspace { id: "ws-1".into(), name: "WS".into(), description: "".into(), max_agents: 5, working_directory: None, created_at: 0, updated_at: 0 },
    )
    .unwrap();
    let agent = sample_agent("ws-1", AgentRole::Sub, "A");
    insert_agent(&conn, &agent).unwrap();
    insert_task(&conn, &WorkspaceAgentTask { id: "t1".into(), agent_id: agent.id.clone(), content: "任务".into(), done: false, created_at: 1, updated_at: 1 }).unwrap();

    delete_workspace(&conn, "ws-1").unwrap();

    assert!(list_tasks(&conn, &agent.id).unwrap().is_empty());
}
