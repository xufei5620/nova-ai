//! 把两边各自做的改动合到一起，不需要 Git。

use std::{collections::BTreeSet, ops::Range, time::Instant};

use similar::{Algorithm, DiffOp, capture_diff_slices_deadline};

use crate::{
    Snapshot,
    patch::{DIFF_TIMEOUT, MAX_DIFF},
    snapshot::{Files, LINK, Node, OPAQUE, Result, hex},
};

/// 冲突处的标记。带上名字，和文件里本来就有的等号线区分开。
const OURS: &[u8] = b"<<<<<<< nova: current\n";
const MIDDLE: &[u8] = b"======= nova\n";
const THEIRS: &[u8] = b">>>>>>> nova: yours\n";

/// 两边都改了同一个地方的文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub path: String,
    /// 合并结果里用标记写出了两边的内容。否则结果里只有其中一边：一边删除时留下改过的，
    /// 图片等不能逐行合并的留下 `ours`。
    pub marked: bool,
}

/// 合并的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merged {
    /// 合并后的内容，和 [`Snapshot::take`] 的编号一样用。
    pub tree: String,
    pub conflicts: Vec<Conflict>,
    /// `theirs` 里有，但太大没有保存内容，所以没能带过来的文件。
    pub skipped: Vec<String>,
}

impl Snapshot {
    /// `ours` 和 `theirs` 都从 `base` 改出来，把 `theirs` 的改动合进 `ours`。
    /// 三个编号要来自同一个存储文件夹。
    pub fn merge(&self, base: &str, ours: &str, theirs: &str) -> Result<Merged> {
        let (base, mut files, theirs) = (self.read(base)?, self.read(ours)?, self.read(theirs)?);
        let (mut conflicts, mut skipped) = (Vec::new(), Vec::new());
        let paths: BTreeSet<_> = base.keys().chain(theirs.keys()).collect();
        // 先去掉再加上：对方可能把文件换成了同名的文件夹。
        let (kept, gone): (Vec<_>, Vec<_>) = paths
            .into_iter()
            .partition(|path| theirs.contains_key(*path));
        for path in gone.into_iter().chain(kept) {
            let (old, new) = (base.get(path), theirs.get(path));
            let current = files.get(path).copied();
            if old == new || current.as_ref() == new {
                continue;
            }
            if new.is_some_and(|node| node.mode == OPAQUE) {
                skipped.push(path.clone());
                continue;
            }
            if current.as_ref() == old {
                match new {
                    // 同一个位置，一边是文件，另一边是文件夹。
                    Some(_) if clashes(&files, path) => {
                        conflicts.push(Conflict {
                            path: path.clone(),
                            marked: false,
                        });
                    }
                    Some(node) => {
                        files.insert(path.clone(), *node);
                    }
                    None => {
                        files.remove(path);
                    }
                }
                continue;
            }
            let (node, conflict) = self.merge_file(old, current, new)?;
            if let Some(marked) = conflict {
                let path = path.clone();
                conflicts.push(Conflict { path, marked });
            }
            files.insert(path.clone(), node);
        }
        let tree = self.write_tree(&files.iter().collect::<Vec<_>>(), 0)?;
        Ok(Merged {
            tree: hex(&tree),
            conflicts,
            skipped,
        })
    }

    /// 两边都改过的一个文件。返回合并后的内容，有冲突时还有是否写了标记。
    fn merge_file(
        &self,
        old: Option<&Node>,
        ours: Option<Node>,
        theirs: Option<&Node>,
    ) -> Result<(Node, Option<bool>)> {
        let (ours, theirs) = match (ours, theirs) {
            (Some(ours), Some(theirs)) => (ours, *theirs),
            (Some(node), None) => return Ok((node, Some(false))),
            (None, Some(node)) => return Ok((*node, Some(false))),
            (None, None) => unreachable!("两边一样时不用合并"),
        };
        let old_mode = old.map(|node| node.mode);
        let mode = if Some(ours.mode) == old_mode {
            theirs.mode
        } else {
            ours.mode
        };
        if ours.id == theirs.id {
            return Ok((Node { mode, ..ours }, None));
        }
        let texts = [Some(&ours), Some(&theirs), old].map(|node| self.text(node));
        let [Some(our_text), Some(their_text), Some(old_text)] = texts else {
            return Ok((ours, Some(false)));
        };
        let (text, conflict) = merge_lines(&old_text, &our_text, &their_text);
        let id = self.write("blob", &text)?;
        Ok((Node { mode, id }, conflict.then_some(true)))
    }

