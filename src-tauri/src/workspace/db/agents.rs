// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Agent 配置、状态、便签与工具白名单

use super::*;

/// 存活（未软删除）的 Agent 数量，用于 `max_agents` 安全阀检查——已删除的
/// Agent 不该继续占着一个名额。
pub fn count_agents(conn: &Connection, workspace_id: &str) -> Result<i64, WorkspaceError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM workspace_agents WHERE workspace_id = ?1 AND deleted_at IS NULL",
        [workspace_id],
        |row| row.get(0),
    )?;
    Ok(count)
}

fn row_to_agent(row: &rusqlite::Row) -> rusqlite::Result<WorkspaceAgent> {
    let mcp_server_ids: String = row.get(8)?;
    let knowledge_base_ids: String = row.get(9)?;
    let active_skill_ids: String = row.get(10)?;
    let role: String = row.get(3)?;
    let status: String = row.get(11)?;
    Ok(WorkspaceAgent {
        id: row.get(0)?,
        workspace_id: row.get(1)?,
        name: row.get(2)?,
        role: AgentRole::from_str(&role),
        provider: row.get(4)?,
        model: row.get(5)?,
        base_url: row.get(6)?,
        api_config_id: row.get(7)?,
        system_prompt: row.get(12)?,
        mcp_server_ids: serde_json::from_str(&mcp_server_ids).unwrap_or_default(),
        knowledge_base_ids: serde_json::from_str(&knowledge_base_ids).unwrap_or_default(),
        active_skill_ids: serde_json::from_str(&active_skill_ids).unwrap_or_default(),
        status: AgentStatus::from_str(&status),
        file_access_mode: row.get(29)?,
        private_working_directory: row.get(30)?,
        isolation_mode: row.get(31)?,
        rag_top_k: row.get(15)?,
        rag_retrieval_mode: row.get(16)?,
        scratchpad: row.get(17)?,
        deleted_at: row.get(18)?,
        rag_reranker_config_id: row.get(19)?,
        rag_reranker_base_url: row.get(20)?,
        rag_reranker_model: row.get(21)?,
        rag_rerank_top_n: row.get(22)?,
        require_tool_approval: row.get::<_, i64>(23)? != 0,
        enable_thinking: row.get::<_, i64>(24)? != 0,
        max_tool_rounds: row.get(25)?,
        history_limit: row.get(26)?,
        max_tokens: row.get(27)?,
        tool_whitelist: serde_json::from_str(&row.get::<_, String>(28)?).unwrap_or_default(),
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
        include_thinking_history: row.get::<_, i64>(32)? != 0,
    })
}

const AGENT_SELECT_COLUMNS: &str = "id, workspace_id, name, role, provider, model, base_url, api_config_id, \
     mcp_server_ids, knowledge_base_ids, active_skill_ids, status, system_prompt, created_at, updated_at, \
     rag_top_k, rag_retrieval_mode, scratchpad, deleted_at, \
     rag_reranker_config_id, rag_reranker_base_url, rag_reranker_model, rag_rerank_top_n, require_tool_approval, \
     enable_thinking, max_tool_rounds, history_limit, max_tokens, tool_whitelist, file_access_mode, private_working_directory, isolation_mode, \
     include_thinking_history";

