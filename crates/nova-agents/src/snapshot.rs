use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs, io,
    io::{Read as _, Write as _},
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use ignore::WalkBuilder;
use nova_core::tr;
use serde::{Deserialize, Serialize};
use sha1::{Digest as _, Sha1};

use crate::patch::git_patch;

/// 记录一次最多花的时间。超过说明文件夹太大，不适合当工作文件夹。
const TIMEOUT: Duration = Duration::from_secs(120);
/// 更大的文件只记录有没有变，不保存内容。
const MAX_STORED: u64 = 32 * 1024 * 1024;
/// 修改时间离现在太近的文件，下次仍要重新读：同一时刻可能再被改一次而时间不变。
const SETTLE: Duration = Duration::from_secs(2);
/// 自动生成的文件夹，里面的文件多而且不需要审阅。
const GENERATED: [&str; 4] = ["node_modules", ".venv", "__pycache__", ".git"];
const INDEX: &str = "nova-index.json";
/// 被忽略的单个文件（例如 `.env`）不大时也留一份，免得被改坏、删掉后找不回来。
const MAX_IGNORED: u64 = 1024 * 1024;
const MAX_IGNORED_COUNT: usize = 1000;

const FILE: u32 = 0o100644;
const EXECUTABLE: u32 = 0o100755;
pub(crate) const LINK: u32 = 0o120000;
const TREE: u32 = 0o40000;
/// 没有保存内容的条目：太大的文件。旧记录里是嵌套的 Git 仓库。
pub(crate) const OPAQUE: u32 = 0o160000;

/// 记录工作文件夹某一刻的内容，用来找出之后的全部改动，包括命令改的文件。
///
/// 内容按 Git 的对象格式存在应用自己的文件夹里，不需要安装 Git，也不碰用户的仓库。
/// 以前版本用 Git 命令做的记录可以接着用。`.gitignore` 里的文件不记录。
#[derive(Debug, Clone)]
pub struct Snapshot {
    store: PathBuf,
    cwd: PathBuf,
    index: PathBuf,
    /// 同时记录两次时，后写的不能盖掉先写的。复制出来的共用一把锁。
    lock: Arc<Mutex<()>>,
}

/// 不能记录或恢复的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotError(pub String);

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<io::Error> for SnapshotError {
    fn from(error: io::Error) -> Self {
        Self(error.to_string())
    }
}

pub(crate) type Result<T> = std::result::Result<T, SnapshotError>;
pub(crate) type Id = [u8; 20];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Node {
    pub mode: u32,
    pub id: Id,
}

/// 路径用正斜杠，相对于工作文件夹。
pub(crate) type Files = BTreeMap<String, Node>;

/// 上次记录时的文件状态，大小和时间都没变就不用再读一遍。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Known {
    mode: u32,
    id: String,
    size: u64,
    /// 为空时不能只凭时间判断。
    modified: Option<u128>,
}

impl Snapshot {
    /// `store` 是这个会话专用的文件夹。
    pub fn new(store: PathBuf, cwd: PathBuf) -> Self {
        let index = store.join(INDEX);
        Self {
            store,
            cwd,
            index,
            lock: Arc::default(),
        }
    }

    pub(crate) fn store(&self) -> &Path {
        &self.store
    }

    /// 几个文件夹共用一个 `store` 时，每个文件夹起一个不同的名字。共用之后，
    /// 一个文件夹的记录可以写到另一个文件夹里，相同的内容也只存一份。
    pub fn named(mut self, name: &str) -> Self {
        self.index = self.store.join(format!("{name}.json"));
        self
    }