    /// 能逐行合并的内容。原来没有这个文件时当成空的。
    fn text(&self, node: Option<&Node>) -> Option<Vec<u8>> {
        let Some(node) = node else {
            return Some(Vec::new());
        };
        if node.mode == LINK {
            return None;
        }
        let data = self.content(node).ok().flatten()?;
        (data.len() <= MAX_DIFF && !data.contains(&0)).then_some(data)
    }

    /// `paths` 里还留着冲突标记的文件。已经删除的不算。
    pub fn marked(&self, tree: &str, paths: &[String]) -> Result<Vec<String>> {
        let files = self.read(tree)?;
        let mut found = Vec::new();
        for path in paths {
            let text = files.get(path).map(|node| self.text(Some(node)));
            let marked = |line: &&[u8]| [OURS, MIDDLE, THEIRS].iter().any(|m| is_marker(line, m));
            if let Some(Some(text)) = text
                && lines(&text).iter().any(marked)
            {
                found.push(path.clone());
            }
        }
        Ok(found)
    }

    /// 把 `tree` 里的这些文件换成 `from` 里的，返回换好的内容的编号。
    pub fn pick(&self, tree: &str, from: &str, paths: &[String]) -> Result<String> {
        let (mut files, from) = (self.read(tree)?, self.read(from)?);
        for path in paths {
            files.remove(path);
        }
        for path in paths {
            if let Some(node) = from.get(path) {
                // 同名的文件夹和文件不能都留。
                let inside = format!("{path}/");
                files.retain(|other, _| {
                    !other.starts_with(&inside) && !path.starts_with(&format!("{other}/"))
                });
                files.insert(path.clone(), *node);
            }
        }
        let tree = self.write_tree(&files.iter().collect::<Vec<_>>(), 0)?;
        Ok(hex(&tree))
    }

    /// 两次记录之间有差别的文件。
    pub fn changed_paths(&self, from: &str, to: &str) -> Result<Vec<String>> {
        let (from, to) = (self.read(from)?, self.read(to)?);
        let paths: BTreeSet<_> = from.keys().chain(to.keys()).collect();
        Ok(paths
            .into_iter()
            .filter(|path| from.get(*path) != to.get(*path))
            .cloned()
            .collect())
    }
}

/// 编辑器可能改了换行符。
fn is_marker(line: &[u8], marker: &[u8]) -> bool {
    line.trim_ascii_end() == marker.trim_ascii_end()
}

/// 放进 `path` 会不会和已有的文件挤在同一个位置。
fn clashes(files: &Files, path: &str) -> bool {
    let parent_is_file = path
        .match_indices('/')
        .any(|(end, _)| files.contains_key(&path[..end]));
    let inside = format!("{path}/");
    let is_folder = files
        .range(inside.clone()..)
        .next()
        .is_some_and(|(other, _)| other.starts_with(&inside));
    // 这些系统上只有大小写不同的名字是同一个文件。
    let same_name = cfg!(any(windows, target_os = "macos"))
        && files
            .keys()
            .any(|other| other != path && other.to_lowercase() == path.to_lowercase());
    parent_is_file || is_folder || same_name
}

fn lines(text: &[u8]) -> Vec<&[u8]> {
    text.split_inclusive(|byte| *byte == b'\n').collect()
}

/// 从 `base` 的哪一段改成新内容的哪一段。
type Change = (Range<usize>, Range<usize>);

