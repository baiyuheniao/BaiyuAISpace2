// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 从各家 Agent 的 MCP 配置里解析服务器（JSON / TOML），只保留名字与结构，绝不带走凭证

use super::*;

pub(super) fn read_limited(path: &Path) -> Result<String, ImportError> {
    let metadata = fs::metadata(path).map_err(|e| ImportError::Read(e.to_string()))?;
    if metadata.len() > MAX_CONFIG_BYTES {
        return Err(ImportError::Invalid(
            "单个配置文件不能超过 1 MB".to_string(),
        ));
    }
    fs::read_to_string(path).map_err(|e| ImportError::Read(e.to_string()))
}

pub(super) fn source_kind(path: &Path) -> &'static str {
    match path
        .file_name()
        .and_then(|v| v.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "claude_desktop_config.json" => "Claude Desktop",
        ".claude.json" => "Claude Code",
        ".mcp.json" => "Claude Code",
        "config.toml" => "Codex",
        "skill.md" => "Skill",
        _ => "通用配置",
    }
}

fn value_as_string(value: Option<&serde_json::Value>) -> String {
    value
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn value_as_strings(value: Option<&serde_json::Value>) -> Vec<String> {
    value
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn likely_secret_name(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    [
        "key",
        "token",
        "secret",
        "password",
        "authorization",
        "credential",
        "cookie",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn sanitize_args(args: Vec<String>) -> (Vec<String>, Vec<String>) {
    let mut cleaned = Vec::with_capacity(args.len());
    let mut warnings = Vec::new();
    let mut hide_next = false;
    for argument in args {
        if hide_next {
            cleaned.push("[需要重新填写的敏感参数]".to_string());
            hide_next = false;
            continue;
        }
        if likely_secret_name(&argument)
            || argument.contains("Bearer ")
            || argument.contains("api_")
        {
            warnings.push("检测到可能包含凭证的命令参数，已替换为占位符".to_string());
            if argument.starts_with('-') && !argument.contains('=') {
                cleaned.push(argument);
                hide_next = true;
            } else {
                cleaned.push("[需要重新填写的敏感参数]".to_string());
            }
        } else {
            cleaned.push(argument);
        }
    }
    (cleaned, warnings)
}

fn parse_server(name: &str, value: &serde_json::Value) -> Result<ImportedMcpPreview, ImportError> {
    let object = value
        .as_object()
        .ok_or_else(|| ImportError::Parse(format!("MCP 服务 {name} 不是对象")))?;
    let raw_type = object
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let command = value_as_string(object.get("command"));
    let url = object
        .get("url")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let server_type = if raw_type == "sse" {
        "sse"
    } else if raw_type == "http"
        || raw_type == "streamable_http"
        || !url.as_deref().unwrap_or_default().is_empty()
    {
        "http"
    } else {
        "stdio"
    };
    if server_type == "stdio" && command.is_empty() {
        return Err(ImportError::Parse(format!("MCP 服务 {name} 缺少 command")));
    }
    if server_type != "stdio" && url.as_deref().unwrap_or_default().is_empty() {
        return Err(ImportError::Parse(format!("MCP 服务 {name} 缺少 url")));
    }
    let (args, mut warnings) = sanitize_args(value_as_strings(object.get("args")));
    let environment_variable_names: Vec<String> = object
        .get("env")
        .and_then(serde_json::Value::as_object)
        .map(|env| env.keys().cloned().collect())
        .unwrap_or_default();
    let mut credential_field_names: Vec<String> = environment_variable_names
        .iter()
        .filter(|key| likely_secret_name(key))
        .cloned()
        .collect();
    if let Some(headers) = object.get("headers").and_then(serde_json::Value::as_object) {
        credential_field_names.extend(headers.keys().cloned());
    }
    if !environment_variable_names.is_empty() {
        warnings.push("环境变量仅保留名称，值不会被导入".to_string());
    }
    if !credential_field_names.is_empty() {
        warnings.push("认证字段不会被导入，请在确认服务可信后重新配置".to_string());
    }
    Ok(ImportedMcpPreview {
        name: name.to_string(),
        server_type: server_type.to_string(),
        command,
        args,
        url,
        environment_variable_names,
        credential_field_names,
        warnings,
    })
}

pub(super) fn parse_json_mcp(content: &str) -> Result<Vec<ImportedMcpPreview>, ImportError> {
    let root: serde_json::Value =
        serde_json::from_str(content).map_err(|e| ImportError::Parse(e.to_string()))?;
    let servers = root
        .get("mcpServers")
        .or_else(|| root.get("mcp_servers"))
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| ImportError::Parse("没有找到 mcpServers 配置段".to_string()))?;
    servers
        .iter()
        .map(|(name, value)| parse_server(name, value))
        .collect()
}

/// Codex MCP 配置只需要读取 `[mcp_servers.<name>]` / `.env` 段中的基本标量和字符串数组。
/// 这里不用完整 TOML 解析器，既避免为了导入一个小配置面引入网络依赖，也避免接受本功能不支持的
/// TOML 表达式；遇到未知复杂表达式会留下原文警告，而不是猜测或执行它。
fn parse_toml_string(value: &str) -> String {
    let value = value.trim();
    value
        .trim_matches('"')
        .replace("\\\"", "\"")
        .replace("\\\\", "\\")
}

fn parse_toml_string_array(value: &str) -> Vec<String> {
    let value = value.trim().trim_start_matches('[').trim_end_matches(']');
    let mut values = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut escaped = false;
    for character in value.chars() {
        if escaped {
            current.push(character);
            escaped = false;
            continue;
        }
        if quoted && character == '\\' {
            escaped = true;
            continue;
        }
        if character == '"' {
            quoted = !quoted;
            continue;
        }
        if character == ',' && !quoted {
            if !current.trim().is_empty() {
                values.push(parse_toml_string(&current));
            }
            current.clear();
        } else {
            current.push(character);
        }
    }
    if !current.trim().is_empty() {
        values.push(parse_toml_string(&current));
    }
    values
}

pub(super) fn parse_toml_mcp(content: &str) -> Result<Vec<ImportedMcpPreview>, ImportError> {
    let mut servers: HashMap<String, serde_json::Map<String, serde_json::Value>> = HashMap::new();
    let mut current_server: Option<String> = None;
    let mut in_env = false;
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let section = &line[1..line.len() - 1];
            let parts: Vec<_> = section.split('.').collect();
            if parts
                .first()
                .is_some_and(|part| *part == "mcp_servers" || *part == "mcpServers")
                && parts.len() >= 2
            {
                let name = parts[1].trim_matches('"').to_string();
                servers.entry(name.clone()).or_default();
                current_server = Some(name);
                in_env = parts.get(2).is_some_and(|part| *part == "env");
            } else {
                current_server = None;
                in_env = false;
            }
            continue;
        }
        let Some(server_name) = current_server.as_ref() else {
            continue;
        };
        let Some((key, raw_value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().trim_matches('"');
        let value = raw_value.split(" #").next().unwrap_or(raw_value).trim();
        let server = servers
            .get_mut(server_name)
            .expect("current server is inserted");
        if in_env {
            let env = server
                .entry("env".to_string())
                .or_insert_with(|| serde_json::json!({}));
            if let Some(env) = env.as_object_mut() {
                env.insert(
                    key.to_string(),
                    serde_json::Value::String(parse_toml_string(value)),
                );
            }
        } else if key == "args" {
            server.insert(
                key.to_string(),
                serde_json::Value::Array(
                    parse_toml_string_array(value)
                        .into_iter()
                        .map(serde_json::Value::String)
                        .collect(),
                ),
            );
        } else {
            server.insert(
                key.to_string(),
                serde_json::Value::String(parse_toml_string(value)),
            );
        }
    }
    if servers.is_empty() {
        return Err(ImportError::Parse(
            "没有找到 [mcp_servers.<名称>] 配置段".to_string(),
        ));
    }
    servers
        .iter()
        .map(|(name, server)| parse_server(name, &serde_json::Value::Object(server.clone())))
        .collect()
}

pub(super) fn parse_mcp_file(path: &Path) -> Result<Vec<ImportedMcpPreview>, ImportError> {
    let content = read_limited(path)?;
    if path
        .extension()
        .and_then(|v| v.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
    {
        parse_toml_mcp(&content)
    } else {
        parse_json_mcp(&content)
    }
}
