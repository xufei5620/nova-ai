//! 每一轮动手之前和之后各记一次文件夹，所以能一键撤回，撤回了也能找回来。

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::PathBuf,
    sync::{Mutex, MutexGuard},
};

use serde::{Deserialize, Serialize};

use crate::{
    Snapshot, SnapshotError,
    snapshot::{OPAQUE, Result},
};

const FILE: &str = "nova-turns.json";

/// 智能体干活的一轮。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    /// 调用方用来认出这一轮的编号，例如那条消息的位置。出错后接着做的几轮可以相同。
    /// 以前版本留下的改动没有。
    pub key: Option<usize>,
    before: String,
    /// 还在干活时为空。
    after: Option<String>,
    /// 改过的文件，相对工作文件夹。
    pub files: Vec<String>,
    /// 整轮撤回时，是哪一次撤回。
    pub undone: Option<usize>,
    /// 撤回时因为用户后来改过而没有动的文件。
    #[serde(default)]
    pub kept: Vec<String>,
    /// 撤回时恢复不了的文件。
    #[serde(default)]
    pub lost: Vec<String>,
    /// 已经撤回的文件，和是哪一次撤回。也可能是在改动里单独撤回的。
    #[serde(default)]
    pub reverted: BTreeMap<String, usize>,
}

/// 一次撤回。`before` 里有撤回时删掉和改掉的内容。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Undo {
    id: usize,
    before: String,
    after: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    turns: Vec<Turn>,
    undos: Vec<Undo>,
    next: usize,
    /// 前面多少轮已经被用户接受，不再列在改动里。
    reviewed: usize,
    /// 撤回或恢复过，还没有告诉智能体的文件。
    moved: BTreeSet<String>,
}

/// 撤回会做什么。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Preview {
    /// 会恢复的文件。
    pub files: Vec<String>,
    /// 用户后来改过同样的地方，不会动的文件。
    pub kept: Vec<String>,
    /// 没有留下原来的内容，恢复不了的文件：太大，被忽略，或者在工作文件夹外面。
    pub lost: Vec<String>,
}

/// 做完的一次撤回。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Undone {
    /// 交给 [`History::redo`] 可以找回来。
    pub id: usize,
    pub result: Preview,
}

/// 一个工作文件夹的改动记录，可以撤回其中几轮，用户自己后来改的内容会留下。
///
/// 一个会话只用一个。除了 [`Self::open`]，都可能读写很多文件，不要在界面线程上调用。
#[derive(Debug)]
pub struct History {
    snapshot: Snapshot,
    file: PathBuf,
    state: Mutex<State>,
}

/// 撤回算出来的结果，还没有写进文件夹。
struct Back {
    tree: String,
    kept: BTreeSet<String>,
    lost: BTreeSet<String>,
}

