// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 导入解析的行为测试

use super::*;


#[test]
fn json_mcp_preview_redacts_credentials_and_preserves_only_names() {
    let preview = parse_json_mcp(
        r#"{
            "mcpServers": {
                "github": {
                    "command": "npx",
                    "args": ["-y", "server", "--api-key", "secret-value"],
                    "env": { "GITHUB_TOKEN": "super-secret", "CACHE_DIR": "C:/cache" }
                }
            }
        }"#,
    )
    .expect("valid MCP JSON must parse");

    assert_eq!(preview.len(), 1);
    assert_eq!(preview[0].name, "github");
    assert_eq!(
        preview[0].environment_variable_names,
        vec!["CACHE_DIR", "GITHUB_TOKEN"]
    );
    assert!(preview[0]
        .credential_field_names
        .contains(&"GITHUB_TOKEN".to_string()));
    assert!(!preview[0].args.iter().any(|arg| arg == "secret-value"));
}

#[test]
fn codex_toml_preview_reads_stdio_and_remote_servers() {
    let preview = parse_toml_mcp(
        r#"
            [mcp_servers.files]
            command = "npx"
            args = ["-y", "@modelcontextprotocol/server-filesystem", "C:/work"]

            [mcp_servers.remote]
            url = "https://example.com/mcp"
            type = "streamable_http"

            [mcp_servers.files.env]
            API_TOKEN = "not-imported"
        "#,
    )
    .expect("basic Codex TOML must parse");

    let files = preview
        .iter()
        .find(|server| server.name == "files")
        .unwrap();
    let remote = preview
        .iter()
        .find(|server| server.name == "remote")
        .unwrap();
    assert_eq!(files.server_type, "stdio");
    assert_eq!(files.args[2], "C:/work");
    assert_eq!(remote.server_type, "http");
    assert_eq!(remote.url.as_deref(), Some("https://example.com/mcp"));
    assert!(files
        .credential_field_names
        .contains(&"API_TOKEN".to_string()));
}

#[test]
fn skill_frontmatter_is_split_from_instructions() {
    let (name, description, instructions) = parse_frontmatter(
        "---\nname: Release notes\ndescription: Build a release summary\n---\n\n# Steps\n- Verify version",
        "fallback".to_string(),
    );

    assert_eq!(name, "Release notes");
    assert_eq!(description, "Build a release summary");
    assert_eq!(instructions, "# Steps\n- Verify version");
}
