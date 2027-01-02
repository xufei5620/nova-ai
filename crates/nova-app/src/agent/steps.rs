//! 把工具调用说成大白话，并把连续的步骤合在一起。

use std::{ops::Range, path::Path};

use nova_agents::{Entry, PlanStep, PlanStepStatus, ToolCall, ToolKind, relative_path};
use nova_core::tr;

/// 说明里最多显示的字数，命令和搜索内容可能很长。
const MAX_CHARS: usize = 80;

/// 这一步在做什么。`running` 用“正在”的说法。
pub fn describe(tool: &ToolCall, cwd: &Path, running: bool) -> String {
    let file = files(tool, cwd);
    let target = tool.target.as_deref().map(shorten);
    let (chinese, doing, done, object) = match tool.kind {
        ToolKind::Execute => match tool.note.as_deref().map(shorten) {
            Some(note) => ("运行命令：", "Running: ", "Ran: ", note),
            // Claude Code 刚开始写命令时，标题只有这个词。
            None if tool.command.is_none() && tool.title == "Terminal" => (
                "运行命令",
                "Running a command",
                "Ran a command",
                String::new(),
            ),
            None => {
                let command = tool.command.as_deref().unwrap_or(&tool.title);
                (
                    "运行命令：",
                    "Running ",
                    "Ran ",
                    shorten(unwrap_shell(command)),
                )
            }
        },
        ToolKind::Read if !file.is_empty() => ("读取 ", "Reading ", "Read ", file),
        ToolKind::Edit if !file.is_empty() => {
            let created = tool.changes.iter().all(|change| change.old.is_none());
            if created && !tool.changes.is_empty() {
                ("新建 ", "Creating ", "Created ", file)
            } else {
                ("修改 ", "Editing ", "Edited ", file)
            }
        }
        ToolKind::Delete if !file.is_empty() => ("删除 ", "Deleting ", "Deleted ", file),
        ToolKind::Move if !file.is_empty() => ("移动 ", "Moving ", "Moved ", file),
        ToolKind::Search => match target {
            Some(target) => ("搜索 ", "Searching for ", "Searched for ", target),
            None => (
                "搜索文件",
                "Searching files",
                "Searched files",
                String::new(),
            ),
        },
        ToolKind::Fetch => match target {
            Some(url) if url.contains("://") => ("打开网页 ", "Opening ", "Opened ", url),
            Some(query) => (
                "上网搜索 ",
                "Searching the web for ",
                "Searched the web for ",
                query,
            ),
            None => (
                "访问网络：",
                "Using the network: ",
                "Used the network: ",
                shorten(&tool.title),
            ),
        },
        ToolKind::SwitchMode => (
            "写好计划",
            "Finishing the plan",
            "Finished the plan",
            String::new(),
        ),
        ToolKind::Read if tool.title.starts_with("List files") => (
            "查看文件列表",
            "Listing files",
            "Listed files",
            String::new(),
        ),
        // 认不出的工具用它自己的名字，总比没有强。
        _ => return shorten(&tool.title),
    };
    let now = if running { tr("正在", "") } else { "" };
    let english = if running { doing } else { done };
    let verb = if in_english() { english } else { chinese };
    format!("{now}{verb}{object}")
}

/// Codex 的命令外面包着 `bash -lc '…'` 或 `powershell.exe -Command '…'`，标题里只留里面的。
/// 审批时仍然显示完整的命令。
fn unwrap_shell(command: &str) -> &str {
    let wrapped = [" -lc ", " -c ", " -Command "].iter().find_map(|flag| {
        let (shell, inner) = command.split_once(flag)?;
        let shell = shell.to_lowercase();
        let known = ["sh", "powershell", "pwsh"]
            .iter()
            .any(|name| shell.contains(name));
        (known && !shell.contains(['|', ';', '&'])).then_some(inner.trim())
    });
    let Some(inner) = wrapped else {
        return command;
    };
    let quoted = ['\'', '"']
        .iter()
        .find_map(|quote| inner.strip_prefix(*quote)?.strip_suffix(*quote));
    quoted.unwrap_or(inner)
}

