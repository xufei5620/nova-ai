//! 每个人一份副本，做完合到“结果”里，用户同意后才放进他的文件夹。
//! 这些方法都会读写硬盘，不要在界面线程上调用，也不要同时调用两个。

use std::{
    fs, io,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use nova_agents::{Snapshot, SnapshotError};
use nova_core::tr;
use serde::{Deserialize, Serialize};

use crate::prompt::PATCH_FILE;

type Result<T> = std::result::Result<T, SnapshotError>;

/// 一次协作用到的文件夹。所有内容存在同一个地方，相同的文件只存一份。
#[derive(Debug, Clone)]
pub struct Disk {
    copies: PathBuf,
    store: PathBuf,
    user: Snapshot,
    result: Snapshot,
}

/// 合并一个人的改动之后的情况。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeOutcome {
    /// 这份副本以后从哪里开始算新的改动。
    pub base: String,
    /// 两边都改过的文件。这时还没有合进结果，别人的改动已经放进他的副本，等他处理。
    pub conflicts: Vec<String>,
    /// 太大，没能带过来的文件。
    pub skipped: Vec<String>,
    /// 结果和 `start` 相比有没有差别。
    pub changed: bool,
}

/// 用户自己也改过同样的文件时，用哪一份。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    Mine,
    Theirs,
}

/// 已经放进用户文件夹的一次改动，可以撤回。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Applied {
    before: String,
    after: String,
    /// 放进去之前和之后，对比结果用的起点。
    pub old_base: String,
    pub base: String,
}

/// 撤回的情况。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Undone {
    /// 放进去之后用户又改过的文件，没有动。
    pub kept: Vec<String>,
}

impl Disk {
    /// `copies` 放副本，`store` 放记录的内容，两个都只给这一次协作用。
    pub fn new(copies: PathBuf, store: PathBuf, folder: PathBuf) -> Self {
        let result = copies.join("result");
        Self {
            user: Snapshot::new(store.clone(), folder).named("folder"),
            result: Snapshot::new(store.clone(), result).named("result"),
            copies,
            store,
        }
    }

    /// 结果所在的文件夹。
    pub fn result_folder(&self) -> PathBuf {
        self.copies.join("result")
    }

    pub fn result(&self) -> &Snapshot {
        &self.result
    }

    /// 第 `index` 个人的副本。
    pub fn copy_folder(&self, index: usize) -> PathBuf {
        self.copies.join((index + 1).to_string())
    }

    /// 去掉话里指向某一份副本的完整路径。每个人的副本位置不同，照着写会写到别人那里。
    pub fn without_copy_paths(&self, text: &str) -> String {
        let is_separator = |c: char| c == '/' || c == '\\';
        let native = self.copies.to_string_lossy().into_owned();
        let mut text = text.to_string();
        for copies in [native.replace('\\', "/"), native] {
            let mut clean = String::new();
            let mut rest = text.as_str();
            while let Some(at) = rest.find(&copies) {
                let after = &rest[at + copies.len()..];
                let name = after.strip_prefix(is_separator).unwrap_or_default();
                let end = name.find(|c: char| !c.is_ascii_alphanumeric());
                let (name, inside) = name.split_at(end.unwrap_or(name.len()));
                if name != "result" && name.parse::<usize>().is_err() {
                    clean.push_str(&rest[..at + copies.len()]);
                    rest = after;
                    continue;
                }
                clean.push_str(&rest[..at]);
                rest = match inside.strip_prefix(is_separator) {
                    Some(path) if path.starts_with(|c: char| c.is_alphanumeric() || c == '.') => {
                        path
                    }
                    other => {
                        clean.push_str(tr("当前文件夹", "the current folder"));
                        other.unwrap_or(inside)
                    }
                };
            }
            clean.push_str(rest);
            text = clean;
        }
        text
    }

    fn copy(&self, index: usize) -> Snapshot {
        Snapshot::new(self.store.clone(), self.copy_folder(index))
            .named(&format!("copy-{}", index + 1))
    }