impl History {
    /// `start` 是以前版本只记过的那个起点，从它开始的改动都算智能体做的。
    pub fn open(snapshot: Snapshot, start: Option<&str>) -> Self {
        let file = snapshot.store().join(FILE);
        let saved = fs::read(&file)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok());
        let state = saved.unwrap_or_else(|| State {
            turns: start
                .map(|tree| Turn::new(None, tree.into()))
                .into_iter()
                .collect(),
            ..State::default()
        });
        Self {
            snapshot,
            file,
            state: Mutex::new(state),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn save(&self, state: &State) -> Result<()> {
        fs::create_dir_all(self.snapshot.store())?;
        Ok(self.snapshot.publish(
            &self.file,
            &serde_json::to_vec(state).map_err(io::Error::from)?,
        )?)
    }

    /// 上一轮到此为止。
    fn close(&self, state: &mut State, now: &str) -> Result<()> {
        if let Some(turn) = state.turns.last_mut().filter(|turn| turn.after.is_none()) {
            turn.files = self.snapshot.changed_paths(&turn.before, now)?;
            turn.after = Some(now.into());
        }
        Ok(())
    }

    /// 动手之前记下文件夹，返回它的编号。
    pub fn begin(&self, key: usize) -> Result<String> {
        let mut state = self.state();
        let now = self.snapshot.take_with_ignored()?;
        self.close(&mut state, &now)?;
        state.turns.push(Turn::new(Some(key), now.clone()));
        self.save(&state)?;
        Ok(now)
    }

    /// 这一轮做完了。没有开始过，或者下一轮已经开始时不做什么。
    pub fn finish(&self) -> Result<()> {
        let mut state = self.state();
        if state.turns.last().is_some_and(|turn| turn.after.is_none()) {
            let now = self.snapshot.take()?;
            self.close(&mut state, &now)?;
            self.save(&state)?;
        }
        Ok(())
    }

    /// 上次告诉智能体之后，用户撤回或恢复过的文件。取走以后不再重复。
    pub fn take_moved(&self) -> Result<Vec<String>> {
        let mut state = self.state();
        let moved = std::mem::take(&mut state.moved);
        if !moved.is_empty() {
            self.save(&state)?;
        }
        Ok(moved.into_iter().collect())
    }

    pub fn turns(&self) -> Vec<Turn> {
        self.state().turns.clone()
    }

    /// 现在的编号，和还没被接受的改动，统一差异格式。用户自己改的不在里面。
    pub fn review(&self) -> Result<(String, String)> {
        let state = self.state();
        let now = self.snapshot.take()?;
        let turns = &state.turns[state.reviewed.min(state.turns.len())..];
        let Some(first) = turns.first() else {
            return Ok((now, String::new()));
        };
        let back = self.back(&now, turns, None, false)?;
        // 两边改在一起、分不开的文件，从最早的内容开始显示。
        let mixed: Vec<_> = back.kept.union(&back.lost).cloned().collect();
        let base = self.snapshot.pick(&back.tree, &first.before, &mixed)?;
        let patch = self.snapshot.diff(&base, &now)?;
        Ok((now, patch))
    }

    /// 用户接受了到现在为止的改动。
    pub fn accept(&self) -> Result<()> {
        self.finish()?;
        let mut state = self.state();
        state.reviewed = state.turns.len();
        self.save(&state)
    }

    /// 撤回 `key` 这一轮和之后的会怎样，不改文件。`reported` 是智能体说过自己改了的文件，
    /// 没有记录到的会列进恢复不了的里面。
    pub fn preview(&self, key: usize, reported: &[String]) -> Result<Preview> {
        let state = self.state();
        let now = self.snapshot.take()?;
        let turns = state.since(key);
        let back = self.back(&now, turns, None, false)?;
        let mut result = self.result(&now, back)?.1;
        let mut known = self.snapshot.read(&now)?;
        for turn in turns {
            for tree in [Some(&turn.before), turn.after.as_ref()]
                .into_iter()
                .flatten()
            {
                known.extend(self.snapshot.read(tree)?);
            }
        }
        let unknown = reported.iter().filter(|path| !known.contains_key(*path));
        for path in unknown {
            if !result.lost.contains(path) {
                result.lost.push(path.clone());
            }
        }
        Ok(result)
    }

    /// 撤回 `key` 这一轮和之后的全部改动。`force` 表示用户后来改过的文件也恢复。
    pub fn undo(&self, key: usize, force: bool) -> Result<Undone> {
        let mut state = self.state();
        let first = state.turns.len() - state.since(key).len();
        self.undo_turns(&mut state, first, None, force)
    }

    /// 撤回还没接受的改动里的这些文件。
    pub fn undo_files(&self, paths: &[String], force: bool) -> Result<Undone> {
        let mut state = self.state();
        let first = state.reviewed.min(state.turns.len());
        self.undo_turns(&mut state, first, Some(paths), force)
    }

    fn undo_turns(
        &self,
        state: &mut State,
        first: usize,
        only: Option<&[String]>,
        force: bool,
    ) -> Result<Undone> {
        let now = self.snapshot.take()?;
        self.close(state, &now)?;
        let back = self.back(&now, &state.turns[first..], only, force)?;
        let (tree, mut result) = self.result(&now, back)?;
        let id = state.next;
        // 先存好再动文件，中途退出也能找回来。
        let mut next = state.clone();
        next.next += 1;
        next.undos.push(Undo {
            id,
            before: now.clone(),
            after: tree.clone(),
        });
        for turn in next.turns[first..].iter_mut() {
            let stays = |path: &String| result.kept.contains(path) || result.lost.contains(path);
            let wanted = |path: &&String| only.is_none_or(|only| only.contains(path));
            for path in turn.files.iter().filter(wanted) {
                if !stays(path) {
                    turn.reverted.entry(path.clone()).or_insert(id);
                }
            }
            if only.is_none() {
                let own = |paths: &[String]| {
                    let own = paths.iter().filter(|path| turn.files.contains(path));
                    own.cloned().collect()
                };
                (turn.kept, turn.lost) = (own(&result.kept), own(&result.lost));
                turn.undone.get_or_insert(id);
            }
        }
        next.moved.extend(result.files.iter().cloned());
        self.save(&next)?;
        match self.snapshot.replace(&now, &tree) {
            Ok(skipped) => {
                result.files.retain(|path| !skipped.contains(path));
                result.lost.extend(skipped);
            }
            Err(error) => {
                self.save(state)?;
                return Err(error);
            }
        }
        *state = next;
        Ok(Undone { id, result })
    }

    /// 把撤回的改动找回来。用户在撤回之后改过同样的地方时，留下用户的。
    pub fn redo(&self, id: usize) -> Result<Preview> {
        let mut state = self.state();
        let gone = || {
            SnapshotError(
                nova_core::tr("这次撤回已经恢复过了", "This undo was already reversed").into(),
            )
        };
        let undo = state.undos.iter().find(|undo| undo.id == id);
        let undo = undo.cloned().ok_or_else(gone)?;
        let now = self.snapshot.take()?;
        self.close(&mut state, &now)?;
        let mut back = Back {
            tree: now.clone(),
            kept: BTreeSet::new(),
            lost: BTreeSet::new(),
        };
        self.step(&mut back, &undo.after, &undo.before, false)?;
        let (tree, mut result) = self.result(&now, back)?;
        let skipped = self.snapshot.replace(&now, &tree)?;
        result.files.retain(|path| !skipped.contains(path));
        result.lost.extend(skipped);
        state.undos.retain(|undo| undo.id != id);
        for turn in &mut state.turns {
            turn.reverted.retain(|_, undo| *undo != id);
            if turn.undone == Some(id) {
                turn.undone = None;
                turn.kept.clear();
                turn.lost.clear();
            }
        }
        state.moved.extend(result.files.iter().cloned());
        self.save(&state)?;
        Ok(result)
    }

    /// 从 `now` 往回，逐轮去掉 `turns` 做的改动。
    fn back(
        &self,
        now: &str,
        turns: &[Turn],
        only: Option<&[String]>,
        force: bool,
    ) -> Result<Back> {
        let mut back = Back {
            tree: now.into(),
            kept: BTreeSet::new(),
            lost: BTreeSet::new(),
        };
        let mut rest = turns;
        while let Some((last, earlier)) = rest.split_last() {
            rest = earlier;
            let after = last.after.as_deref().unwrap_or(now);
            if !last.reverted.is_empty() {
                // 有的文件已经撤回过，不能再算一遍。
                let left: Vec<_> = last.left().cloned().collect();
                if !left.is_empty() {
                    let old = back.tree.clone();
                    self.step(&mut back, after, &last.before, force)?;
                    back.tree = self.snapshot.pick(&old, &back.tree, &left)?;
                    let done = |path: &String| !last.reverted.contains_key(path);
                    back.kept.retain(done);
                }
                continue;
            }
            // 中间没有别的改动的几轮可以一起算。
            let mut before = &last.before;
            while let Some((turn, earlier)) = rest.split_last()
                && turn.reverted.is_empty()
                && turn.after.as_ref() == Some(before)
            {
                before = &turn.before;
                rest = earlier;
            }
            self.step(&mut back, after, before, force)?;
        }
        if let Some(only) = only {
            back.tree = self.snapshot.pick(now, &back.tree, only)?;
            back.kept.retain(|path| only.contains(path));
            back.lost.retain(|path| only.contains(path));
        }
        // 有一轮不能动的文件，整个都不动，不留下一半。
        let stay: Vec<_> = back.kept.iter().cloned().collect();
        back.tree = self.snapshot.pick(&back.tree, now, &stay)?;
        Ok(back)
    }

    /// 去掉从 `before` 到 `after` 的改动。
    fn step(&self, back: &mut Back, after: &str, before: &str, force: bool) -> Result<()> {
        let merged = self.snapshot.merge(after, &back.tree, before)?;
        let conflicts: Vec<_> = merged.conflicts.into_iter().map(|c| c.path).collect();
        let from = if force { before } else { &back.tree };
        back.tree = self.snapshot.pick(&merged.tree, from, &conflicts)?;
        if !force {
            back.kept.extend(conflicts);
        }
        back.lost.extend(merged.skipped);
        Ok(())
    }

    /// 太大的新文件删了就找不回来，所以留着。
    fn result(&self, now: &str, back: Back) -> Result<(String, Preview)> {
        let (current, wanted) = (self.snapshot.read(now)?, self.snapshot.read(&back.tree)?);
        let large: Vec<_> = current
            .iter()
            .filter(|(path, node)| node.mode == OPAQUE && !wanted.contains_key(*path))
            .map(|(path, _)| path.clone())
            .collect();
        let tree = self.snapshot.pick(&back.tree, now, &large)?;
        let mut lost = back.lost;
        lost.extend(large);
        let files = self.snapshot.changed_paths(now, &tree)?;
        Ok((
            tree,
            Preview {
                files,
                kept: back.kept.into_iter().collect(),
                lost: lost.into_iter().collect(),
            },
        ))
    }
}

impl Turn {
    fn new(key: Option<usize>, before: String) -> Self {
        Self {
            key,
            before,
            after: None,
            files: Vec::new(),
            undone: None,
            kept: Vec::new(),
            lost: Vec::new(),
            reverted: BTreeMap::new(),
        }
    }