fn in_english() -> bool {
    !tr("", "English").is_empty()
}

/// 第一个文件的名字，多于一个时加上个数。
fn files(tool: &ToolCall, cwd: &Path) -> String {
    let changed: Vec<_> = tool.changes.iter().map(|change| &change.path).collect();
    let paths = if changed.is_empty() {
        tool.paths.iter().collect()
    } else {
        changed
    };
    let Some(first) = paths.first() else {
        return String::new();
    };
    let first = relative_path(first, cwd);
    match paths.len() {
        1 => first,
        count => format!(
            "{first} {} {count} {}",
            tr("等", "and others,"),
            tr("个文件", "files")
        ),
    }
}

/// 只留第一行，并限制长度。
fn shorten(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or_default();
    let mut short: String = line.chars().take(MAX_CHARS).collect();
    if short.len() < text.trim().len() {
        short.push('…');
    }
    short
}

/// 这一项属于步骤，和相邻的步骤合在一起显示。
fn is_step(entry: &Entry) -> bool {
    matches!(
        entry,
        Entry::Tool(_) | Entry::Thought { .. } | Entry::Plan { .. }
    )
}

/// `index` 所在的那一组连续步骤。不是步骤时返回 `None`。
pub fn group(entries: &[Entry], index: usize) -> Option<Range<usize>> {
    if !entries.get(index).is_some_and(is_step) {
        return None;
    }
    let before = entries[..index].iter().rev().take_while(|e| is_step(e));
    let after = entries[index..].iter().take_while(|e| is_step(e));
    Some(index - before.count()..index + after.count())
}

/// 一组步骤的概括，例如“读取 3 个文件，运行 1 个命令”。没有做完的步骤时为空。
pub fn summary(entries: &[Entry]) -> String {
    let mut counts = [0usize; 6];
    for entry in entries {
        if let Entry::Tool(tool) = entry
            && tool.is_finished()
        {
            let index = match tool.kind {
                ToolKind::Read => 0,
                ToolKind::Search => 1,
                ToolKind::Edit | ToolKind::Delete | ToolKind::Move => 2,
                ToolKind::Execute => 3,
                ToolKind::Fetch => 4,
                _ => 5,
            };
            counts[index] += tool.changes.len().max(1);
        }
    }
    let phrases = [
        (tr("读取 ", "read "), tr(" 次", "")),
        (tr("搜索 ", "searched "), tr(" 次", "")),
        (tr("修改文件 ", "edited "), tr(" 次", "")),
        (tr("运行 ", "ran "), tr(" 个命令", "")),
        (tr("上网 ", "used the web "), tr(" 次", "")),
        (tr("其他 ", "other "), tr(" 步", "")),
    ];
    counts
        .into_iter()
        .zip(phrases)
        .filter(|(count, _)| *count > 0)
        .map(|(count, (before, after))| format!("{before}{count}{after}"))
        .collect::<Vec<_>>()
        .join(tr("，", ", "))
}

/// 思考过程。Codex 把每段标题写成粗体，前后两段可能直接连在一起，这里分开。
pub fn thought(text: &str) -> String {
    text.trim().replace("****", "**\n\n**")
}

/// 现在正在做什么。
pub fn activity(entries: &[Entry], cwd: &Path) -> String {
    let running = entries.iter().rev().find_map(|entry| match entry {
        Entry::Tool(tool) if !tool.is_finished() => Some(describe(tool, cwd, true)),
        _ => None,
    });
    running.unwrap_or_else(|| match entries.last() {
        Some(Entry::Text { .. }) => tr("正在写回复", "Writing").into(),
        _ => tr("正在思考", "Thinking").into(),
    })
}