fn changes(base: &[&[u8]], new: &[&[u8]]) -> Vec<Change> {
    let deadline = Some(Instant::now() + DIFF_TIMEOUT);
    let mut found: Vec<Change> = Vec::new();
    for op in capture_diff_slices_deadline(Algorithm::Myers, base, new, deadline) {
        if matches!(op, DiffOp::Equal { .. }) {
            continue;
        }
        let (old, new) = (op.old_range(), op.new_range());
        match found.last_mut() {
            Some(last) if last.0.end == old.start && last.1.end == new.start => {
                (last.0.end, last.1.end) = (old.end, new.end);
            }
            _ => found.push((old, new)),
        }
    }
    found
}

/// 逐行合并，返回内容和有没有冲突。两边改的地方相邻也算冲突。
fn merge_lines(base: &[u8], ours: &[u8], theirs: &[u8]) -> (Vec<u8>, bool) {
    let (base, ours, theirs) = (lines(base), lines(ours), lines(theirs));
    let sides = [
        (&ours, changes(&base, &ours)),
        (&theirs, changes(&base, &theirs)),
    ];
    let mut next = [0, 0];
    let (mut text, mut conflict, mut done) = (Vec::new(), false, 0);
    loop {
        let upcoming = |side: usize, next: &[usize; 2]| sides[side].1.get(next[side]).cloned();
        let starts = [0, 1].map(|side| upcoming(side, &next).map(|(old, _)| old.start));
        let Some(start) = starts.into_iter().flatten().min() else {
            break;
        };
        // 这一段包含所有连在一起的改动。
        let (first, mut end) = (next, start);
        loop {
            let before = next;
            for side in [0, 1] {
                while let Some((old, _)) = upcoming(side, &next).filter(|(old, _)| old.start <= end)
                {
                    end = end.max(old.end);
                    next[side] += 1;
                }
            }
            if next == before {
                break;
            }
        }
        text.extend(base[done..start].concat());
        done = end;
        let part = |side: usize| {
            let (lines, changes) = &sides[side];
            let used = &changes[first[side]..next[side]];
            let (Some(head), Some(tail)) = (used.first(), used.last()) else {
                return None;
            };
            let from = head.1.start - (head.0.start - start);
            let to = tail.1.end + (end - tail.0.end);
            Some(lines[from..to].concat())
        };
        match (part(0), part(1)) {
            (Some(a), Some(b)) if a != b => {
                conflict = true;
                for (marker, side) in [(OURS, a), (MIDDLE, b)] {
                    line_break(&mut text);
                    text.extend(marker);
                    text.extend(side);
                }
                line_break(&mut text);
                text.extend(THEIRS);
            }
            (Some(part), _) | (None, Some(part)) => text.extend(part),
            (None, None) => unreachable!("每一段至少有一处改动"),
        }
    }
    text.extend(base[done..].concat());
    (text, conflict)
}