    /// 还没有撤回的文件。
    pub fn left(&self) -> impl Iterator<Item = &String> {
        let left = |path: &&String| !self.reverted.contains_key(*path);
        self.files.iter().filter(left)
    }
}

impl State {
    fn since(&self, key: usize) -> &[Turn] {
        let first = self.turns.iter().position(|turn| turn.key == Some(key));
        &self.turns[first.unwrap_or(self.turns.len())..]
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    struct Folder {
        root: PathBuf,
        work: PathBuf,
    }

    impl Folder {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("nova-history-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let work = root.join("work");
            fs::create_dir_all(&work).unwrap();
            Self { root, work }
        }

        fn open(&self) -> History {
            let snapshot = Snapshot::new(self.root.join("store"), self.work.clone());
            History::open(snapshot, None)
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.work.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn text(&self, path: &str) -> Option<String> {
            fs::read_to_string(self.work.join(path)).ok()
        }

        fn delete(&self, path: &str) {
            fs::remove_file(self.work.join(path)).unwrap();
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn list(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|path| path.to_string()).collect()
    }

    #[test]
    fn undoes_a_turn_and_brings_it_back() {
        let f = Folder::new("turn");
        f.write("改.txt", "一\n二\n三\n");
        f.write("删/深/a.txt", "在\n");
        let history = f.open();
        history.begin(0).unwrap();
        f.write("改.txt", "一\n贰\n三\n");
        f.delete("删/深/a.txt");
        fs::remove_dir_all(f.work.join("删")).unwrap();
        f.write("新/b.txt", "新\n");
        history.finish().unwrap();
        assert_eq!(history.turns()[0].files.len(), 3);

        let preview = history.preview(0, &[]).unwrap();
        assert_eq!(preview.files.len(), 3);
        assert_eq!(f.text("改.txt").unwrap(), "一\n贰\n三\n", "预览不改文件");

        // 重新打开以后也能撤回。
        let history = f.open();
        let undone = history.undo(0, false).unwrap();
        assert_eq!(undone.result, preview);
        assert_eq!(f.text("改.txt").unwrap(), "一\n二\n三\n");
        assert_eq!(f.text("删/深/a.txt").unwrap(), "在\n");
        assert!(!f.work.join("新").exists());
        assert_eq!(history.review().unwrap().1, "");

        let history = f.open();
        history.redo(undone.id).unwrap();
        assert_eq!(f.text("改.txt").unwrap(), "一\n贰\n三\n");
        assert_eq!(f.text("新/b.txt").unwrap(), "新\n");
        assert!(!f.work.join("删").exists());
        assert!(history.turns()[0].undone.is_none());
        assert!(history.redo(undone.id).is_err());
    }

    #[test]
    fn keeps_what_the_user_changed_later() {
        let f = Folder::new("user");
        f.write("分开.txt", "1\n2\n3\n4\n5\n");
        f.write("重叠.txt", "1\n2\n3\n");
        f.write("我的.txt", "旧\n");
        let history = f.open();
        history.begin(0).unwrap();
        f.write("分开.txt", "AI\n2\n3\n4\n5\n");
        f.write("重叠.txt", "1\nAI\n3\n");
        f.write("新.txt", "AI\n");
        history.finish().unwrap();
        // 用户接着改了同一个文件的别处、同一处、AI 新建的文件，以及另一个文件。
        f.write("分开.txt", "AI\n2\n3\n4\n我\n");
        f.write("重叠.txt", "1\n我\n3\n");
        f.write("新.txt", "AI\n我\n");
        f.write("我的.txt", "我\n");

        let patch = history.review().unwrap().1;
        assert!(patch.contains("分开.txt") && patch.contains("重叠.txt"));
        assert!(!patch.contains("我的.txt"), "用户自己改的不算：{patch}");

        let undone = history.undo(0, false).unwrap();
        assert_eq!(undone.result.files, list(&["分开.txt"]));
        assert_eq!(undone.result.kept, list(&["新.txt", "重叠.txt"]));
        assert_eq!(f.text("分开.txt").unwrap(), "1\n2\n3\n4\n我\n");
        assert_eq!(f.text("重叠.txt").unwrap(), "1\n我\n3\n");
        assert_eq!(f.text("新.txt").unwrap(), "AI\n我\n");
        assert_eq!(f.text("我的.txt").unwrap(), "我\n");

        // 用户说这些也要恢复，之后还能找回来。
        let forced = history.undo(0, true).unwrap();
        assert_eq!(f.text("重叠.txt").unwrap(), "1\n2\n3\n");
        assert_eq!(f.text("新.txt"), None);
        assert_eq!(f.text("分开.txt").unwrap(), "1\n2\n3\n4\n我\n");
        history.redo(forced.id).unwrap();
        assert_eq!(f.text("新.txt").unwrap(), "AI\n我\n");
        assert_eq!(f.text("重叠.txt").unwrap(), "1\n我\n3\n");
    }

    #[test]
    fn goes_back_several_turns() {
        let f = Folder::new("several");
        f.write("a", "0\n");
        let history = f.open();
        for (key, text) in [(0, "1\n"), (4, "2\n"), (9, "3\n")] {
            history.begin(key).unwrap();
            f.write("a", text);
            history.finish().unwrap();
            // 两轮之间用户加了自己的文件。
            f.write(&format!("我{key}"), "我\n");
        }
        history.undo(9, false).unwrap();
        assert_eq!(f.text("a").unwrap(), "2\n");
        // 撤回之后接着干活，再回到更早。
        history.begin(12).unwrap();
        f.write("a", "4\n");
        f.write("b", "4\n");
        history.finish().unwrap();
        let undone = history.undo(4, false).unwrap();
        assert_eq!(undone.result.files, list(&["a", "b"]));
        assert_eq!(f.text("a").unwrap(), "1\n");
        for key in [0, 4, 9] {
            assert_eq!(f.text(&format!("我{key}")).unwrap(), "我\n");
        }
        let turns = history.turns();
        assert_eq!(turns[2].undone, Some(0));
        assert_eq!(turns[3].undone, Some(1));
        history.redo(1).unwrap();
        assert_eq!(f.text("a").unwrap(), "4\n");
        assert!(history.undo(77, false).unwrap().result.files.is_empty());
    }

    #[test]
    fn undoes_single_files_and_starts_over_after_accepting() {
        let f = Folder::new("files");
        let history = f.open();
        history.begin(0).unwrap();
        f.write("a", "1\n");
        f.write("b", "1\n");
        history.finish().unwrap();
        history.undo_files(&list(&["a"]), false).unwrap();
        assert_eq!((f.text("a"), f.text("b")), (None, Some("1\n".into())));
        let patch = history.review().unwrap().1;
        assert!(patch.contains("b/b") && !patch.contains("b/a"), "{patch}");
        assert_eq!(history.take_moved().unwrap(), ["a"]);
        assert!(history.take_moved().unwrap().is_empty());

        history.accept().unwrap();
        assert_eq!(history.review().unwrap().1, "");
        history.begin(3).unwrap();
        f.write("b", "2\n");
        history.finish().unwrap();
        let patch = history.review().unwrap().1;
        assert!(patch.contains("-1") && patch.contains("+2"), "{patch}");
        history.undo_files(&list(&["b"]), false).unwrap();
        assert_eq!(f.text("b").unwrap(), "1\n", "接受过的留着");
    }

    /// 单独撤回过的文件，不能说成是用户自己改的。
    #[test]
    fn remembers_files_undone_one_by_one() {
        let f = Folder::new("single");
        let history = f.open();
        for (key, text) in [(0, "1\n"), (3, "1\n2\n")] {
            history.begin(key).unwrap();
            f.write("a", text);
            f.write(&format!("b{key}"), "b\n");
            history.finish().unwrap();
        }
        let single = history.undo_files(&list(&["a"]), false).unwrap();
        assert_eq!(f.text("a"), None);
        for key in [3, 0] {
            let preview = history.preview(key, &[]).unwrap();
            assert!(preview.kept.is_empty(), "{preview:?}");
        }
        let all = history.undo(0, false).unwrap();
        assert_eq!(all.result.files, list(&["b0", "b3"]));
        history.redo(single.id).unwrap();
        assert_eq!(f.text("a").unwrap(), "1\n2\n");
        assert_eq!(f.text("b0"), None);
        history.redo(all.id).unwrap();
        assert_eq!(f.text("b3").unwrap(), "b\n");
        assert!(history.turns().iter().all(|turn| turn.reverted.is_empty()));
    }

    #[test]
    fn says_what_cannot_be_restored() {
        let f = Folder::new("lost");
        f.write(".gitignore", ".env\nbuild/\n");
        f.write(".env", "钥匙\n");
        let large = |name: &str, size: u64| {
            let file = fs::File::create(f.work.join(name)).unwrap();
            file.set_len(33 * 1024 * 1024 + size).unwrap();
        };
        large("旧.bin", 0);
        let history = f.open();
        history.begin(0).unwrap();
        f.delete(".env");
        f.delete("旧.bin");
        large("新.bin", 1);
        f.write("build/x", "x");
        history.finish().unwrap();
        let reported = list(&["build/x", "/别处/y", ".env"]);
        let preview = history.preview(0, &reported).unwrap();
        assert_eq!(preview.files, list(&[".env"]), "忽略的小文件也留了一份");
        assert_eq!(
            preview.lost,
            list(&["新.bin", "旧.bin", "build/x", "/别处/y"])
        );
        history.undo(0, false).unwrap();
        assert_eq!(f.text(".env").unwrap(), "钥匙\n");
        assert!(f.work.join("新.bin").exists(), "删了就找不回来，所以留着");
    }

    #[test]
    fn continues_records_of_earlier_versions() {
        let f = Folder::new("old");
        f.write("a", "1\n");
        let store = f.root.join("store");
        let snapshot = || Snapshot::new(store.clone(), f.work.clone());
        let start = snapshot().take().unwrap();
        f.write("a", "2\n");
        let history = History::open(snapshot(), Some(&start));
        history.finish().unwrap();
        f.write("我", "我\n");
        history.begin(5).unwrap();
        f.write("a", "3\n");
        history.finish().unwrap();
        history.undo_files(&list(&["a"]), false).unwrap();
        assert_eq!(f.text("a").unwrap(), "1\n");
        assert!(f.text("我").is_some());
        assert!(Path::new(&store).join(FILE).is_file());
    }
}
