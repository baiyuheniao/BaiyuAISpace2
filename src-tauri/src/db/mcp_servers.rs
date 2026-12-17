// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! MCP 服务器配置的增删查

use super::*;

impl Database {
    /**
     * 保存 MCP 服务器配置
     * 
     * @param server: MCP 服务器配置
     */
    pub fn save_mcp_server(&self, server: &MCPServer) -> Result<(), Box<dyn std::error::Error>> {
        let args_json = serde_json::to_string(&server.args)?;
        let env_json = serde_json::to_string(&server.env)?;
        let server_type = match server.server_type {
            MCPServerType::Stdio => "stdio",
            MCPServerType::SSE => "sse",
            MCPServerType::HTTP => "http",
        }
        .to_string();
        
        let now = chrono::Utc::now().timestamp_millis();
        let port = server.port.map(|p| p as i64);
        
        if let Some(ref api_key) = server.api_key {
            if !api_key.is_empty() {
                let entry = Entry::new(MCP_KEYRING_SERVICE, &format!("{}_{}", server.id, "api_key"))
                    .map_err(|e| { log::error!("创建密钥链条目失败（详情：{}）", e); "保存 API 密钥失败，请检查系统密钥链权限".to_string() })?;
                entry.set_password(api_key)
                    .map_err(|e| { log::error!("写入密钥链失败（详情：{}）", e); "保存 API 密钥失败，请检查系统密钥链权限".to_string() })?;
            }
        }
        
        let has_api_key_in_keyring = server.api_key.as_ref().map(|k| !k.is_empty()).unwrap_or(false);
        
        self.conn.execute(
            r#"
            INSERT OR REPLACE INTO mcp_servers 
            (id, name, description, server_type, command, args, env, port, url, api_key, enabled, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
            "#,
            rusqlite::params![
                &server.id,
                &server.name,
                &server.description,
                &server_type,
                &server.command,
                &args_json,
                &env_json,
                &port,
                &server.url,
                if has_api_key_in_keyring { Some("__KEYRING__") } else { None },
                &server.enabled,
                &now,
                &now,
            ],
        )?;

        log::info!("MCP server saved: {} (API key stored in keyring)", server.id);
        Ok(())
    }

    fn get_mcp_api_key_from_keyring(server_id: &str) -> Option<String> {
        let entry = Entry::new(MCP_KEYRING_SERVICE, &format!("{}_{}", server_id, "api_key")).ok()?;
        entry.get_password().ok()
    }

    pub fn get_mcp_servers(&self) -> Result<Vec<MCPServer>, Box<dyn std::error::Error>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, name, description, server_type, command, args, env, port, url, api_key, enabled, created_at, updated_at
            FROM mcp_servers 
            ORDER BY name ASC
            "#,
        )?;

        let rows = stmt.query_map([], |row| {
            let server_type_str: String = row.get(3)?;
            let server_type = match server_type_str.as_str() {
                "stdio" => MCPServerType::Stdio,
                "sse" => MCPServerType::SSE,
                "http" => MCPServerType::HTTP,
                _ => MCPServerType::Stdio,
            };
            
            let args_json: String = row.get(5)?;
            let env_json: String = row.get(6)?;
            let api_key_placeholder: Option<String> = row.get(9)?;
            
            let api_key = api_key_placeholder
                .filter(|k| k == "__KEYRING__")
                .and_then(|_| {
                    let id: Result<String, _> = row.get(0);
                    id.ok().and_then(|id_str| Self::get_mcp_api_key_from_keyring(&id_str))
                });
            
            Ok(MCPServer {
                id: row.get(0)?,
                name: row.get(1)?,
                description: row.get(2)?,
                server_type,
                command: row.get(4)?,
                args: serde_json::from_str(&args_json).unwrap_or_default(),
                env: serde_json::from_str(&env_json).unwrap_or_default(),
                port: row.get::<_, Option<i64>>(7)?.map(|p| p as u16),
                url: row.get(8)?,
                api_key,
                enabled: row.get(10)?,
                created_at: row.get(11)?,
                updated_at: row.get(12)?,
            })
        })?;

        let servers: Result<Vec<_>, _> = rows.collect();
        Ok(servers?)
    }

    /**
     * 删除 MCP 服务器配置
     * 
     * @param server_id: 要删除的服务器 ID
     */
    pub fn delete_mcp_server(&self, server_id: &str) -> Result<(), Box<dyn std::error::Error>> {
        if let Ok(entry) = Entry::new(MCP_KEYRING_SERVICE, &format!("{}_{}", server_id, "api_key")) {
            let _ = entry.delete_credential();
        }
        
        self.conn.execute(
            "DELETE FROM mcp_servers WHERE id = ?1",
            [server_id],
        )?;

        log::info!("MCP server deleted: {} (including keyring entry)", server_id);
        Ok(())
    }

}
