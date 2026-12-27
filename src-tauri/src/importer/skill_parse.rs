// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! SKILL.md 的 frontmatter 与附带资源文件

use super::*;

pub(super) fn skill_root(path: &Path) -> Result<PathBuf, ImportError> {
    let root = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| ImportError::Invalid("Skill 文件路径无效".to_string()))?
    };
    if !root.join("SKILL.md").is_file() {
        return Err(ImportError::Invalid(
            "所选文件夹中没有 SKILL.md".to_string(),
        ));
    }
    Ok(root)
}

pub(super) fn parse_frontmatter(content: &str, fallback_name: String) -> (String, String, String) {
    let mut name = fallback_name;
    let mut description = String::new();
    let mut body = content.to_string();
    if let Some(rest) = content.strip_prefix("---\n") {
        if let Some(end) = rest.find("\n---") {
            let header = &rest[..end];
            for line in header.lines() {
                if let Some(value) = line.strip_prefix("name:") {
                    name = value.trim().trim_matches('"').to_string();
                }
                if let Some(value) = line.strip_prefix("description:") {
                    description = value.trim().trim_matches('"').to_string();
                }
            }
            body = rest[end + 4..].trim_start_matches(['\r', '\n']).to_string();
        }
    }
    if description.is_empty() {
        description = "从外部 Agent Skill 导入".to_string();
    }
    (name, description, body)
}

pub(super) fn direct_skill_resources(root: &Path) -> Result<Vec<PathBuf>, ImportError> {
    let mut files = Vec::new();
    for entry in fs::read_dir(root).map_err(|e| ImportError::Read(e.to_string()))? {
        let entry = entry.map_err(|e| ImportError::Read(e.to_string()))?;
        let path = entry.path();
        if path
            .file_name()
            .and_then(|v| v.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("SKILL.md"))
        {
            continue;
        }
        let metadata = fs::symlink_metadata(&path).map_err(|e| ImportError::Read(e.to_string()))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            continue;
        }
        if metadata.len() > MAX_SKILL_RESOURCE_BYTES {
            continue;
        }
        files.push(path);
        if files.len() >= MAX_SKILL_RESOURCES {
            break;
        }
    }
    Ok(files)
}
