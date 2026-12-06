// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

#[tauri::command]
pub async fn workspace_update_directory(workspace_id: String, working_directory: Option<String>, db_state: State<'_, DbState>) -> Result<(), WorkspaceError> {
    let db = db_state.0.lock().await;
    let conn = db::open_conn(&db.path)?;
    db::update_workspace_directory(&conn, &workspace_id, working_directory.filter(|p| !p.trim().is_empty()))
}

#[tauri::command]
pub async fn workspace_worktree_status(agent_id: String, app_handle: AppHandle) -> Result<serde_json::Value, WorkspaceError> {
    let agent = load_agent(&app_handle, &agent_id).await?.ok_or_else(|| WorkspaceError::AgentNotFound(agent_id.clone()))?;
    if agent.isolation_mode != "worktree" { return Err(WorkspaceError::InvalidConfig("该 Agent 未使用独立 Git worktree".to_string())); }
    let path = agent.private_working_directory.ok_or_else(|| WorkspaceError::InvalidConfig("worktree 路径缺失".to_string()))?;
    let output = Command::new("git").args(["-C", &path, "status", "--porcelain"]).output().map_err(|e| WorkspaceError::InvalidConfig(e.to_string()))?;
    if !output.status.success() { return Err(WorkspaceError::InvalidConfig(String::from_utf8_lossy(&output.stderr).to_string())); }
    Ok(serde_json::json!({"path":path,"changes":String::from_utf8_lossy(&output.stdout).lines().collect::<Vec<_>>(),"clean":output.stdout.is_empty()}))
}

#[tauri::command]
pub async fn workspace_apply_agent_worktree(agent_id: String, app_handle: AppHandle) -> Result<(), WorkspaceError> {
    let agent = load_agent(&app_handle, &agent_id).await?.ok_or_else(|| WorkspaceError::AgentNotFound(agent_id.clone()))?;
    let workspace = load_workspace(&app_handle, &agent.workspace_id).await?.ok_or_else(|| WorkspaceError::NotFound(agent.workspace_id.clone()))?;
    if agent.isolation_mode != "worktree" { return Err(WorkspaceError::InvalidConfig("该 Agent 未使用独立 Git worktree".to_string())); }
    let wt = agent.private_working_directory.ok_or_else(|| WorkspaceError::InvalidConfig("worktree 路径缺失".to_string()))?;
    let root = workspace.working_directory.ok_or_else(|| WorkspaceError::InvalidConfig("团队项目目录缺失".to_string()))?;
    let mut patch = Command::new("git").args(["-C", &wt, "diff", "--binary", "HEAD"]).output().map_err(|e| WorkspaceError::InvalidConfig(e.to_string()))?;
    if !patch.status.success() { return Err(WorkspaceError::InvalidConfig(String::from_utf8_lossy(&patch.stderr).to_string())); }
    // `git diff` does not include new, untracked files.  Include a binary patch
    // for each one so applying a worktree also carries agent-created output.
    let untracked = Command::new("git").args(["-C", &wt, "ls-files", "--others", "--exclude-standard", "-z"]).output()
        .map_err(|e| WorkspaceError::InvalidConfig(e.to_string()))?;
    if !untracked.status.success() { return Err(WorkspaceError::InvalidConfig(String::from_utf8_lossy(&untracked.stderr).to_string())); }
    for relative in untracked.stdout.split(|b| *b == 0).filter(|entry| !entry.is_empty()) {
        let relative = std::str::from_utf8(relative).map_err(|_| WorkspaceError::InvalidConfig("worktree 中存在无法解析的文件名".to_string()))?;
        let addition = Command::new("git").args(["-C", &wt, "diff", "--no-index", "--binary", "--", "/dev/null", relative]).output()
            .map_err(|e| WorkspaceError::InvalidConfig(e.to_string()))?;
        // git diff --no-index returns 1 when it successfully found a difference.
        if !addition.status.success() && addition.status.code() != Some(1) {
            return Err(WorkspaceError::InvalidConfig(String::from_utf8_lossy(&addition.stderr).to_string()));
        }
        patch.stdout.extend_from_slice(&addition.stdout);
    }
    if patch.stdout.is_empty() { return Ok(()); }
    let mut apply = Command::new("git").args(["-C", &root, "apply", "--whitespace=nowarn", "-"]).stdin(std::process::Stdio::piped()).spawn().map_err(|e| WorkspaceError::InvalidConfig(e.to_string()))?;
    use std::io::Write;
    apply.stdin.take().ok_or_else(|| WorkspaceError::InvalidConfig("无法写入 Git patch".to_string()))?.write_all(&patch.stdout).map_err(|e| WorkspaceError::InvalidConfig(e.to_string()))?;
    let status = apply.wait().map_err(|e| WorkspaceError::InvalidConfig(e.to_string()))?;
    if !status.success() { return Err(WorkspaceError::InvalidConfig("应用 worktree 修改失败，项目目录未被自动合并".to_string())); }
    insert_workspace_log(&app_handle, &workspace.id, Some(agent.id), "worktree_applied", "已将 Agent worktree 的未提交修改应用到团队项目目录".to_string()).await;
    Ok(())
}

/// Explicitly abandon changes in an Agent worktree.  The worktree itself stays
/// in place so deleting an Agent never silently removes its private directory.
#[tauri::command]
pub async fn workspace_discard_agent_worktree_changes(agent_id: String, app_handle: AppHandle) -> Result<(), WorkspaceError> {
    let agent = load_agent(&app_handle, &agent_id).await?.ok_or_else(|| WorkspaceError::AgentNotFound(agent_id.clone()))?;
    if agent.isolation_mode != "worktree" {
        return Err(WorkspaceError::InvalidConfig("该 Agent 未使用独立 Git worktree".to_string()));
    }
    let path = agent.private_working_directory.ok_or_else(|| WorkspaceError::InvalidConfig("worktree 路径缺失".to_string()))?;
    let reset = Command::new("git").args(["-C", &path, "reset", "--hard", "HEAD"]).output()
        .map_err(|e| WorkspaceError::InvalidConfig(format!("无法重置 worktree：{}", e)))?;
    if !reset.status.success() {
        return Err(WorkspaceError::InvalidConfig(String::from_utf8_lossy(&reset.stderr).to_string()));
    }
    let clean = Command::new("git").args(["-C", &path, "clean", "-fd"]).output()
        .map_err(|e| WorkspaceError::InvalidConfig(format!("无法清理 worktree：{}", e)))?;
    if !clean.status.success() {
        return Err(WorkspaceError::InvalidConfig(String::from_utf8_lossy(&clean.stderr).to_string()));
    }
    insert_workspace_log(&app_handle, &agent.workspace_id, Some(agent.id), "worktree_discarded", "用户已放弃 Agent worktree 的未提交修改；私有目录仍保留".to_string()).await;
    Ok(())
}