    /// 从用户的文件夹准备好“结果”，返回以后对比用的起点。
    pub fn begin(&self, folder: &Path) -> Result<String> {
        let real = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.into());
        fs::create_dir_all(&self.copies)?;
        if real(&self.copies).starts_with(real(folder)) {
            return Err(SnapshotError(
                tr(
                    "这个文件夹里包含 Nova 自己的数据，请选里面更具体的一个文件夹",
                    "This folder contains Nova's own data. Choose a more specific folder inside it",
                )
                .into(),
            ));
        }
        let start = self.user.take()?;
        clear(&self.result_folder())?;
        self.result.write_out(None, &start)?;
        // 有的文件没能带过来，所以重新记录，它们才不会算成被删除。
        self.result.take()
    }

    /// 给第 `index` 个人准备一份现在的结果，返回它的起点。检查的人还要看从 `patch_from`
    /// 开始的全部改动。
    pub fn prepare(&self, index: usize, patch_from: Option<&str>) -> Result<String> {
        let now = self.result.take()?;
        clear(&self.copy_folder(index))?;
        let copy = self.copy(index);
        copy.write_out(None, &now)?;
        if let Some(from) = patch_from {
            let patch = self.result.diff(from, &now)?;
            fs::write(self.copy_folder(index).join(PATCH_FILE), patch)?;
        }
        copy.take()
    }

    /// 把第 `index` 个人从 `base` 开始的改动合进结果。`start` 是整次协作的起点。
    pub fn merge(&self, index: usize, base: &str, start: &str) -> Result<MergeOutcome> {
        let copy = self.copy(index);
        let (theirs, ours) = (copy.take()?, self.result.take()?);
        let changed = |tree: &str| tree != start;
        // 上次的冲突还没有处理完，不能把标记合进去。
        let marked = copy.marked(&theirs, &copy.changed_paths(base, &theirs)?)?;
        if !marked.is_empty() {
            return Ok(MergeOutcome {
                base: base.into(),
                conflicts: marked,
                skipped: Vec::new(),
                changed: changed(&ours),
            });
        }
        let merged = copy.merge(base, &ours, &theirs)?;
        if merged.conflicts.is_empty() {
            self.result.write_out(Some(&ours), &merged.tree)?;
            return Ok(MergeOutcome {
                base: theirs,
                conflicts: Vec::new(),
                skipped: merged.skipped,
                changed: changed(&merged.tree),
            });
        }
        copy.write_out(Some(&theirs), &merged.tree)?;
        Ok(MergeOutcome {
            base: ours.clone(),
            conflicts: merged.conflicts.into_iter().map(|c| c.path).collect(),
            skipped: merged.skipped,
            changed: changed(&ours),
        })
    }

    /// 把结果放进用户的文件夹。用户也改过同样的地方、又没说用哪一份时，什么都不动，
    /// 返回这些文件。
    pub fn apply(
        &self,
        base: &str,
        keep: Option<Keep>,
    ) -> Result<std::result::Result<Applied, Vec<String>>> {
        let (mine, theirs) = (self.user.take()?, self.result.take()?);
        let merged = self.user.merge(base, &mine, &theirs)?;
        let conflicts: Vec<_> = merged.conflicts.into_iter().map(|c| c.path).collect();
        let tree = match keep {
            _ if conflicts.is_empty() => merged.tree,
            None => return Ok(Err(conflicts)),
            Some(Keep::Mine) => self.user.pick(&merged.tree, &mine, &conflicts)?,
            Some(Keep::Theirs) => self.user.pick(&merged.tree, &theirs, &conflicts)?,
        };
        if let Err(error) = self.user.write_out(Some(&mine), &tree) {
            // 写到一半失败（例如文件被别的程序占用），尽量恢复原样。
            if let Ok(now) = self.user.take() {
                let _ = self.user.write_out(Some(&now), &mine);
            }
            return Err(error);
        }
        Ok(Ok(Applied {
            before: mine,
            after: self.user.take()?,
            old_base: base.into(),
            base: theirs,
        }))
    }

    /// 撤回一次 [`Self::apply`]。
    pub fn undo(&self, applied: &Applied) -> Result<Undone> {
        let now = self.user.take()?;
        let merged = self.user.merge(&applied.after, &now, &applied.before)?;
        let kept: Vec<_> = merged.conflicts.into_iter().map(|c| c.path).collect();
        let tree = self.user.pick(&merged.tree, &now, &kept)?;
        self.user.write_out(Some(&now), &tree)?;
        Ok(Undone { kept })
    }

    /// 再改之前，把用户自己这段时间的修改带进结果，返回新的起点。两边改了同一处时不带，
    /// 留到放进文件夹时再问用户。
    pub fn sync(&self, base: &str) -> Result<String> {
        let (mine, ours) = (self.user.take()?, self.result.take()?);
        let merged = self.result.merge(base, &ours, &mine)?;
        if !merged.conflicts.is_empty() {
            return Ok(base.into());
        }
        self.result.write_out(Some(&ours), &merged.tree)?;
        Ok(self.result.merge(base, base, &mine)?.tree)
    }

    /// 删掉副本，结果和记录留着。删不掉的以后和整个协作一起删。
    pub fn remove_copies(&self, count: usize) {
        for index in 0..count {
            let _ = clear(&self.copy_folder(index));
        }
    }

    /// 全部删掉。刚停下的程序可能还占着文件夹，所以会多试几次。
    pub fn remove(&self) {
        for dir in [&self.copies, &self.store] {
            for _ in 0..10 {
                if clear(dir).is_ok() {
                    break;
                }
                thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

fn clear(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Test {
        root: PathBuf,
        disk: Disk,
    }

    impl Test {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("nova-disk-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let folder = root.join("user");
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("a.txt"), "1\n2\n3\n4\n5\n").unwrap();
            fs::write(folder.join("b.txt"), "b\n").unwrap();
            let disk = Disk::new(root.join("copies"), root.join("store"), folder);
            Self { root, disk }
        }

        fn write(&self, path: &str, text: &str) {
            fs::write(self.root.join(path), text).unwrap();
        }

        fn read(&self, path: &str) -> String {
            fs::read_to_string(self.root.join(path)).unwrap_or_else(|_| "没有".into())
        }
    }

    #[test]
    fn jobs_do_not_point_at_another_copy() {
        let t = Test::new("paths");
        let copies = t.root.join("copies");
        let path = |rest: &str| format!("{}/{rest}", copies.display());
        let here = tr("当前文件夹", "the current folder");
        let text = format!(
            "在 {} 里新建 {}，参考 {}，别动 {}",
            path("1"),
            path("12/a/b.html"),
            path("result/"),
            path("other/x"),
        );
        assert_eq!(
            t.disk.without_copy_paths(&text),
            format!(
                "在 {here} 里新建 a/b.html，参考 {here}，别动 {}",
                path("other/x")
            )
        );
    }

    #[test]
    fn works_in_copies_and_applies_once() {
        let t = Test::new("flow");
        let folder = t.root.join("user");
        let start = t.disk.begin(&folder).unwrap();
        let bases = [0, 1].map(|index| t.disk.prepare(index, None).unwrap());
        t.write("copies/1/a.txt", "一\n2\n3\n4\n5\n");
        t.write("copies/1/n.txt", "one\n");
        t.write("copies/2/a.txt", "1\n2\n3\n4\n五\n");
        t.write("copies/2/n.txt", "two\n");
        let first = t.disk.merge(0, &bases[0], &start).unwrap();
        assert!(first.conflicts.is_empty() && first.changed);
        assert_eq!(
            t.read("user/a.txt"),
            "1\n2\n3\n4\n5\n",
            "用户的文件夹还没有动"
        );

        // 第二个人要处理冲突，没处理完之前合不进去。
        let second = t.disk.merge(1, &bases[1], &start).unwrap();
        assert_eq!(second.conflicts, ["n.txt"]);
        assert_eq!(t.read("copies/2/a.txt"), "一\n2\n3\n4\n五\n");
        assert_eq!(t.read("copies/result/n.txt"), "one\n");
        let still = t.disk.merge(1, &second.base, &start).unwrap();
        assert_eq!(still.conflicts, ["n.txt"]);
        t.write("copies/2/n.txt", "one\ntwo\n");
        let solved = t.disk.merge(1, &still.base, &start).unwrap();
        assert!(solved.conflicts.is_empty());
        assert_eq!(t.read("copies/result/n.txt"), "one\ntwo\n");

        t.disk.prepare(2, Some(&start)).unwrap();
        let patch = t.read(&format!("copies/3/{PATCH_FILE}"));
        assert!(patch.contains("+五") && patch.contains("+two"));

        // 用户这段时间自己改了别处，要留着。
        t.write("user/b.txt", "我改的\n");
        let applied = t.disk.apply(&start, None).unwrap().unwrap();
        assert_eq!(t.read("user/a.txt"), "一\n2\n3\n4\n五\n");
        assert_eq!(t.read("user/b.txt"), "我改的\n");

        // 再改之前，用户的修改进到结果里。
        let base = t.disk.sync(&applied.base).unwrap();
        assert_eq!(t.read("copies/result/b.txt"), "我改的\n");
        assert_eq!(t.disk.result().take().unwrap(), base);

        t.write("user/n.txt", "又改了\n");
        assert_eq!(t.disk.undo(&applied).unwrap().kept, ["n.txt"]);
        assert_eq!(t.read("user/a.txt"), "1\n2\n3\n4\n5\n");
        assert_eq!(t.read("user/n.txt"), "又改了\n");
        assert_eq!(t.read("user/b.txt"), "我改的\n");
        t.disk.remove();
        assert!(!t.root.join("copies").exists() && !t.root.join("store").exists());
        fs::remove_dir_all(&t.root).unwrap();
    }

    #[test]
    fn asks_before_replacing_the_users_own_edits() {
        for keep in [Keep::Mine, Keep::Theirs] {
            let t = Test::new(&format!("{keep:?}"));
            let start = t.disk.begin(&t.root.join("user")).unwrap();
            t.write("copies/result/a.txt", "AI\n");
            t.write("copies/result/c.txt", "新\n");
            t.write("user/a.txt", "我\n");
            let asked = t.disk.apply(&start, None).unwrap();
            assert_eq!(asked, Err(vec!["a.txt".to_string()]));
            assert_eq!(
                (t.read("user/a.txt"), t.read("user/c.txt")),
                ("我\n".into(), "没有".into())
            );
            let applied = t.disk.apply(&start, Some(keep)).unwrap().unwrap();
            let expected = if keep == Keep::Mine { "我\n" } else { "AI\n" };
            assert_eq!(
                (t.read("user/a.txt"), t.read("user/c.txt")),
                (expected.into(), "新\n".into())
            );
            assert!(t.disk.undo(&applied).unwrap().kept.is_empty());
            assert_eq!(
                (t.read("user/a.txt"), t.read("user/c.txt")),
                ("我\n".into(), "没有".into())
            );
            fs::remove_dir_all(&t.root).unwrap();
        }
    }

    #[test]
    fn refuses_a_folder_that_holds_the_copies() {
        let t = Test::new("inside");
        assert!(t.disk.begin(&t.root).is_err());
        fs::remove_dir_all(&t.root).unwrap();
    }
}
