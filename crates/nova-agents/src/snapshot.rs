use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use nova_core::tr;

use crate::process;

const TIMEOUT: Duration = Duration::from_secs(120);

/// 记录工作文件夹某一刻的内容，用来找出之后的全部改动，包括命令改的文件。
///
/// 借用 Git 的存储格式，但索引和内容都放在应用自己的文件夹里，不碰用户仓库的暂存区、
/// 提交和分支。文件夹本身不必是 Git 仓库；`.gitignore` 里的文件不记录。
#[derive(Debug, Clone)]
pub struct Snapshot {
    store: PathBuf,
    cwd: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotError {
    /// 电脑上没有 Git。
    GitMissing,
    Failed(String),
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GitMissing => f.write_str(tr(
                "没有找到 Git，不能汇总改动",
                "Git was not found, so changes cannot be collected",
            )),
            Self::Failed(reason) => f.write_str(reason),
        }
    }
}

impl From<io::Error> for SnapshotError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::NotFound => Self::GitMissing,
            _ => Self::Failed(error.to_string()),
        }
    }
}

type Result<T> = std::result::Result<T, SnapshotError>;

impl Snapshot {
    /// `store` 是这个会话专用的文件夹。
    pub fn new(store: PathBuf, cwd: PathBuf) -> Self {
        Self { store, cwd }
    }

    fn git(&self) -> Command {
        let mut command = Command::new("git");
        command
            .args(["-c", "core.fsmonitor=false", "-c", "core.quotepath=false"])
            .args(["-c", "core.autocrlf=false", "-c", "core.safecrlf=false"])
            .args(["-c", "core.longpaths=true", "-c", "gc.auto=0"])
            .env("GIT_DIR", &self.store)
            .env("GIT_WORK_TREE", &self.cwd)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_OBJECT_DIRECTORY")
            .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
            .current_dir(&self.cwd);
        command
    }

    fn run(&self, args: &[&str]) -> Result<String> {
        let output = process::run(self.git().args(args), TIMEOUT)?;
        if !output.status.success() {
            return Err(SnapshotError::Failed(
                String::from_utf8_lossy(&output.stderr).trim().to_string(),
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// 记录当前内容，返回它的编号。
    pub fn take(&self) -> Result<String> {
        if !self.store.join("HEAD").is_file() {
            fs::create_dir_all(&self.store)?;
            let mut command = Command::new("git");
            command.args(["init", "--quiet", "--bare"]).arg(&self.store);
            let output = process::run(&mut command, TIMEOUT)?;
            if !output.status.success() {
                let text = String::from_utf8_lossy(&output.stderr).trim().to_string();
                return Err(SnapshotError::Failed(text));
            }
            // 按原始字节记录和恢复：不换行尾，也不运行仓库配置的过滤程序。
            fs::create_dir_all(self.store.join("info"))?;
            fs::write(
                self.store.join("info/attributes"),
                "* -text -ident !filter !working-tree-encoding\n",
            )?;
        }
        // 读不了的文件（例如被别的程序占用）跳过，不影响其余文件。
        let added = self.run(&["add", "--all", "--ignore-errors", "--", "."]);
        let tree = self.run(&["write-tree"])?.trim().to_string();
        match added {
            Err(error) if self.run(&["ls-files"])?.is_empty() => Err(error),
            _ => Ok(tree),
        }
    }

    /// 两次记录之间的差异，统一差异格式。
    pub fn diff(&self, from: &str, to: &str) -> Result<String> {
        self.run(&[
            "diff-tree",
            "-r",
            "-p",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            from,
            to,
        ])
    }

    /// 把一个文件恢复成 `tree` 里的内容。当时不存在的文件会被删除。
    pub fn restore(&self, tree: &str, path: &str) -> Result<()> {
        let relative = Path::new(path);
        let inside = relative
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)));
        if !inside {
            return Err(SnapshotError::Failed(format!("{path}?")));
        }
        let listed = self.run(&["ls-tree", "--name-only", tree, "--", &literal(path)])?;
        if listed.is_empty() {
            return match fs::remove_file(self.cwd.join(relative)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    Err(SnapshotError::Failed(error.to_string()))
                }
                _ => Ok(()),
            };
        }
        self.run(&["checkout", "--quiet", tree, "--", &literal(path)])?;
        Ok(())
    }

    /// 删除这个会话的全部记录。
    pub fn remove(store: &Path) -> io::Result<()> {
        match fs::remove_dir_all(store) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

/// 文件名里的 `*`、`[` 等字符按字面处理。
fn literal(path: &str) -> String {
    format!(":(literal){path}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nova-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("work")).unwrap();
        dir
    }

    #[test]
    fn finds_and_restores_every_change() {
        let dir = folder("snapshot");
        let work = dir.join("work");
        fs::write(work.join(".gitattributes"), "* text=auto eol=lf filter=x\n").unwrap();
        fs::write(work.join(".gitignore"), "skip\n").unwrap();
        fs::write(work.join("改 [1].txt"), "一\r\n二\r\n").unwrap();
        fs::write(work.join("删.txt"), "在\n").unwrap();
        let snapshot = Snapshot::new(dir.join("store"), work.clone());
        let before = snapshot.take().unwrap();
        assert_eq!(snapshot.take().unwrap(), before, "没有改动时编号不变");

        fs::write(work.join("改 [1].txt"), "一\r\n三\r\n").unwrap();
        fs::remove_file(work.join("删.txt")).unwrap();
        fs::write(work.join("新.txt"), "新\n").unwrap();
        fs::write(work.join("skip"), "x").unwrap();
        let after = snapshot.take().unwrap();
        let diff = snapshot.diff(&before, &after).unwrap();
        assert!(diff.contains("-二") && diff.contains("+三") && diff.contains("+新"));
        assert!(diff.contains("-在") && !diff.contains("skip"), "{diff}");

        for path in ["改 [1].txt", "删.txt", "新.txt"] {
            snapshot.restore(&before, path).unwrap();
        }
        assert_eq!(snapshot.take().unwrap(), before);
        assert_eq!(
            fs::read(work.join("改 [1].txt")).unwrap(),
            "一\r\n二\r\n".as_bytes()
        );
        assert!(!work.join("新.txt").exists());
        assert!(snapshot.restore(&before, "../store/HEAD").is_err());
        assert!(!work.join(".git").exists());

        Snapshot::remove(&dir.join("store")).unwrap();
        Snapshot::remove(&dir.join("store")).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn leaves_the_users_repository_alone() {
        let dir = folder("repository");
        let work = dir.join("work");
        let git = |args: &[&str]| {
            let output = Command::new("git").args(args).current_dir(&work).output();
            String::from_utf8(output.unwrap().stdout).unwrap()
        };
        git(&["init", "--quiet"]);
        fs::write(work.join("a"), "1\n").unwrap();
        let snapshot = Snapshot::new(dir.join("store"), work.clone());
        let before = snapshot.take().unwrap();
        fs::write(work.join("a"), "2\n").unwrap();
        let after = snapshot.take().unwrap();
        assert!(snapshot.diff(&before, &after).unwrap().contains("+2"));
        assert_eq!(git(&["status", "--porcelain"]), "?? a\n");
        fs::remove_dir_all(&dir).unwrap();
    }
}
