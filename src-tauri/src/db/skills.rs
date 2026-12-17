// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Skill 的增删查

use super::*;

impl Database {
    /**
     * 保存 Skill 配置 (新建或更新)
     */
    pub fn save_skill(&self, skill: &Skill) -> Result<(), Box<dyn std::error::Error>> {
        let bound_servers_json = serde_json::to_string(&skill.bound_mcp_server_ids)?;
        let resource_files_json = serde_json::to_string(&skill.resource_files)?;

        self.conn.execute(
            r#"
            INSERT OR REPLACE INTO skills
            (id, name, description, instructions, bound_mcp_server_ids, enabled, resource_files, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            "#,
            rusqlite::params![
                &skill.id,
                &skill.name,
                &skill.description,
                &skill.instructions,
                &bound_servers_json,
                &skill.enabled,
                &resource_files_json,
                &skill.created_at,
                &skill.updated_at,
            ],
        )?;

        log::info!("Skill saved: {}", skill.id);
        Ok(())
    }

    /**
     * 获取所有 Skill
     */
    pub fn get_skills(&self) -> Result<Vec<Skill>, Box<dyn std::error::Error>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, name, description, instructions, bound_mcp_server_ids, enabled, resource_files, created_at, updated_at
            FROM skills
            ORDER BY name ASC
            "#,
        )?;

        let rows = stmt.query_map([], |row| {
            let bound_servers_json: String = row.get(4)?;
            let resource_files_json: String = row.get(6)?;

            Ok(Skill {
                id: row.get(0)?,
                name: row.get(1)?,
                description: row.get(2)?,
                instructions: row.get(3)?,
                bound_mcp_server_ids: serde_json::from_str(&bound_servers_json).unwrap_or_default(),
                enabled: row.get(5)?,
                resource_files: serde_json::from_str(&resource_files_json).unwrap_or_default(),
                created_at: row.get(7)?,
                updated_at: row.get(8)?,
            })
        })?;

        let skills: Result<Vec<_>, _> = rows.collect();
        Ok(skills?)
    }

    /**
     * 删除 Skill
     */
    pub fn delete_skill(&self, skill_id: &str) -> Result<(), Box<dyn std::error::Error>> {
        self.conn.execute(
            "DELETE FROM skills WHERE id = ?1",
            [skill_id],
        )?;

        log::info!("Skill deleted: {}", skill_id);
        Ok(())
    }

}