    fn locked(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// 记录当前内容，返回它的编号。
    pub fn take(&self) -> Result<String> {
        self.record_all(false)
    }

    /// 和 [`Self::take`] 一样，另外从现在起也记录被忽略的小文件。被忽略的文件夹仍然不记录。
    pub fn take_with_ignored(&self) -> Result<String> {
        self.record_all(true)
    }

    fn record_all(&self, ignored: bool) -> Result<String> {
        let _lock = self.locked();
        fs::create_dir_all(self.store.join("objects"))?;
        let started = SystemTime::now();
        let deadline = Instant::now() + TIMEOUT;
        let known = self.known();
        let mut paths = self.walk(deadline, ignored)?;
        // 记录过的文件后来被忽略，或所在文件夹读不了，仍然接着记录。
        paths.extend(known.keys().cloned());

        let (mut files, mut seen) = (Files::new(), BTreeMap::new());
        for path in paths {
            if Instant::now() > deadline {
                return Err(too_large());
            }
            let old = known.get(&path);
            let entry = match self.record(&path, old, started) {
                Ok(entry) => entry,
                // 读不了的文件（例如被别的程序占用）保持上次的记录。
                Err(_) => old.cloned(),
            };
            if let Some(entry) = entry
                && let Some(id) = parse_id(&entry.id)
            {
                let mode = entry.mode;
                files.insert(path.clone(), Node { mode, id });
                seen.insert(path, entry);
            }
        }
        let tree = self.write_tree(&files.iter().collect::<Vec<_>>(), 0)?;
        self.remember(&seen)?;
        Ok(hex(&tree))
    }

    fn known(&self) -> BTreeMap<String, Known> {
        fs::read(&self.index)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default()
    }

    fn remember(&self, known: &BTreeMap<String, Known>) -> io::Result<()> {
        self.publish(&self.index, &serde_json::to_vec(known)?)
    }

    /// 两次记录之间的差异，统一差异格式。
    pub fn diff(&self, from: &str, to: &str) -> Result<String> {
        let (from, to) = (self.read(from)?, self.read(to)?);
        // 旧记录里嵌套的仓库没有内容，不能把里面的文件都当成新建的。
        let unknown: Vec<_> = from
            .iter()
            .filter(|(path, node)| node.mode == OPAQUE && !to.contains_key(*path))
            .map(|(path, _)| format!("{path}/"))
            .filter(|dir| to.keys().any(|path| path.starts_with(dir)))
            .collect();
        let mut patch = String::new();
        let paths: BTreeSet<_> = from.keys().chain(to.keys()).collect();
        for path in paths {
            let (old, new) = (from.get(path), to.get(path));
            let skip = old.map(|n| n.id) == new.map(|n| n.id)
                || is_generated(path)
                || unknown
                    .iter()
                    .any(|dir| format!("{path}/").starts_with(dir));
            if !skip {
                let old = old.map(|node| self.content(node)).transpose()?;
                let new = new.map(|node| self.content(node)).transpose()?;
                patch.push_str(&git_patch(path, old.as_ref(), new.as_ref()));
            }
        }
        Ok(patch)
    }

    /// 把一个文件恢复成 `tree` 里的内容。当时不存在的文件会被删除。
    pub fn restore(&self, tree: &str, path: &str) -> Result<()> {
        let target = self.target(path)?;
        let files = self.read(tree)?;
        let Some(node) = files.get(path) else {
            return match fs::remove_file(&target) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
                _ => Ok(()),
            };
        };
        self.put(path, &target, node)
    }

