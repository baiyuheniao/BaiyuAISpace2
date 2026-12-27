// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ?????????????


/// "这个 MCP 工具一旦用错真的会造成实质损害"的关键词启发式判断——对工具的
/// 名字和描述做匹配（不区分大小写，子串匹配）。刻意只覆盖破坏性/修改性/
/// 执行类动词，不包括只读的（list/get/search/query/read/fetch 之类）——
/// 那些继续自动放行，不然审批门就会变成一堆没人真的会看、只会无脑点"同意"
/// 的噪音。中英文动词都收录了，因为 MCP 工具描述两种语言都可能出现。
pub(crate) const DANGEROUS_TOOL_KEYWORDS: &[&str] = &[
    "delete", "remove", "drop", "truncate", "wipe", "format", "destroy", "purge",
    "kill", "terminate", "uninstall", "shutdown", "reboot",
    "exec", "execute", "eval", "shell", "command", "spawn", "subprocess", "run_code", "runcode",
    "write", "overwrite", "modify", "move", "rename", "chmod", "chown",
    "删除", "移除", "清空", "格式化", "销毁", "卸载", "关机", "重启",
    "执行命令", "执行代码", "运行命令", "运行代码", "写入", "覆盖", "修改文件", "移动文件", "重命名",
];

pub(crate) fn is_dangerous_tool(name: &str, description: &str) -> bool {
    let haystack = format!("{} {}", name, description).to_lowercase();
    DANGEROUS_TOOL_KEYWORDS.iter().any(|kw| {
        if kw.is_ascii() {
            // 英文关键词要求整词命中："skill" 不该因为包含 "kill" 被拦下，
            // "commands" 也不该被 "command" 误伤。下划线/连字符/空格/中文
            // 字符都算词边界，所以 "kill_process"、"write_file" 照常命中。
            contains_ascii_word(&haystack, kw)
        } else {
            // 中文没有词边界可言，维持子串匹配。
            haystack.contains(kw)
        }
    })
}

pub(crate) fn contains_ascii_word(haystack: &str, word: &str) -> bool {
    let bytes = haystack.as_bytes();
    haystack.match_indices(word).any(|(pos, _)| {
        let before_ok = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric();
        let end = pos + word.len();
        let after_ok = end >= bytes.len() || !bytes[end].is_ascii_alphanumeric();
        before_ok && after_ok
    })
}
