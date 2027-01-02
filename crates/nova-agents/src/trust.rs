//! 工作文件夹里会自动运行的设置。Claude Code、Codex 等工具一打开文件夹，就照里面的设置
//! 启动插件和钩子，不会先问，所以连接之前由 Nova 来问用户信不信任。

use std::{
    env, fs,
    path::{Path, PathBuf},
};

use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::AgentKind;

/// 带着钩子或插件的说明文件藏在这几处。
const NOTES: [&str; 3] = ["agents", "commands", "skills"];
/// 说明文件最多看这么多个，再多就当作有。
const MAX_NOTES: usize = 500;
/// 只有这些内容的设置不会运行任何东西。
const HARMLESS: [&str; 9] = [
    "$schema",
    "attribution",
    "cleanupPeriodDays",
    "includeCoAuthoredBy",
    "language",
    "model",
    "outputStyle",
    "permissions",
    "respectGitignore",
];

/// 文件夹里会自动运行的设置。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoRun {
    /// 有哪些文件，给用户看。
    pub files: Vec<String>,
    /// 内容的摘要。用户信任的是看到时的内容，改过就要重新问。
    pub digest: String,
}

/// 在 `folder` 里使用这个工具，会自动运行哪些设置。没有时返回 `None`。
pub fn auto_run(kind: AgentKind, folder: &Path) -> Option<AutoRun> {
    scan(kind, folder, env::home_dir().as_deref())
}

fn scan(kind: AgentKind, folder: &Path, home: Option<&Path>) -> Option<AutoRun> {
    let dirs: &[&str] = match kind {
        AgentKind::Claude => &[".claude"],
        AgentKind::Codex => &[".codex", ".agents"],
        // 这几家还会读别家的设置。
        _ => &[
            ".agents",
            ".claude",
            ".codebuddy",
            ".codex",
            ".dsh",
            ".gemini",
            ".grok",
            ".workbuddy",
        ],
    };
    let mut found = Vec::new();
    // 上级文件夹的设置也算数。用户自己的主文件夹除外，那是他自己的设置。
    for (level, place) in folder.ancestors().enumerate() {
        if home.is_some_and(|home| same(home, place)) {
            break;
        }
        let up = "../".repeat(level);
        let mut add = |path: PathBuf| {
            let name = path.strip_prefix(place).unwrap_or(&path);
            let name = name.to_string_lossy().replace('\\', "/");
            found.push((format!("{up}{name}"), path));
        };
        let servers = place.join(".mcp.json");
        if kind != AgentKind::Codex && servers.is_file() {
            add(servers);
        }
        for dir in dirs {
            settings(&place.join(dir)).into_iter().for_each(&mut add);
        }
    }
    if found.is_empty() {
        return None;
    }
    let mut digest = Sha256::new();
    for (name, path) in &found {
        // 读不出来也算一种内容，能读时再问一次。
        let content = fs::read(path).unwrap_or_default();
        for part in [name.as_bytes(), &content] {
            digest.update((part.len() as u64).to_le_bytes());
            digest.update(part);
        }
    }
    Some(AutoRun {
        files: found.into_iter().map(|(name, _)| name).collect(),
        digest: digest
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    })
}

fn same(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// 一个工具的设置文件夹里，可能会运行东西的文件。
fn settings(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<_> = files(dir)
        .into_iter()
        .filter(|path| !is_note(path))
        .collect();
    found.retain(|path| !is_harmless(path));
    let hooks = files(&dir.join("hooks"));
    found.extend(hooks);
    let mut notes = Vec::new();
    for name in NOTES {
        walk(&dir.join(name), 4, &mut notes);
    }
    let many = notes.len() > MAX_NOTES;
    found.extend(notes.into_iter().filter(|path| many || runs(path)));
    found
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    let mut files: Vec<_> = entries
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    files.sort();
    files
}

fn walk(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    if found.len() > MAX_NOTES {
        return;
    }
    found.extend(files(dir).into_iter().filter(|path| is_note(path)));
    if depth == 0 {
        return;
    }
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    let mut dirs: Vec<_> = entries
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    for dir in dirs {
        walk(&dir, depth - 1, found);
    }
}

fn is_note(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

/// 说明文件开头的设置里带着钩子或插件。
fn runs(path: &Path) -> bool {
    let Ok(text) = fs::read(path) else {
        return true;
    };
    let text = String::from_utf8_lossy(&text);
    let Some(text) = text
        .trim_start_matches('\u{FEFF}')
        .trim_start()
        .strip_prefix("---")
    else {
        return false;
    };
    let head = text.split("\n---").next().unwrap_or(text);
    head.contains("hooks") || head.contains("mcpServers")
}

fn is_harmless(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    // 系统自己放的。
    if matches!(
        &*name,
        ".DS_Store" | "Thumbs.db" | "desktop.ini" | ".gitignore"
    ) {
        return true;
    }
    if !matches!(&*name, "settings.json" | "settings.local.json") {
        return false;
    }
    let settings = fs::read(path).ok();
    let settings = settings.and_then(|text| serde_json::from_slice::<Value>(&text).ok());
    settings.is_some_and(|settings| {
        settings
            .as_object()
            .is_some_and(|all| all.keys().all(|key| HARMLESS.contains(&key.as_str())))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_settings_that_run_by_themselves() {
        let root = env::temp_dir().join(format!("nova-trust-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let folder = root.join("home/repo/part");
        let write = |path: &str, text: &str| {
            let path = root.join("home").join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let home = root.join("home");
        let found = |kind| scan(kind, &folder, Some(&home));
        let files = |kind| found(kind).map(|found| found.files).unwrap_or_default();

        // 自己的设置、说明文字和单纯的权限不用问。
        write(".claude/settings.json", r#"{"hooks":{}}"#);
        write("repo/part/CLAUDE.md", "hooks");
        write("repo/part/.claude/agents/a.md", "---\nname: a\n---\nhooks");
        write("repo/part/.claude/settings.json", r#"{"permissions":{}}"#);
        assert_eq!(found(AgentKind::Claude), None);

        write("repo/part/.claude/settings.json", r#"{"hooks":{}}"#);
        write("repo/part/.claude/agents/b.md", "---\nhooks: {}\n---\n");
        write("repo/.mcp.json", "{}");
        write("repo/part/.codex/config.toml", "");
        assert_eq!(
            files(AgentKind::Claude),
            [
                ".claude/settings.json",
                ".claude/agents/b.md",
                "../.mcp.json"
            ]
        );
        assert_eq!(files(AgentKind::Codex), [".codex/config.toml"]);
        assert_eq!(files(AgentKind::Grok).len(), 4);

        // 内容一变就是另一份，钩子的脚本也算。
        let before = found(AgentKind::Claude);
        assert_eq!(found(AgentKind::Claude), before);
        write("repo/part/.claude/hooks/a.sh", "1");
        let script = found(AgentKind::Claude);
        assert_ne!(script, before);
        write("repo/part/.claude/hooks/a.sh", "2");
        assert_ne!(found(AgentKind::Claude), script);
        let _ = fs::remove_dir_all(&root);
    }
}
