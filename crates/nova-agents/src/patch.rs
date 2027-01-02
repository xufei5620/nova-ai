use std::{fs, path::Path, time::Duration};

use similar::TextDiff;

use crate::FileChange;

/// 显示用的路径：在工作文件夹里就用相对路径，统一成正斜杠。
pub fn relative_path(path: &str, cwd: &Path) -> String {
    let shown = Path::new(path).strip_prefix(cwd).map_or_else(
        |_| path.to_string(),
        |relative| relative.to_string_lossy().into_owned(),
    );
    shown.replace('\\', "/")
}

/// 超过这个大小的文件不为预览读取。
const MAX_PREVIEW: u64 = 2 * 1024 * 1024;

/// 审批前把修改补成整个文件的前后对比，行号和上下文才准确。
///
/// 智能体有时只给出被替换的片段，覆盖已有文件时也可能不说明。会读硬盘，不要在界面线程上调用。
pub fn preview_change(change: &FileChange) -> FileChange {
    let path = Path::new(&change.path);
    let small = fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_PREVIEW);
    let Some(current) = small.then(|| fs::read_to_string(path).ok()).flatten() else {
        return change.clone();
    };
    let current = if current.contains("\r\n") && !change.new.contains("\r\n") {
        current.replace("\r\n", "\n")
    } else {
        current
    };
    let new = match change.old.as_deref() {
        None => change.new.clone(),
        Some(old) if !old.is_empty() && current.matches(old).count() == 1 => {
            current.replacen(old, &change.new, 1)
        }
        Some(_) => return change.clone(),
    };
    FileChange {
        path: change.path.clone(),
        old: Some(current),
        new,
    }
}

/// 把一处修改转成统一差异格式。内容没有变化时返回 `None`。
pub fn file_patch(change: &FileChange, cwd: &Path) -> Option<String> {
    let old = change.old.as_deref().unwrap_or_default();
    if change.old.is_some() && old == change.new {
        return None;
    }
    let path = relative_path(&change.path, cwd);
    let path = path.trim_start_matches('/');
    let from = match change.old {
        Some(_) => quoted("a", path),
        None => "/dev/null".into(),
    };
    let diff = TextDiff::from_lines(old, &change.new);
    let text = diff
        .unified_diff()
        .context_radius(3)
        .header(&from, &quoted("b", path))
        .to_string();
    (!text.is_empty()).then_some(text)
}

/// 更大的文件不逐行对比，只说明有变化。
pub(crate) const MAX_DIFF: usize = 4 * 1024 * 1024;
/// 对比一个文件最多花的时间，超过后给出较粗的结果。
pub(crate) const DIFF_TIMEOUT: Duration = Duration::from_secs(2);

/// 一个文件在两次记录之间的差异，Git 的格式。外层 `None` 表示文件不存在，
/// 里层 `None` 表示没有保存内容。
pub(crate) fn git_patch(
    path: &str,
    old: Option<&Option<Vec<u8>>>,
    new: Option<&Option<Vec<u8>>>,
) -> String {
    let (from, to) = (quoted("a", path), quoted("b", path));
    let mut patch = format!("diff --git {from} {to}\n");
    if old.is_none() {
        patch.push_str("new file mode 100644\n");
    } else if new.is_none() {
        patch.push_str("deleted file mode 100644\n");
    }
    let from = if old.is_some() { &from } else { "/dev/null" };
    let to = if new.is_some() { &to } else { "/dev/null" };
    let text = |side: Option<&Option<Vec<u8>>>| match side {
        None => Some(String::new()),
        Some(Some(data)) if data.len() <= MAX_DIFF && !data.contains(&0) => {
            Some(String::from_utf8_lossy(data).into_owned())
        }
        Some(_) => None,
    };
    match (text(old), text(new)) {
        (Some(old), Some(new)) => {
            let diff = TextDiff::configure()
                .timeout(DIFF_TIMEOUT)
                .diff_lines(&old, &new);
            let hunks = diff
                .unified_diff()
                .context_radius(3)
                .header(from, to)
                .to_string();
            patch.push_str(&hunks);
        }
        _ => patch.push_str(&format!("Binary files {from} and {to} differ\n")),
    }
    patch
}

/// 带引号、反斜杠或控制字符的路径按 Git 的规则转义。
fn quoted(side: &str, path: &str) -> String {
    let full = format!("{side}/{path}");
    if full.contains(['"', '\\']) || full.contains(char::is_control) {
        format!("{full:?}")
    } else {
        full
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(path: &str, old: Option<&str>, new: &str) -> FileChange {
        FileChange {
            path: path.into(),
            old: old.map(Into::into),
            new: new.into(),
        }
    }

    #[test]
    fn makes_patches_for_new_and_changed_files() {
        let cwd = Path::new("/work");
        let patch = file_patch(&change("/work/src/a.rs", Some("一\n二\n"), "一\n三\n"), cwd);
        assert_eq!(
            patch.unwrap(),
            "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,2 +1,2 @@\n 一\n-二\n+三\n"
        );
        let patch = file_patch(&change("/work/新.txt", None, "x\n"), cwd).unwrap();
        assert!(patch.starts_with("--- /dev/null\n+++ b/新.txt\n@@ -0,0 +1 @@\n+x\n"));
        assert_eq!(file_patch(&change("/work/a", Some("x"), "x"), cwd), None);
    }

    #[test]
    fn previews_use_the_file_on_disk() {
        let path = std::env::temp_dir().join(format!("nova-preview-{}", std::process::id()));
        fs::write(&path, "一\r\n二\r\n三\r\n").unwrap();
        let name = path.to_str().unwrap();
        let preview = preview_change(&change(name, Some("二"), "2"));
        assert_eq!(preview.old.as_deref(), Some("一\n二\n三\n"));
        assert_eq!(preview.new, "一\n2\n三\n");
        // 声称新建、其实会覆盖的文件要显示原来的内容。
        let preview = preview_change(&change(name, None, "x"));
        assert!(preview.old.is_some());
        let unknown = change(name, Some("没有"), "x");
        assert_eq!(preview_change(&unknown), unknown);
        fs::remove_file(&path).unwrap();
        let new = change(name, None, "x");
        assert_eq!(preview_change(&new), new);
    }

    #[test]
    fn keeps_paths_outside_the_folder() {
        assert_eq!(
            relative_path("/etc/hosts", Path::new("/work")),
            "/etc/hosts"
        );
    }
}
