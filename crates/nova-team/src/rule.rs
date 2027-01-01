use std::{
    fs,
    path::{Component, Path, PathBuf},
};

use nova_agents::{ChoiceKind, PermissionChoice, ToolCall, ToolKind};

/// 哪些改文件的请求不用问用户。运行命令等其他操作总是要问。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditRule {
    /// 这个文件夹是副本，里面随便改。
    AllowIn(PathBuf),
    /// 只看不改。
    Refuse,
}

impl EditRule {
    /// 替用户做的选择，`None` 表示要问用户。
    pub fn decide(&self, tool: &ToolCall, choices: &[PermissionChoice]) -> Option<String> {
        let (wanted, matches) = match self {
            Self::AllowIn(dir) => {
                let changed = tool.changes.iter().map(|change| &change.path);
                let mut paths = tool.paths.iter().chain(changed).peekable();
                let edits = matches!(tool.kind, ToolKind::Edit | ToolKind::Delete);
                let fine = edits
                    && tool.command.is_none()
                    && paths.peek().is_some()
                    && paths.all(|path| is_plain_file_in(dir, path));
                (ChoiceKind::AllowOnce, fine)
            }
            Self::Refuse => (
                ChoiceKind::RejectOnce,
                matches!(
                    tool.kind,
                    ToolKind::Edit | ToolKind::Delete | ToolKind::Move
                ),
            ),
        };
        let choice = choices.iter().find(|choice| choice.kind == wanted)?;
        matches.then(|| choice.id.clone())
    }
}

/// 在文件夹里面，也不在 `.claude`、`.git`、`.vscode` 这类文件夹里：改那些会影响工具自己的
/// 权限，或者让别的程序自动运行命令。
fn is_plain_file_in(dir: &Path, path: &str) -> bool {
    let inside = || {
        let full = dir.join(path);
        if full.components().any(|part| part == Component::ParentDir) {
            return None;
        }
        // 链接可能指到外面，所以按真实的位置判断。文件可能还没有建好。
        let exists = full
            .ancestors()
            .find(|at| fs::symlink_metadata(at).is_ok())?;
        let rest = full.strip_prefix(exists).ok()?;
        let mut real = fs::canonicalize(exists).ok()?;
        real.extend(rest);
        let relative = real.strip_prefix(fs::canonicalize(dir).ok()?).ok()?;
        Some(relative.to_path_buf())
    };
    inside().is_some_and(|relative| {
        let mut parts = relative.components().peekable();
        parts.peek().is_some()
            && parts.all(|part| !part.as_os_str().to_string_lossy().starts_with('.'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_only_plain_edits_inside_the_copy() {
        let root = std::env::temp_dir().join(format!("nova-rule-{}", std::process::id()));
        let dir = root.join("copy");
        fs::create_dir_all(&dir).unwrap();
        let choices = [
            ("always", ChoiceKind::AllowAlways),
            ("yes", ChoiceKind::AllowOnce),
            ("no", ChoiceKind::RejectOnce),
        ]
        .map(|(id, kind)| PermissionChoice {
            id: id.into(),
            name: id.into(),
            kind,
        });
        let tool = |kind, paths: &[&str]| ToolCall {
            kind,
            paths: paths.iter().map(|path| path.to_string()).collect(),
            ..Default::default()
        };
        let allow = EditRule::AllowIn(dir.clone());
        let decide = |kind, paths: &[&str]| allow.decide(&tool(kind, paths), &choices);
        let full = dir.join("a/new.txt").to_string_lossy().into_owned();
        assert_eq!(
            decide(ToolKind::Edit, &[&full, "b.txt"]).as_deref(),
            Some("yes")
        );
        for path in [
            "../other",
            "a/../../other",
            ".claude/settings.json",
            "x/.git/config",
            "/etc/hosts",
            "",
        ] {
            assert_eq!(decide(ToolKind::Edit, &["b.txt", path]), None, "{path}");
        }
        assert_eq!(decide(ToolKind::Edit, &[]), None);
        assert_eq!(decide(ToolKind::Execute, &["b.txt"]), None);
        assert_eq!(decide(ToolKind::Move, &["b.txt"]), None);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&root, dir.join("out")).unwrap();
            assert_eq!(decide(ToolKind::Edit, &["out/x"]), None);
        }

        let refuse = |kind| EditRule::Refuse.decide(&tool(kind, &["b.txt"]), &choices);
        assert_eq!(refuse(ToolKind::Edit).as_deref(), Some("no"));
        assert_eq!(refuse(ToolKind::Execute), None);
        fs::remove_dir_all(&root).unwrap();
    }
}