pub fn insert_agent(conn: &Connection, agent: &WorkspaceAgent) -> Result<(), WorkspaceError> {
    conn.execute(
        "INSERT INTO workspace_agents
         (id, workspace_id, name, role, provider, model, base_url, api_config_id,
          system_prompt, mcp_server_ids, knowledge_base_ids, active_skill_ids, status, created_at, updated_at,
          rag_top_k, rag_retrieval_mode, scratchpad, deleted_at,
          rag_reranker_config_id, rag_reranker_base_url, rag_reranker_model, rag_rerank_top_n, require_tool_approval,
          enable_thinking, max_tool_rounds, history_limit, max_tokens, tool_whitelist, file_access_mode, private_working_directory, isolation_mode, include_thinking_history)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, ?32, ?33)",
        rusqlite::params![
            agent.id,
            agent.workspace_id,
            agent.name,
            agent.role.as_str(),
            agent.provider,
            agent.model,
            agent.base_url,
            agent.api_config_id,
            agent.system_prompt,
            serde_json::to_string(&agent.mcp_server_ids).unwrap_or_else(|_| "[]".to_string()),
            serde_json::to_string(&agent.knowledge_base_ids).unwrap_or_else(|_| "[]".to_string()),
            serde_json::to_string(&agent.active_skill_ids).unwrap_or_else(|_| "[]".to_string()),
            agent.status.as_str(),
            agent.created_at,
            agent.updated_at,
            agent.rag_top_k,
            agent.rag_retrieval_mode,
            agent.scratchpad,
            agent.deleted_at,
            agent.rag_reranker_config_id,
            agent.rag_reranker_base_url,
            agent.rag_reranker_model,
            agent.rag_rerank_top_n,
            agent.require_tool_approval as i64,
            agent.enable_thinking as i64,
            agent.max_tool_rounds,
            agent.history_limit,
            agent.max_tokens,
            serde_json::to_string(&agent.tool_whitelist).unwrap_or_else(|_| "[]".to_string()),
            agent.file_access_mode,
            agent.private_working_directory,
            agent.isolation_mode,
            agent.include_thinking_history as i64,
        ],
    )?;
    Ok(())
}

