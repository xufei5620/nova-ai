//! 存文件时补上后缀：Windows 的保存窗口不会自己补，没有后缀的文件双击打不开。

use std::path::PathBuf;

/// 用户自己写的这些后缀照用。
const KNOWN: [&str; 14] = [
    "md", "markdown", "txt", "svg", "png", "jpg", "jpeg", "webp", "gif", "pdf", "mp4", "webm",
    "skill", "zip",
];

/// 名字没带后缀时补上 `extension`。补完和已有的文件重名时另起名字：
/// 保存窗口只问过要不要覆盖没补后缀的那个。
pub fn with_extension(path: PathBuf, extension: &str) -> PathBuf {
    let given = path
        .extension()
        .map(|end| end.to_string_lossy().to_lowercase());
    if given.is_some_and(|end| end == extension || KNOWN.contains(&end.as_str())) {
        return path;
    }
    let Some(name) = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
    else {
        return path;
    };
    let named = |tail: &str| path.with_file_name(format!("{name}{tail}.{extension}"));
    let first = named("");
    if !first.exists() {
        return first;
    }
    (2..)
        .map(|number| named(&format!(" ({number})")))
        .find(|path| !path.exists())
        .unwrap_or(first)
}

#[cfg(test)]
mod tests {
    use super::with_extension;

    #[test]
    fn adds_a_missing_extension_without_replacing_a_file() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let named = |name: &str| {
            let path = with_extension(dir.join(name), "md");
            path.file_name().unwrap().to_string_lossy().into_owned()
        };
        assert_eq!(named("结果"), "结果.md");
        assert_eq!(named("论文 1.2"), "论文 1.2.md");
        assert_eq!(named("结果.MD"), "结果.MD");
        assert_eq!(named("结果.txt"), "结果.txt");
        std::fs::write(dir.join("结果.md"), "旧的").unwrap();
        assert_eq!(named("结果"), "结果 (2).md");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
