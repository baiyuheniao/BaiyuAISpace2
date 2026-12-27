// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 对前端暴露的 Tauri 命令

use super::*;

#[tauri::command]
pub async fn detect_agent_import_sources() -> Vec<DetectedImportSource> {
    let Some(home) = user_home_dir() else {
        return vec![];
    };
    let mut sources = Vec::new();
    if let Some(app_data) = std::env::var_os("APPDATA") {
        add_detected_mcp_source(
            PathBuf::from(app_data)
                .join("Claude")
                .join("claude_desktop_config.json"),
            &mut sources,
        );
    }
    for path in [
        home.join(".claude.json"),
        home.join(".codex").join("config.toml"),
    ] {
        add_detected_mcp_source(path, &mut sources);
    }
    for root in [
        home.join(".claude").join("skills"),
        home.join(".codex").join("skills"),
    ] {
        scan_skill_roots(&root, 0, &mut sources);
    }
    sources
}

#[tauri::command]
pub async fn preview_agent_import(source_path: String) -> Result<AgentImportPreview, ImportError> {
    let path = PathBuf::from(&source_path);
    let source_kind = source_kind(&path).to_string();
    if path.is_dir()
        || path
            .file_name()
            .and_then(|v| v.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("SKILL.md"))
    {
        let root = skill_root(&path)?;
        let content = read_limited(&root.join("SKILL.md"))?;
        let fallback = root
            .file_name()
            .and_then(|v| v.to_str())
            .unwrap_or("导入技能")
            .to_string();
        let (name, description, _) = parse_frontmatter(&content, fallback);
        let resource_file_names = direct_skill_resources(&root)?
            .iter()
            .filter_map(|file| {
                file.file_name()
                    .and_then(|v| v.to_str())
                    .map(str::to_string)
            })
            .collect();
        return Ok(AgentImportPreview {
            source_path,
            source_kind: "Skill".to_string(),
            mcp_servers: vec![],
            skill: Some(ImportedSkillPreview {
                name,
                description,
                resource_file_names,
            }),
            warnings: vec![
                "只复制 SKILL.md 同级的常规文件；链接、子目录和超大文件不会导入".to_string(),
            ],
        });
    }
    let mcp_servers = parse_mcp_file(&path)?;
    let mut warnings =
        vec!["导入的 MCP 会保持禁用；请核对命令、路径和服务地址后再启用".to_string()];
    if mcp_servers.iter().any(|server| {
        !server.environment_variable_names.is_empty() || !server.credential_field_names.is_empty()
    }) {
        warnings.push(
            "环境变量值、请求头和凭证不会迁移，避免将敏感信息复制进 BaiyuAISpace2".to_string(),
        );
    }
    Ok(AgentImportPreview {
        source_path,
        source_kind,
        mcp_servers,
        skill: None,
        warnings,
    })
}

#[tauri::command]
pub async fn import_mcp_servers(
    state: tauri::State<'_, DbState>,
    source_path: String,
    selected_names: Vec<String>,
) -> Result<ImportResult, ImportError> {
    let previews = parse_mcp_file(Path::new(&source_path))?;
    let wanted: HashSet<String> = selected_names.into_iter().collect();
    let selected: Vec<_> = previews
        .into_iter()
        .filter(|server| wanted.contains(&server.name))
        .collect();
    if selected.is_empty() {
        return Err(ImportError::Invalid("请至少选择一个 MCP 服务".to_string()));
    }
    let db = state.0.lock().await;
    let mut existing: HashSet<String> = db
        .get_mcp_servers()
        .map_err(|e| ImportError::Save(e.to_string()))?
        .into_iter()
        .map(|server| server.name)
        .collect();
    let mut imported_names = Vec::new();
    let mut warnings = Vec::new();
    for preview in selected {
        let mut final_name = preview.name.clone();
        let mut suffix = 2;
        while existing.contains(&final_name) {
            final_name = format!("{}（导入 {}）", preview.name, suffix);
            suffix += 1;
        }
        let server_type = match preview.server_type.as_str() {
            "sse" => MCPServerType::SSE,
            "http" => MCPServerType::HTTP,
            _ => MCPServerType::Stdio,
        };
        let now = chrono::Utc::now().timestamp_millis();
        let server = MCPServer {
            id: Uuid::new_v4().to_string(),
            name: final_name.clone(),
            description: "从外部 Agent 配置导入。凭证未迁移，启用前请检查。".to_string(),
            server_type,
            command: preview.command,
            args: preview.args,
            env: HashMap::new(),
            port: None,
            url: preview.url,
            api_key: None,
            enabled: false,
            created_at: now,
            updated_at: now,
        };
        db.save_mcp_server(&server)
            .map_err(|e| ImportError::Save(e.to_string()))?;
        existing.insert(final_name.clone());
        imported_names.push(final_name);
        warnings.extend(preview.warnings);
    }
    warnings.sort();
    warnings.dedup();
    Ok(ImportResult {
        imported_names,
        warnings,
    })
}

