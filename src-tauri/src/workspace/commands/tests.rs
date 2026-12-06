// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

#[cfg(test)]
mod danger_classifier_tests {
    use super::is_dangerous_tool;

    #[test]
    fn flags_destructive_and_execution_tools() {
        assert!(is_dangerous_tool("delete_file", "Delete a file from disk"));
        assert!(is_dangerous_tool("shell_exec", "Run an arbitrary shell command"));
        assert!(is_dangerous_tool("write_file", "写入文件内容"));
        assert!(is_dangerous_tool("rm_dir", "递归删除目录"));
        assert!(is_dangerous_tool("format_disk", "格式化磁盘分区"));
    }

    #[test]
    fn leaves_read_only_tools_unflagged() {
        assert!(!is_dangerous_tool("list_files", "列出目录下的文件"));
        assert!(!is_dangerous_tool("search_web", "Search the web for a query"));
        assert!(!is_dangerous_tool("get_weather", "查询天气预报"));
        assert!(!is_dangerous_tool("read_file", "读取文件内容"));
    }

    #[test]
    fn word_boundary_avoids_substring_false_positives() {
        // "skill" 里包含 "kill"、"commands" 里包含 "command"——整词匹配后
        // 这些不该再被误判成危险工具。
        assert!(!is_dangerous_tool("list_skills", "List all available skills"));
        assert!(!is_dangerous_tool("get_commands_help", "Show available commands reference"));
        // 但下划线/空格分隔的真实危险动词照常命中。
        assert!(is_dangerous_tool("kill_process", "Kill a running process by pid"));
        assert!(is_dangerous_tool("run_command", "Run a shell command"));
    }
}

#[cfg(test)]
mod forced_finalization_tests {
    use super::{raw_blocks_to_replay, require_forced_final_text};
    use crate::llm::{PendingToolCall, TurnOutcome, TurnResult, TurnThinking};

    #[test]
    fn accepts_non_empty_forced_final_text() {
        let result = require_forced_final_text(Ok(TurnResult { outcome: TurnOutcome::Text("完成".to_string()), thinking: TurnThinking::default(), stop_reason: None }));
        let (text, thinking) = result.expect("非空文字应该通过");
        assert_eq!(text, "完成");
        assert!(thinking.is_empty());
    }

    #[test]
    fn rejects_silent_or_invalid_forced_final_results() {
        assert!(require_forced_final_text(Ok(TurnResult { outcome: TurnOutcome::Text("  ".to_string()), thinking: TurnThinking::default(), stop_reason: None })).is_err());
        assert!(require_forced_final_text(Ok(TurnResult { outcome: TurnOutcome::ToolCalls(vec![PendingToolCall {
            id: "unexpected".to_string(),
            name: "unused".to_string(),
            arguments: serde_json::json!({}),
        }]), thinking: TurnThinking::default(), stop_reason: None }))
        .is_err());
        assert!(require_forced_final_text(Err("timeout".to_string())).is_err());
    }

    #[test]
    fn agent_tool_round_only_replays_raw_blocks_when_the_switch_is_on() {
        // 开关关着时不能把模型原始 content 块（含思考块）回放回去：思考照常
        // 落库，但不该进请求——否则开关就形同虚设。
        let thinking = TurnThinking {
            text: Some("想过".to_string()),
            blocks: vec![serde_json::json!({"type": "thinking", "thinking": "想过", "signature": "s"})],
            raw_blocks: Some(vec![
                serde_json::json!({"type": "thinking", "thinking": "想过", "signature": "s"}),
                serde_json::json!({"type": "tool_use", "id": "call_1", "name": "t", "input": {}}),
            ]),
        };
        assert!(raw_blocks_to_replay(&thinking, true).is_some(), "开关开着才回放原始块");
        assert!(raw_blocks_to_replay(&thinking, false).is_none(), "开关关着必须回放 None");

        // 拿不到原始块（比如非 Anthropic 服务商）时也是 None
        let no_raw = TurnThinking { raw_blocks: None, ..thinking.clone() };
        assert!(raw_blocks_to_replay(&no_raw, true).is_none());

        // 空数组等同于没有
        let empty_raw = TurnThinking { raw_blocks: Some(vec![]), ..thinking };
        assert!(raw_blocks_to_replay(&empty_raw, true).is_none());
    }
}