    /// 把文件夹从 `from` 的内容改成 `to` 的内容，只动有差别的文件。`from` 为空表示空文件夹。
    /// 返回没能写出的文件：太大而没有保存内容的，以及指向文件夹外面的链接。
    pub fn write_out(&self, from: Option<&str>, to: &str) -> Result<Vec<String>> {
        let _lock = self.locked();
        fs::create_dir_all(&self.cwd)?;
        let from = from.map(|tree| self.read(tree)).transpose()?;
        let (from, to) = (from.unwrap_or_default(), self.read(to)?);
        let mut known = self.known();
        // 先删后写：同一个位置可能从文件变成文件夹，或者只改了大小写。
        for (path, node) in from.iter().filter(|(path, _)| !to.contains_key(*path)) {
            // 太大的文件删了就找不回来。
            if node.mode == OPAQUE {
                continue;
            }
            let target = self.target(path)?;
            match fs::remove_file(&target) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(SnapshotError(format!("{path}: {error}")));
                }
                _ => {}
            }
            // 删空的文件夹一起去掉，里面还有东西时会失败，正好留下。
            let parents = target.ancestors().skip(1);
            for dir in parents.take_while(|dir| *dir != self.cwd) {
                if fs::remove_dir(dir).is_err() {
                    break;
                }
            }
            known.remove(path);
        }
        let mut skipped = Vec::new();
        for (path, node) in &to {
            if from.get(path) == Some(node) {
                continue;
            }
            if node.mode == OPAQUE || (node.mode == LINK && !self.link_stays_inside(path, node)?) {
                skipped.push(path.clone());
                continue;
            }
            let target = self.target(path)?;
            match self.put(path, &target, node) {
                // Windows 上没有权限时不能建链接。
                Err(_) if node.mode == LINK => skipped.push(path.clone()),
                Err(error) => return Err(SnapshotError(format!("{path}: {error}"))),
                Ok(()) => {
                    // 写出的文件即使被 `.gitignore` 忽略，之后也要接着记录，否则会当成被删除。
                    known.insert(
                        path.clone(),
                        Known {
                            mode: node.mode,
                            id: hex(&node.id),
                            size: 0,
                            modified: None,
                        },
                    );
                }
            }
        }
        fs::create_dir_all(&self.store)?;
        self.remember(&known)?;
        Ok(skipped)
    }

    /// 和 [`Self::write_out`] 一样，但写到一半失败时（例如文件被别的程序占用）尽量恢复原样。
    pub fn replace(&self, from: &str, to: &str) -> Result<Vec<String>> {
        self.write_out(Some(from), to).inspect_err(|_| {
            if let Ok(now) = self.take() {
                let _ = self.write_out(Some(&now), from);
            }
        })
    }

    /// 链接是相对的，而且不会指到文件夹外面。
    fn link_stays_inside(&self, path: &str, node: &Node) -> Result<bool> {
        let link = self.load(&node.id)?;
        let link = String::from_utf8_lossy(&link).replace('\\', "/");
        let mut depth = path.matches('/').count() as i32;
        for part in Path::new(&link).components() {
            match part {
                Component::Normal(_) => depth += 1,
                Component::CurDir => {}
                Component::ParentDir => depth -= 1,
                Component::RootDir | Component::Prefix(_) => return Ok(false),
            }
            if depth < 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// 把一个文件的内容写到 `target`，它是 [`Self::target`] 检查过的位置。
    fn put(&self, path: &str, target: &Path, node: &Node) -> Result<()> {
        let Some(content) = self.content(node)? else {
            return Err(SnapshotError(format!(
                "{path}: {}",
                tr(
                    "文件太大，没有保存原来的内容",
                    "the file is too large, so its earlier content was not kept"
                )
            )));
        };
        if let Some(dir) = target.parent() {
            fs::create_dir_all(dir)?;
        }
        // 链接要先去掉，否则会写到它指向的文件里。
        if fs::symlink_metadata(target).is_ok_and(|meta| meta.is_symlink()) {
            fs::remove_file(target)?;
        }
        if node.mode == LINK {
            let _ = fs::remove_file(target);
            return Ok(make_link(&String::from_utf8_lossy(&content), target)?);
        }
        fs::write(target, content)?;
        #[cfg(unix)]
        if node.mode == EXECUTABLE {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(target)?.permissions().mode();
            fs::set_permissions(target, fs::Permissions::from_mode(mode | 0o111))?;
        }
        Ok(())
    }

    /// 删除这个会话的全部记录。
    pub fn remove(store: &Path) -> io::Result<()> {
        match fs::remove_dir_all(store) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    // ---- 工作文件夹 ----

    fn walk(&self, deadline: Instant, ignored: bool) -> Result<BTreeSet<String>> {
        // 文件夹本身读不了时要报错，不能当成空的。
        fs::read_dir(&self.cwd)?;
        let walk = WalkBuilder::new(&self.cwd)
            .standard_filters(false)
            .git_ignore(true)
            .git_global(true)
            .require_git(false)
            .filter_entry(|entry| !is_generated(&entry.file_name().to_string_lossy()))
            .build();
        let mut paths = BTreeSet::new();
        let mut folders = Vec::new();
        for entry in walk {
            if Instant::now() > deadline {
                return Err(too_large());
            }
            let Ok(entry) = entry else { continue };
            if ignored && entry.file_type().is_some_and(|kind| kind.is_dir()) {
                folders.push(entry.path().to_path_buf());
            }
            if entry.file_type().is_some_and(|kind| !kind.is_dir())
                && let Ok(path) = entry.path().strip_prefix(&self.cwd)
                && let Some(path) = slashed(path)
            {
                paths.insert(path);
            }
        }
        let small = |entry: &fs::DirEntry| {
            entry
                .metadata()
                .is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_IGNORED)
        };
        let more: Vec<_> = folders
            .iter()
            .filter_map(|folder| fs::read_dir(folder).ok())
            .flat_map(|entries| entries.flatten())
            .filter_map(|entry| {
                let path = slashed(entry.path().strip_prefix(&self.cwd).ok()?)?;
                (!is_generated(&path) && !paths.contains(&path) && small(&entry)).then_some(path)
            })
            .take(MAX_IGNORED_COUNT)
            .collect();
        paths.extend(more);
        Ok(paths)
    }

    /// 读一个文件并存下内容。已经不存在时返回 `None`。
    fn record(
        &self,
        path: &str,
        known: Option<&Known>,
        started: SystemTime,
    ) -> io::Result<Option<Known>> {
        let full = self.cwd.join(path);
        let meta = match fs::symlink_metadata(&full) {
            Ok(meta) => meta,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let mode = match meta.file_type() {
            kind if kind.is_symlink() => LINK,
            kind if kind.is_file() => file_mode(&meta),
            // 管道、套接字等读了会一直等。
            _ => return Ok(None),
        };
        let time = meta.modified().ok();
        let modified = time
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|time| time.as_nanos());
        let (mode, size) = match mode {
            FILE | EXECUTABLE if meta.len() > MAX_STORED => (OPAQUE, meta.len()),
            mode => (mode, meta.len()),
        };
        if let Some(known) = known
            && known.modified.is_some()
            && (known.mode, known.size, known.modified) == (mode, size, modified)
        {
            return Ok(Some(known.clone()));
        }
        let id = match mode {
            OPAQUE => Sha1::digest(format!("{size} {modified:?}")).into(),
            LINK => {
                let link = fs::read_link(&full)?;
                self.write("blob", link.to_string_lossy().as_bytes())?
            }
            _ => self.write("blob", &fs::read(&full)?)?,
        };
        let settled = time.is_some_and(|time| time + SETTLE < started);
        Ok(Some(Known {
            mode,
            id: hex(&id),
            size,
            modified: modified.filter(|_| settled),
        }))
    }

    /// 恢复时要写的位置。不能跑到工作文件夹外面，也不能碰用户的仓库。
    fn target(&self, path: &str) -> Result<PathBuf> {
        let invalid = || SnapshotError(format!("{path}?"));
        let mut target = self.cwd.clone();
        let parts: Vec<_> = Path::new(path).components().collect();
        for (index, part) in parts.iter().enumerate() {
            let Component::Normal(name) = part else {
                return Err(invalid());
            };
            if name.eq_ignore_ascii_case(".git") {
                return Err(invalid());
            }
            target.push(name);
            let is_link = fs::symlink_metadata(&target).is_ok_and(|meta| meta.is_symlink());
            if is_link && index + 1 < parts.len() {
                return Err(invalid());
            }
        }
        if parts.is_empty() {
            return Err(invalid());
        }
        Ok(target)
    }

    // ---- 存储 ----

    fn object(&self, id: &Id) -> PathBuf {
        let name = hex(id);
        self.store.join("objects").join(&name[..2]).join(&name[2..])
    }

    pub(crate) fn write(&self, kind: &str, data: &[u8]) -> io::Result<Id> {
        let header = format!("{kind} {}\0", data.len());
        let id = Sha1::new()
            .chain_update(&header)
            .chain_update(data)
            .finalize()
            .into();
        let path = self.object(&id);
        if !path.is_file() {
            let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
            encoder.write_all(header.as_bytes())?;
            encoder.write_all(data)?;
            fs::create_dir_all(path.parent().expect("对象都在子文件夹里"))?;
            // 别的文件夹可能正好存了同样的内容，Windows 上这时改名会失败。
            self.publish(&path, &encoder.finish()?)
                .or_else(|error| if path.is_file() { Ok(()) } else { Err(error) })?;
        }
        Ok(id)
    }

    /// 先写临时文件再改名，中途退出不会留下半个文件。
    pub(crate) fn publish(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let partial = self
            .store
            .join(format!("partial-{}-{number}", std::process::id()));
        fs::write(&partial, data)?;
        fs::rename(&partial, path).inspect_err(|_| {
            let _ = fs::remove_file(&partial);
        })
    }

    fn load(&self, id: &Id) -> Result<Vec<u8>> {
        let missing = |error: &dyn fmt::Display| {
            SnapshotError(format!(
                "{}: {error}",
                tr(
                    "之前记录的内容读不出来",
                    "Earlier recorded content could not be read"
                )
            ))
        };
        let file = fs::File::open(self.object(id)).map_err(|error| missing(&error))?;
        let mut data = Vec::new();
        ZlibDecoder::new(file)
            .read_to_end(&mut data)
            .map_err(|error| missing(&error))?;
        let start = data.iter().position(|byte| *byte == 0);
        Ok(data.split_off(start.ok_or_else(|| missing(&"?"))? + 1))
    }

    /// 没有保存内容时是 `None`。
    pub(crate) fn content(&self, node: &Node) -> Result<Option<Vec<u8>>> {
        match node.mode {
            OPAQUE => Ok(None),
            _ => self.load(&node.id).map(Some),
        }
    }

    /// `files` 是同一个文件夹里的全部文件，`skip` 是这个文件夹的路径长度。
    pub(crate) fn write_tree(&self, files: &[(&String, &Node)], skip: usize) -> io::Result<Id> {
        let mut entries: Vec<(String, Node)> = Vec::new();
        let mut rest = files;
        while let Some((path, node)) = rest.first() {
            match path[skip..].split_once('/') {
                None => {
                    entries.push((path[skip..].into(), **node));
                    rest = &rest[1..];
                }
                Some((name, _)) => {
                    let prefix = &path[..skip + name.len() + 1];
                    let count = rest.partition_point(|(path, _)| path.starts_with(prefix));
                    let id = self.write_tree(&rest[..count], prefix.len())?;
                    // Git 排序时把文件夹当成以斜杠结尾。
                    entries.push((format!("{name}/"), Node { mode: TREE, id }));
                    rest = &rest[count..];
                }
            }
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let mut data = Vec::new();
        for (name, node) in &entries {
            data.extend(format!("{:o} {}\0", node.mode, name.trim_end_matches('/')).as_bytes());
            data.extend(node.id);
        }
        self.write("tree", &data)
    }

    pub(crate) fn read(&self, tree: &str) -> Result<Files> {
        let id = parse_id(tree).ok_or_else(|| SnapshotError(format!("{tree}?")))?;
        let mut files = Files::new();
        self.read_tree(&id, "", &mut files)?;
        Ok(files)
    }

    fn read_tree(&self, id: &Id, prefix: &str, files: &mut Files) -> Result<()> {
        let data = self.load(id)?;
        let mut rest = data.as_slice();
        while !rest.is_empty() {
            let parsed = rest.iter().position(|byte| *byte == 0).and_then(|end| {
                let header = String::from_utf8_lossy(&rest[..end]).into_owned();
                let id: Id = rest.get(end + 1..end + 21)?.try_into().ok()?;
                let (mode, name) = header.split_once(' ')?;
                let mode = u32::from_str_radix(mode, 8).ok()?;
                rest = &rest[end + 21..];
                Some((format!("{prefix}{name}"), Node { mode, id }))
            });
            let (path, node) = parsed.ok_or_else(|| SnapshotError(format!("{}?", hex(id))))?;
            if node.mode == TREE {
                self.read_tree(&node.id, &format!("{path}/"), files)?;
            } else {
                files.insert(path, node);
            }
        }
        Ok(())
    }
}

fn too_large() -> SnapshotError {
    SnapshotError(
        tr(
            "这个文件夹里的文件太多，没法记录改动。请选一个小一点的工作文件夹",
            "This folder has too many files to record changes. Choose a smaller working folder",
        )
        .into(),
    )
}

fn is_generated(path: &str) -> bool {
    path.split('/')
        .any(|part| GENERATED.iter().any(|name| part.eq_ignore_ascii_case(name)))
}

fn slashed(path: &Path) -> Option<String> {
    let parts: Option<Vec<_>> = path.iter().map(|part| part.to_str()).collect();
    parts
        .filter(|parts| !parts.is_empty())
        .map(|parts| parts.join("/"))
}

pub(crate) fn hex(id: &Id) -> String {
    id.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn parse_id(text: &str) -> Option<Id> {
    let mut id = [0; 20];
    if text.len() != 40 || !text.is_ascii() {
        return None;
    }
    for (index, byte) in id.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(id)
}

#[cfg(unix)]
fn file_mode(meta: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    if meta.permissions().mode() & 0o100 != 0 {
        EXECUTABLE
    } else {
        FILE
    }
}

#[cfg(not(unix))]
fn file_mode(_: &fs::Metadata) -> u32 {
    FILE
}

#[cfg(unix)]
fn make_link(to: &str, at: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(to, at)
}

#[cfg(windows)]
fn make_link(to: &str, at: &Path) -> io::Result<()> {
    std::os::windows::fs::symlink_file(to, at)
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
        for path in ["../store/HEAD", ".git/config", ""] {
            assert!(snapshot.restore(&before, path).is_err());
        }
        assert!(!work.join(".git").exists());

        Snapshot::remove(&dir.join("store")).unwrap();
        Snapshot::remove(&dir.join("store")).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn keeps_using_records_made_with_git() {
        let dir = folder("git-record");
        let (work, store) = (dir.join("work"), dir.join("store"));
        fs::create_dir_all(work.join("a/b")).unwrap();
        fs::create_dir_all(work.join("node_modules")).unwrap();
        for (path, text) in [
            ("a/b/c", "1\n"),
            ("a.b", "2\n"),
            ("a-b", "3\n"),
            ("空 格", ""),
        ] {
            fs::write(work.join(path), text).unwrap();
        }
        let snapshot = Snapshot::new(store.clone(), work.clone());
        let ours = snapshot.take().unwrap();
        let git = |args: &[&str]| {
            let mut command = std::process::Command::new("git");
            if args[0] == "init" {
                command.args(args).arg(&store);
            } else {
                command.args(["-c", "core.autocrlf=false"]).args(args);
                command.env("GIT_DIR", &store).env("GIT_WORK_TREE", &work);
            }
            let output = command.current_dir(&work).output().unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        };
        fs::remove_dir_all(&store).unwrap();
        git(&["init", "--quiet", "--bare"]);
        fs::write(work.join("node_modules/x"), "").unwrap();
        git(&["add", "--all"]);
        let theirs = git(&["write-tree"]);
        fs::write(work.join("a/b/c"), "改\n").unwrap();
        let after = snapshot.take().unwrap();
        // 以前会记录 node_modules，现在不记录了，不能显示成被删除。
        let diff = snapshot.diff(&theirs, &after).unwrap();
        assert!(
            diff.contains("+改") && !diff.contains("node_modules"),
            "{diff}"
        );
        snapshot.restore(&theirs, "a/b/c").unwrap();
        assert_eq!(snapshot.take().unwrap(), ours);
        git(&["rm", "-r", "--cached", "--quiet", "node_modules"]);
        assert_eq!(git(&["write-tree"]), ours, "编号和 Git 的一致");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn notices_quick_edits_of_the_same_size() {
        let dir = folder("quick");
        let work = dir.join("work");
        let snapshot = Snapshot::new(dir.join("store"), work.clone());
        fs::write(work.join("a"), "1").unwrap();
        let first = snapshot.take().unwrap();
        fs::write(work.join("a"), "2").unwrap();
        assert_ne!(snapshot.take().unwrap(), first);
        // 记录过的文件后来被忽略，不算删除。
        fs::write(work.join(".gitignore"), "a\n").unwrap();
        let ignored = snapshot.take().unwrap();
        let diff = snapshot.diff(&first, &ignored).unwrap();
        assert!(!diff.contains("deleted file"), "{diff}");
        assert!(snapshot.read(&ignored).unwrap().contains_key("a"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn large_files_are_listed_but_not_kept() {
        let dir = folder("large");
        let work = dir.join("work");
        let snapshot = Snapshot::new(dir.join("store"), work.clone());
        let file = fs::File::create(work.join("大.bin")).unwrap();
        file.set_len(MAX_STORED + 1).unwrap();
        let first = snapshot.take().unwrap();
        file.set_len(MAX_STORED + 2).unwrap();
        drop(file);
        let after = snapshot.take().unwrap();
        let diff = snapshot.diff(&first, &after).unwrap();
        assert!(diff.contains("Binary files"), "{diff}");
        assert!(snapshot.restore(&first, "大.bin").is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn never_writes_through_links() {
        let dir = folder("links");
        let work = dir.join("work");
        fs::create_dir_all(work.join("d")).unwrap();
        fs::write(work.join("d/f"), "里面").unwrap();
        fs::write(dir.join("f"), "外面").unwrap();
        let snapshot = Snapshot::new(dir.join("store"), work.clone());
        let before = snapshot.take().unwrap();
        fs::remove_dir_all(work.join("d")).unwrap();
        std::os::unix::fs::symlink(&dir, work.join("d")).unwrap();
        assert!(snapshot.restore(&before, "d/f").is_err());
        fs::remove_file(work.join("d")).unwrap();
        fs::create_dir(work.join("d")).unwrap();
        std::os::unix::fs::symlink(dir.join("f"), work.join("d/f")).unwrap();
        snapshot.restore(&before, "d/f").unwrap();
        assert_eq!(fs::read_to_string(dir.join("f")).unwrap(), "外面");
        assert_eq!(fs::read_to_string(work.join("d/f")).unwrap(), "里面");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn leaves_the_users_repository_alone() {
        let dir = folder("repository");
        let work = dir.join("work");
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(&work)
                .output();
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