#[tauri::command]
pub async fn import_skill_directory(
    state: tauri::State<'_, DbState>,
    source_path: String,
    app_handle: AppHandle,
) -> Result<ImportResult, ImportError> {
    let root = skill_root(Path::new(&source_path))?;
    let content = read_limited(&root.join("SKILL.md"))?;
    let fallback = root
        .file_name()
        .and_then(|v| v.to_str())
        .unwrap_or("导入技能")
        .to_string();
    let (name, description, instructions) = parse_frontmatter(&content, fallback);
    if instructions.trim().is_empty() {
        return Err(ImportError::Invalid(
            "SKILL.md 没有可用的正文指令".to_string(),
        ));
    }
    let resource_paths = direct_skill_resources(&root)?;
    let id = Uuid::new_v4().to_string();
    let resource_dir =
        skill_resources_dir(&app_handle, &id).map_err(|e| ImportError::Save(e.to_string()))?;
    fs::create_dir_all(&resource_dir).map_err(|e| ImportError::Save(e.to_string()))?;
    let mut resource_files = Vec::new();
    for source in resource_paths {
        let Some(filename) = source.file_name().and_then(|v| v.to_str()) else {
            continue;
        };
        fs::copy(&source, resource_dir.join(filename))
            .map_err(|e| ImportError::Save(e.to_string()))?;
        resource_files.push(filename.to_string());
    }
    let now = chrono::Utc::now().timestamp_millis();
    let skill = Skill {
        id,
        name: name.clone(),
        description,
        instructions,
        bound_mcp_server_ids: vec![],
        enabled: false,
        resource_files,
        created_at: now,
        updated_at: now,
    };
    let db = state.0.lock().await;
    db.save_skill(&skill)
        .map_err(|e| ImportError::Save(e.to_string()))?;
    Ok(ImportResult {
        imported_names: vec![name],
        warnings: vec!["导入的 Skill 默认关闭，请检查指令和资源后再启用".to_string()],
    })
}

#[tauri::command]
pub async fn scan_project_rule_files(
    root_path: String,
) -> Result<Vec<ProjectRuleFile>, ImportError> {
    let root = PathBuf::from(root_path);
    if !root.is_dir() {
        return Err(ImportError::Invalid("请选择一个项目文件夹".to_string()));
    }
    let mut paths = Vec::new();
    scan_rules(&root, 0, &mut paths);
    paths
        .into_iter()
        .filter_map(|path| {
            let content = read_limited(&path).ok()?;
            Some(ProjectRuleFile {
                filename: path.file_name()?.to_str()?.to_string(),
                path: path.to_string_lossy().to_string(),
                content,
            })
        })
        .collect::<Vec<_>>()
        .pipe(Ok)
}

#[tauri::command]
pub async fn read_project_rule_file(path: String) -> Result<ProjectRuleFile, ImportError> {
    let path = PathBuf::from(path);
    if !is_rule_file(&path) {
        return Err(ImportError::Invalid(
            "只能打开 CLAUDE.md 或 AGENTS.md".to_string(),
        ));
    }
    let filename = path
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or_else(|| ImportError::Invalid("文件路径无效".to_string()))?
        .to_string();
    Ok(ProjectRuleFile {
        content: read_limited(&path)?,
        path: path.to_string_lossy().to_string(),
        filename,
    })
}

#[tauri::command]
pub async fn save_project_rule_file(path: String, content: String) -> Result<(), ImportError> {
    let path = PathBuf::from(path);
    if !is_rule_file(&path) {
        return Err(ImportError::Invalid(
            "只能保存 CLAUDE.md 或 AGENTS.md".to_string(),
        ));
    }
    if content.len() as u64 > MAX_CONFIG_BYTES {
        return Err(ImportError::Invalid("规则文件不能超过 1 MB".to_string()));
    }
    fs::write(path, content).map_err(|e| ImportError::Save(e.to_string()))
}

#[tauri::command]
pub async fn import_project_rule_as_skill(
    state: tauri::State<'_, DbState>,
    path: String,
) -> Result<ImportResult, ImportError> {
    let rule = read_project_rule_file(path).await?;
    let stem = Path::new(&rule.path)
        .parent()
        .and_then(Path::file_name)
        .and_then(|v| v.to_str())
        .unwrap_or("项目");
    let name = format!("{} · {}", stem, rule.filename);
    let now = chrono::Utc::now().timestamp_millis();
    let skill = Skill {
        id: Uuid::new_v4().to_string(),
        name: name.clone(),
        description: format!("从 {} 导入的项目规则", rule.filename),
        instructions: rule.content,
        bound_mcp_server_ids: vec![],
        enabled: false,
        resource_files: vec![],
        created_at: now,
        updated_at: now,
    };
    let db = state.0.lock().await;
    db.save_skill(&skill)
        .map_err(|e| ImportError::Save(e.to_string()))?;
    Ok(ImportResult {
        imported_names: vec![name],
        warnings: vec!["项目规则已转为关闭状态的 Skill 草稿；它不会回写原规则文件".to_string()],
    })
}
