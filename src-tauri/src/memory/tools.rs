// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//! 暴露给模型的记忆工具（memory 相关 function calling）

use super::*;

pub fn tool_defs() -> Vec<MCPTool> {
    [
        ("memory_search","检索当前会话、工作空间及用户全局记忆。返回来源、时间和过时标记；仅明确查询后台建议时设置 include_dreams。",json!({"query":{"type":"string"},"include_dreams":{"type":"boolean"}}),vec!["query"]),
        ("memory_remember","保存值得长期复用的偏好、约束、决策或经验；不得保存凭据或把推测当事实。user 是跨所有场景共享，workspace 是当前场景，session 仅当前会话。",json!({"content":{"type":"string"},"scope":{"type":"string","enum":["user","workspace","session"]}}),vec!["content","scope"]),
        ("memory_forget","按准确 ID 遗忘当前可访问的记忆，仅在用户要求遗忘时使用；不会删除原始聊天记录。",json!({"id":{"type":"string"}}),vec!["id"]),
    ].into_iter().map(|(name,description,properties,required)| MCPTool {server_id:"memory".into(),server_name:"分层记忆".into(),name:name.into(),description:description.into(),input_schema:json!({"type":"object","properties":properties,"required":required})}).collect()
}
pub async fn execute(app: &AppHandle, ctx: &Context, name: &str, input: &Value) -> Value {
    let result: Result<Value, String> = async {
        let state = app.state::<MemoryState>();
        if !state.settings().enabled {
            return Err("记忆已关闭".into());
        }
        match name {
            "memory_search" => Ok(json!(
                search(
                    app,
                    ctx,
                    input["query"].as_str().unwrap_or(""),
                    input["include_dreams"].as_bool().unwrap_or(false)
                )
                .await?
            )),
            "memory_remember" => {
                let content = input["content"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty() && s.len() <= 64000)
                    .ok_or("记忆正文不能为空且不能超过 64 KiB")?;
                let scope = input["scope"].as_str().ok_or("缺少范围")?;
                let owner = ctx.owner(scope)?;
                let id = uuid::Uuid::new_v4().to_string();
                state.put(Entry {
                    id: id.clone(),
                    scope: scope.into(),
                    owner: owner.into(),
                    kind: "note".into(),
                    content: content.into(),
                    source: ctx.session.clone(),
                    updated_at: now(),
                    confirmed: false,
                })?;
                Ok(json!({"id":id,"saved":true,"confirmed":false}))
            }
            "memory_forget" => {
                let id = input["id"].as_str().ok_or("缺少记忆 ID")?;
                if !state
                    .entries()?
                    .iter()
                    .any(|e| e.id == id && ctx.permits(e))
                {
                    return Err("记忆不存在或不属于当前范围".into());
                }
                Ok(json!({"forgotten":state.forget(&[id.to_string()])?}))
            }
            _ => Err("未知记忆工具".into()),
        }
    }
    .await;
    result.unwrap_or_else(|e| json!({"error":e}))
}
