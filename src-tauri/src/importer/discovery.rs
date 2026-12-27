// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 扫描本机常见的 Agent 配置目录，找出可以迁移的 MCP / Skill / 项目规则

use super::*;

pub(super) fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

pub(super) fn add_detected_mcp_source(path: PathBuf, sources: &mut Vec<DetectedImportSource>) {
    if sources.len() >= MAX_DISCOVERED_SOURCES || !path.is_file() {
        return;
    }
    // 只保留确实含有可迁移 MCP 的已知配置，避免展示无法导入的普通配置文件。
    if !matches!(parse_mcp_file(&path), Ok(servers) if !servers.is_empty()) {
        return;
    }
    sources.push(DetectedImportSource {
        label: source_kind(&path).to_string(),
        source_kind: source_kind(&path).to_string(),
        import_kind: "mcp".to_string(),
        path: path.to_string_lossy().to_string(),
    });
}

pub(super) fn scan_skill_roots(dir: &Path, depth: usize, sources: &mut Vec<DetectedImportSource>) {
    if depth > MAX_SKILL_SCAN_DEPTH || sources.len() >= MAX_DISCOVERED_SOURCES {
        return;
    }
    if dir.join("SKILL.md").is_file() {
        let label = dir
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("Skill")
            .to_string();
        sources.push(DetectedImportSource {
            path: dir.to_string_lossy().to_string(),
            source_kind: "Skill".to_string(),
            import_kind: "skill".to_string(),
            label,
        });
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if sources.len() >= MAX_DISCOVERED_SOURCES {
            return;
        }
        let path = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            continue;
        }
        if matches!(
            path.file_name().and_then(|name| name.to_str()),
            Some(".git") | Some("node_modules") | Some("target") | Some("dist")
        ) {
            continue;
        }
        scan_skill_roots(&path, depth + 1, sources);
    }
}

pub(super) fn is_rule_file(path: &Path) -> bool {
    matches!(
        path.file_name()
            .and_then(|v| v.to_str())
            .map(|v| v.to_ascii_lowercase())
            .as_deref(),
        Some("claude.md") | Some("agents.md")
    )
}

pub(super) fn scan_rules(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    if depth > MAX_RULE_SCAN_DEPTH || found.len() >= MAX_RULE_FILES {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if found.len() >= MAX_RULE_FILES {
            return;
        }
        let path = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_file() {
            if is_rule_file(&path) {
                found.push(path);
            }
            continue;
        }
        if metadata.is_dir()
            && !matches!(
                path.file_name().and_then(|v| v.to_str()),
                Some("node_modules") | Some(".git") | Some("target") | Some("dist")
            )
        {
            scan_rules(&path, depth + 1, found);
        }
    }
}