/// 按 id 查一个 Agent，不管它是否已被软删除——既用于运行中的 Agent 循环
/// （反正它手上拿到的 id 本来就都是存活 Agent 的），也用于给已被删除的
/// Agent 发出的历史消息/日志回填显示名字。
pub fn get_agent(conn: &Connection, id: &str) -> Result<Option<WorkspaceAgent>, WorkspaceError> {
    let sql = format!("SELECT {} FROM workspace_agents WHERE id = ?1", AGENT_SELECT_COLUMNS);
    let result = conn.query_row(&sql, [id], row_to_agent);
    match result {
        Ok(agent) => Ok(Some(agent)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// 只返回存活的 Agent（排除软删除的）——这也是现有每个调用方（Agent 名册、
/// 会议与会者、max-agents 计数、主 Agent 查找）实际想要的结果。如果需要
/// 已删除 Agent 的行仍然可查（比如历史消息的发送者名字），直接用 `get_agent`。
pub fn list_agents(conn: &Connection, workspace_id: &str) -> Result<Vec<WorkspaceAgent>, WorkspaceError> {
    let sql = format!(
        "SELECT {} FROM workspace_agents WHERE workspace_id = ?1 AND deleted_at IS NULL ORDER BY created_at ASC",
        AGENT_SELECT_COLUMNS
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([workspace_id], row_to_agent)?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

/// 包含软删除在内的全部 Agent——只在需要解析已删除 Agent 名字的场景使用
/// （渲染引用了它的历史消息/日志）。其余场景一律用 `list_agents`。
pub fn list_agents_including_deleted(conn: &Connection, workspace_id: &str) -> Result<Vec<WorkspaceAgent>, WorkspaceError> {
    let sql = format!(
        "SELECT {} FROM workspace_agents WHERE workspace_id = ?1 ORDER BY created_at ASC",
        AGENT_SELECT_COLUMNS
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([workspace_id], row_to_agent)?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

pub fn update_agent_status(conn: &Connection, id: &str, status: AgentStatus) -> Result<(), WorkspaceError> {
    conn.execute(
        "UPDATE workspace_agents SET status = ?1, updated_at = ?2 WHERE id = ?3",
        rusqlite::params![status.as_str(), chrono::Utc::now().timestamp_millis(), id],
    )?;
    Ok(())
}

/// 把用户的编辑应用到一个已存在 Agent 的配置上。刻意不改动 `status`——
/// 运行中的循环每次唤醒都会重新读一遍这一行，所以普通字段更新在 Agent 下一轮
/// 就会生效，不需要重启它的后台任务。
pub fn update_agent(conn: &Connection, req: &UpdateAgentRequest) -> Result<(), WorkspaceError> {
    let rows = conn.execute(
        "UPDATE workspace_agents SET name = ?1, provider = ?2, model = ?3, base_url = ?4, api_config_id = ?5, \
         system_prompt = ?6, mcp_server_ids = ?7, knowledge_base_ids = ?8, active_skill_ids = ?9, \
         rag_top_k = ?10, rag_retrieval_mode = ?11, \
         rag_reranker_config_id = ?12, rag_reranker_base_url = ?13, rag_reranker_model = ?14, rag_rerank_top_n = ?15, \
         require_tool_approval = ?16, enable_thinking = ?17, max_tool_rounds = ?18, history_limit = ?19, \
         max_tokens = ?20, tool_whitelist = ?21, file_access_mode = COALESCE(?22, file_access_mode), \
         isolation_mode = COALESCE(?23, isolation_mode), include_thinking_history = ?24, updated_at = ?25 \
         WHERE id = ?26 AND deleted_at IS NULL",
        rusqlite::params![
            req.name,
            req.provider,
            req.model,
            req.base_url,
            req.api_config_id,
            req.system_prompt,
            serde_json::to_string(&req.mcp_server_ids).unwrap_or_else(|_| "[]".to_string()),
            serde_json::to_string(&req.knowledge_base_ids).unwrap_or_else(|_| "[]".to_string()),
            serde_json::to_string(&req.active_skill_ids).unwrap_or_else(|_| "[]".to_string()),
            req.rag_top_k,
            req.rag_retrieval_mode,
            req.rag_reranker_config_id,
            req.rag_reranker_base_url,
            req.rag_reranker_model,
            req.rag_rerank_top_n,
            req.require_tool_approval as i64,
            req.enable_thinking as i64,
            req.max_tool_rounds.max(1),
            req.history_limit.max(1),
            req.max_tokens,
            serde_json::to_string(&req.tool_whitelist).unwrap_or_else(|_| "[]".to_string()),
            req.file_access_mode,
            req.isolation_mode,
            req.include_thinking_history as i64,
            chrono::Utc::now().timestamp_millis(),
            req.id,
        ],
    )?;
    if rows == 0 {
        return Err(WorkspaceError::AgentNotFound(req.id.clone()));
    }
    Ok(())
}

pub fn get_scratchpad(conn: &Connection, agent_id: &str) -> Result<String, WorkspaceError> {
    let result = conn.query_row(
        "SELECT scratchpad FROM workspace_agents WHERE id = ?1",
        [agent_id],
        |row| row.get(0),
    );
    match result {
        Ok(s) => Ok(s),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(String::new()),
        Err(e) => Err(e.into()),
    }
}

pub fn set_scratchpad(conn: &Connection, agent_id: &str, content: &str) -> Result<(), WorkspaceError> {
    conn.execute(
        "UPDATE workspace_agents SET scratchpad = ?1 WHERE id = ?2",
        rusqlite::params![content, agent_id],
    )?;
    Ok(())
}

/// 把一个工具加入 Agent 的审批白名单（幂等：已在名单里就不重复加）。
/// 由审批卡片的"记住选择"触发；撤销走 `update_agent`（编辑表单整体保存）。
pub fn add_tool_to_whitelist(conn: &Connection, agent_id: &str, tool_name: &str) -> Result<(), WorkspaceError> {
    let current: String = conn.query_row(
        "SELECT tool_whitelist FROM workspace_agents WHERE id = ?1",
        [agent_id],
        |row| row.get(0),
    )?;
    let mut list: Vec<String> = serde_json::from_str(&current).unwrap_or_default();
    if list.iter().any(|t| t == tool_name) {
        return Ok(());
    }
    list.push(tool_name.to_string());
    conn.execute(
        "UPDATE workspace_agents SET tool_whitelist = ?1, updated_at = ?2 WHERE id = ?3",
        rusqlite::params![
            serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string()),
            chrono::Utc::now().timestamp_millis(),
            agent_id
        ],
    )?;
    Ok(())
}
/// 软删除：保留这一行（设置 `deleted_at`），这样引用这个 agent id 的历史
/// 消息/日志仍能解析出名字，而不是在时间线上退化成显示一串原始 UUID。
pub fn delete_agent(conn: &Connection, id: &str) -> Result<(), WorkspaceError> {
    conn.execute(
        "UPDATE workspace_agents SET deleted_at = ?1, updated_at = ?1 WHERE id = ?2",
        rusqlite::params![chrono::Utc::now().timestamp_millis(), id],
    )?;
    Ok(())
}