/// 做完了几步，一共几步，现在是哪一步。
pub fn progress(steps: &[PlanStep]) -> (usize, usize, Option<&str>) {
    let done = steps
        .iter()
        .filter(|step| step.status == PlanStepStatus::Completed)
        .count();
    let current = steps
        .iter()
        .find(|step| step.status == PlanStepStatus::InProgress)
        .or_else(|| steps.iter().find(|s| s.status == PlanStepStatus::Pending));
    (done, steps.len(), current.map(|step| step.content.as_str()))
}

/// 用时，例如“1 分 20 秒”。
pub fn duration(seconds: u64) -> String {
    let (minutes, rest) = (seconds / 60, seconds % 60);
    if minutes == 0 {
        format!("{rest} {}", tr("秒", "s"))
    } else {
        format!("{minutes} {} {rest} {}", tr("分", "min"), tr("秒", "s"))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use nova_agents::{Entry, FileChange, ToolCall, ToolKind, ToolStatus};

    use super::{activity, describe, duration, group, summary, thought};

    fn tool(kind: ToolKind, status: ToolStatus) -> ToolCall {
        ToolCall {
            kind,
            status,
            title: "Title".into(),
            ..Default::default()
        }
    }

    #[test]
    fn says_what_each_step_does() {
        let cwd = Path::new("/w");
        let mut read = tool(ToolKind::Read, ToolStatus::InProgress);
        read.paths = vec!["/w/src/main.py".into()];
        assert_eq!(describe(&read, cwd, true), "正在读取 src/main.py");
        read.paths.push("/w/b".into());
        assert_eq!(describe(&read, cwd, false), "读取 src/main.py 等 2 个文件");

        let mut run = tool(ToolKind::Execute, ToolStatus::Completed);
        run.command = Some("npm test\necho".into());
        assert_eq!(describe(&run, cwd, false), "运行命令：npm test…");
        for command in [
            "/bin/bash -lc 'npm test'",
            "\"C:\\\\PowerShell\\\\powershell.exe\" -Command \"npm test\"",
        ] {
            run.command = Some(command.into());
            assert_eq!(describe(&run, cwd, false), "运行命令：npm test");
        }
        run.note = Some("检查有没有写错".into());
        assert_eq!(describe(&run, cwd, false), "运行命令：检查有没有写错");

        let mut edit = tool(ToolKind::Edit, ToolStatus::Completed);
        edit.changes = vec![FileChange {
            path: "/w/a".into(),
            old: None,
            new: String::new(),
        }];
        assert_eq!(describe(&edit, cwd, false), "新建 a");
        assert_eq!(
            describe(&tool(ToolKind::Other, ToolStatus::Completed), cwd, false),
            "Title"
        );
    }

    #[test]
    fn groups_steps_between_replies() {
        let text = || Entry::Text { text: "话".into() };
        let step = |kind, status| Entry::Tool(tool(kind, status));
        let entries = [
            text(),
            step(ToolKind::Read, ToolStatus::Completed),
            Entry::Thought { text: "想".into() },
            step(ToolKind::Read, ToolStatus::Failed),
            step(ToolKind::Execute, ToolStatus::InProgress),
            text(),
            step(ToolKind::Execute, ToolStatus::Completed),
        ];
        assert_eq!(group(&entries, 0), None);
        for index in 1..5 {
            assert_eq!(group(&entries, index), Some(1..5));
        }
        assert_eq!(group(&entries, 6), Some(6..7));
        assert_eq!(summary(&entries[1..5]), "读取 2 次");
        assert!(activity(&entries[..5], Path::new("/w")).starts_with("正在运行"));
        assert_eq!(activity(&entries[..1], Path::new("/w")), "正在写回复");
        assert_eq!(activity(&[], Path::new("/w")), "正在思考");
    }

    #[test]
    fn separates_thoughts() {
        assert_eq!(thought("**A****B**\n"), "**A**\n\n**B**");
    }

    #[test]
    fn shows_minutes_only_when_needed() {
        assert_eq!(duration(5), "5 秒");
        assert_eq!(duration(80), "1 分 20 秒");
    }
}