fn line_break(text: &mut Vec<u8>) {
    if text.last().is_some_and(|byte| *byte != b'\n') {
        text.push(b'\n');
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, fs, path::PathBuf};

    use super::*;

    fn merged(base: &str, ours: &str, theirs: &str) -> (String, bool) {
        let (text, conflict) = merge_lines(base.as_bytes(), ours.as_bytes(), theirs.as_bytes());
        (String::from_utf8(text).unwrap(), conflict)
    }

    #[test]
    fn merges_lines_and_marks_conflicts() {
        let base = "a\nb\nc\nd\ne\n";
        let clean = |ours, theirs, expected: &str| {
            assert_eq!(merged(base, ours, theirs), (expected.into(), false));
            assert_eq!(merged(base, theirs, ours), (expected.into(), false));
        };
        clean(
            "A\nb\nc\nd\ne\n",
            "a\nb\nc\nd\nE\nf\n",
            "A\nb\nc\nd\nE\nf\n",
        );
        clean("a\nc\nd\ne\n", "a\nb\nc\nX\nd\ne\n", "a\nc\nX\nd\ne\n");
        clean("a\nX\nc\nd\ne\n", "a\nX\nc\nd\n", "a\nX\nc\nd\n");
        clean(base, "", "");
        let (text, conflict) = merged(base, "a\n1\nc\nd\ne", "a\n2\n3\nc\nd\ne\n");
        assert!(conflict);
        assert_eq!(
            text,
            "a\n<<<<<<< nova: current\n1\n======= nova\n2\n3\n>>>>>>> nova: yours\nc\nd\ne"
        );
        // 两边各加在末尾，没有换行符也不能粘在一起。
        let (text, conflict) = merged("", "一", "二");
        assert!(conflict && text.contains("一\n=======") && text.contains("二\n>>>>>>>"));
    }

    /// 随机改动：没有冲突时，两边的改动都在结果里，而且换边结果一样。
    #[test]
    fn never_drops_a_change() {
        let mut seed = 7_u64;
        let mut random = |limit: u64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) % limit
        };
        for round in 0..2000 {
            let base: Vec<String> = (0..12).map(|n| format!("{n}\n")).collect();
            let mut edit = |name: &str| {
                let mut lines = base.clone();
                for n in 0..2 {
                    let at = random(lines.len() as u64) as usize;
                    match random(3) {
                        0 => lines[at] = format!("{name}{round}{n}\n"),
                        1 => lines.insert(at, format!("{name}{round}{n}\n")),
                        _ => drop(lines.remove(at)),
                    }
                }
                lines
            };
            let (ours, theirs) = (edit("x"), edit("y"));
            let (text, conflict) = merged(&base.concat(), &ours.concat(), &theirs.concat());
            for side in [&ours, &theirs] {
                for line in side.iter().filter(|line| !base.contains(line)) {
                    assert!(text.contains(line.as_str()), "{ours:?} {theirs:?} {text}");
                }
            }
            if !conflict {
                let gone = |line: &&String| !ours.contains(line) || !theirs.contains(line);
                for line in base.iter().filter(gone) {
                    assert!(!text.lines().any(|l| l == line.trim_end()), "{text}");
                }
                assert_eq!(
                    merged(&base.concat(), &theirs.concat(), &ours.concat()).0,
                    text
                );
            }
        }
    }

    struct Folders(PathBuf);

    impl Folders {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("nova-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("work")).unwrap();
            Self(dir)
        }

        fn at(&self, name: &str) -> Snapshot {
            Snapshot::new(self.0.join("store"), self.0.join(name)).named(name)
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn read(&self, path: &str) -> String {
            fs::read_to_string(self.0.join(path)).unwrap_or_else(|_| "没有".into())
        }
    }

    #[test]
    fn copies_merge_back_without_touching_each_other() {
        let f = Folders::new("merge");
        f.write("work/a.txt", "1\n2\n3\n4\n5\n");
        f.write("work/dir/b.txt", "b\n");
        f.write("work/dir/gone.txt", "x\n");
        f.write("work/.env", "secret");
        f.write("work/.gitignore", ".env\n");
        let start = f.at("work").take().unwrap();
        for name in ["one", "two"] {
            assert!(f.at(name).write_out(None, &start).unwrap().is_empty());
            assert_eq!(f.at(name).take().unwrap(), start);
        }
        assert_eq!(f.read("one/.env"), "没有", "被忽略的文件不进副本");

        f.write("one/a.txt", "一\n2\n3\n4\n5\n");
        fs::remove_file(f.0.join("one/dir/gone.txt")).unwrap();
        f.write("two/a.txt", "1\n2\n3\n4\n五\n");
        f.write("two/new/n.txt", "new\n");
        // 一个副本新建的文件，被另一个副本新加的规则忽略，也不能丢。
        f.write("one/.gitignore", ".env\nnew\n");
        assert_eq!(f.read("work/a.txt"), "1\n2\n3\n4\n5\n");

        let work = f.at("work");
        let mut result = start.clone();
        for name in ["one", "two"] {
            let theirs = f.at(name).take().unwrap();
            let merged = work.merge(&start, &result, &theirs).unwrap();
            assert!(merged.conflicts.is_empty() && merged.skipped.is_empty());
            result = merged.tree;
        }
        work.write_out(Some(&start), &result).unwrap();
        assert_eq!(f.read("work/a.txt"), "一\n2\n3\n4\n五\n");
        assert_eq!(f.read("work/new/n.txt"), "new\n");
        assert_eq!(f.read("work/dir/gone.txt"), "没有");
        assert_eq!(f.read("work/dir/b.txt"), "b\n");
        assert_eq!(f.read("work/.env"), "secret");
        assert_eq!(work.take().unwrap(), result);
        assert_eq!(
            work.changed_paths(&start, &result).unwrap(),
            [".gitignore", "a.txt", "dir/gone.txt", "new/n.txt"]
        );

        // 撤回就是反过来再合一次，之后自己改的别处要留着。
        f.write("work/dir/b.txt", "我改的\n");
        let now = work.take().unwrap();
        let undone = work.merge(&result, &now, &start).unwrap();
        assert!(undone.conflicts.is_empty());
        work.write_out(Some(&now), &undone.tree).unwrap();
        assert_eq!(f.read("work/a.txt"), "1\n2\n3\n4\n5\n");
        assert_eq!(f.read("work/dir/b.txt"), "我改的\n");
        assert!(!f.0.join("work/new").exists());
        fs::remove_dir_all(&f.0).unwrap();
    }

    #[test]
    fn reports_every_kind_of_conflict() {
        let f = Folders::new("conflict");
        for name in ["text", "deleted", "edited", "image", "same"] {
            f.write(&format!("work/{name}"), "old\n");
        }
        let start = f.at("work").take().unwrap();
        f.at("one").write_out(None, &start).unwrap();
        f.at("two").write_out(None, &start).unwrap();
        for (path, text) in [
            ("one/text", "1\n"),
            ("two/text", "2\n"),
            ("one/edited", "改\n"),
            ("two/deleted", "改\n"),
            ("one/image", "\0one"),
            ("two/image", "\0two"),
            ("one/same", "一样\n"),
            ("two/same", "一样\n"),
            ("one/place", "文件"),
            ("two/place/inner", "文件夹"),
        ] {
            f.write(path, text);
        }
        fs::remove_file(f.0.join("one/deleted")).unwrap();
        fs::remove_file(f.0.join("two/edited")).unwrap();
        let (one, two) = (f.at("one").take().unwrap(), f.at("two").take().unwrap());
        let snapshot = f.at("one");
        let merged = snapshot.merge(&start, &one, &two).unwrap();
        let found: BTreeMap<_, _> = merged
            .conflicts
            .iter()
            .map(|conflict| (conflict.path.as_str(), conflict.marked))
            .collect();
        let expected = [
            ("deleted", false),
            ("edited", false),
            ("image", false),
            ("place/inner", false),
            ("text", true),
        ];
        assert_eq!(found, BTreeMap::from(expected));
        snapshot.write_out(Some(&one), &merged.tree).unwrap();
        assert!(f.read("one/text").contains("1\n======= nova\n2\n"));
        assert_eq!(f.read("one/image"), "\0one");
        assert_eq!(
            (f.read("one/deleted"), f.read("one/edited")),
            ("改\n".into(), "改\n".into())
        );
        let paths = ["text".to_string(), "image".into(), "none".into()];
        assert_eq!(snapshot.marked(&merged.tree, &paths).unwrap(), ["text"]);
        assert!(snapshot.marked(&one, &paths).unwrap().is_empty());
        let chosen = ["text", "deleted", "place/inner"].map(String::from);
        let picked = snapshot.pick(&merged.tree, &two, &chosen).unwrap();
        snapshot.write_out(Some(&merged.tree), &picked).unwrap();
        assert_eq!(f.read("one/text"), "2\n");
        assert_eq!(f.read("one/place/inner"), "文件夹");
        fs::remove_dir_all(&f.0).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn links_cannot_lead_outside_the_copy() {
        let f = Folders::new("links");
        f.write("outside/secret", "x");
        f.write("work/dir/a", "a");
        for (to, at) in [
            ("../../outside", "work/dir/up"),
            ("/etc", "work/abs"),
            ("dir/a", "work/inside"),
        ] {
            std::os::unix::fs::symlink(to, f.0.join(at)).unwrap();
        }
        let start = f.at("work").take().unwrap();
        let skipped = f.at("one").write_out(None, &start).unwrap();
        assert_eq!(skipped, ["abs", "dir/up"]);
        assert_eq!(f.read("one/inside"), "a");
        fs::remove_dir_all(&f.0).unwrap();
    }
}
