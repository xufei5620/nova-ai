//! 下载一个大文件：分成小段同时下载，断了接着下，服务器不支持分段就按顺序下。

use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{self, Read as _, Seek as _, SeekFrom, Write as _},
    path::{Path, PathBuf},
    sync::{
        Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use reqwest::{
    StatusCode,
    blocking::{Client, Response},
    header::{CONTENT_RANGE, ETAG, LAST_MODIFIED, RANGE},
};
use serde::{Deserialize, Serialize};

use crate::{Cancel, Error, Progress, files, net};

const PIECE: u64 = 8 << 20;
/// 一个文件最多同时下几段。
const PER_FILE: usize = 4;
/// 所有工具加起来最多用几个连接，给聊天和别的程序留出网络。
const IN_TOTAL: usize = 12;
const ATTEMPTS: u32 = 5;
/// 照现在的速度还要这么久，就算太慢。
const TOO_LONG: Duration = Duration::from_secs(10 * 60);
/// 速度按最近这段时间算。
const WINDOW: Duration = Duration::from_secs(20);

#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub client: &'a Client,
    pub url: &'a str,
    pub path: &'a Path,
    /// 已知的校验值。和上次一样才接着下。
    pub digest: Option<&'a str>,
    pub size: Option<u64>,
    /// 太慢就放弃，还有别的地方可以下。
    pub may_switch: bool,
}

/// 下载到 `path`。网络断了会留着下好的部分，下次用同样的路径接着下；用完要 [`remove`]。
pub fn download(
    request: &Request,
    cancel: &Cancel,
    progress: &dyn Fn(Progress),
) -> Result<(), Error> {
    if let Some(parent) = request.path.parent() {
        fs::create_dir_all(parent)?;
    }
    let result = fetch(request, cancel, progress);
    // 取消和不支持的情况不留半个文件，断网和太慢的留着。
    if matches!(result, Err(Error::Cancelled | Error::Io(_))) {
        remove(request.path);
    }
    result
}

/// 删掉下载的文件和它的进度记录。
pub fn remove(path: &Path) {
    let _ = fs::remove_file(path);
    let _ = fs::remove_file(record(path));
}

fn record(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".json");
    path.with_file_name(name)
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Pieces {
    /// 同一个文件的凭据。
    id: String,
    size: u64,
    done: Vec<bool>,
}

fn network(reason: impl std::fmt::Display) -> Error {
    Error::Network(reason.to_string())
}

fn header(response: &Response, name: reqwest::header::HeaderName) -> Option<&str> {
    response.headers().get(name)?.to_str().ok()
}

/// `bytes 0-0/1234` 里的总大小。
fn total(response: &Response) -> Option<u64> {
    header(response, CONTENT_RANGE)?
        .rsplit_once('/')?
        .1
        .parse()
        .ok()
}

fn check_size(request: &Request, size: u64) -> Result<(), Error> {
    match request.size {
        Some(expected) if expected != size => Err(Error::Untrusted(format!(
            "{size} bytes, expected {expected}"
        ))),
        _ => Ok(()),
    }
}

fn fetch(request: &Request, cancel: &Cancel, progress: &dyn Fn(Progress)) -> Result<(), Error> {
    let first = retry(&AtomicBool::new(false), cancel, |_| {
        let sent = request.client.get(request.url).header(RANGE, "bytes=0-0");
        accept(sent.send().map_err(net::network)?)
    })?;
    let size = match (first.status(), total(&first)) {
        (StatusCode::PARTIAL_CONTENT, Some(size)) if size > 0 => size,
        (StatusCode::PARTIAL_CONTENT, _) => return Err(network("unexpected range")),
        _ => return in_order(request, first, cancel, progress),
    };
    check_size(request, size)?;
    let tag = header(&first, ETAG).map(String::from);
    let id = request
        .digest
        .or(tag.as_deref())
        .or(header(&first, LAST_MODIFIED))
        .unwrap_or_default();
    let mut pieces = Pieces {
        id: id.into(),
        size,
        done: vec![false; size.div_ceil(PIECE) as usize],
    };
    drop(first);

    let saved = files::read(&record(request.path)).ok().flatten();
    let saved = saved.and_then(|text| serde_json::from_str::<Pieces>(&text).ok());
    if let Some(saved) = saved
        && !saved.id.is_empty()
        && (&saved.id, saved.size, saved.done.len()) == (&pieces.id, size, pieces.done.len())
        && fs::metadata(request.path).is_ok_and(|file| file.len() == size)
    {
        pieces = saved;
    } else {
        remove(request.path);
        // 先占好位置，磁盘不够马上就知道。
        File::create(request.path)?.set_len(size)?;
    }
    in_pieces(request, tag.as_deref(), pieces, cancel, progress)
}

fn accept(response: Response) -> Result<Response, Failure> {
    let status = response.status();
    if matches!(status, StatusCode::OK | StatusCode::PARTIAL_CONTENT) {
        return Ok(response);
    }
    let error = network(format!("HTTP {}", status.as_u16()));
    let busy = status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS;
    Err(match busy {
        true => Failure::Again(error),
        // 403、404 再试也没用。
        false => Failure::Stop(error),
    })
}

enum Failure {
    Again(Error),
    Stop(Error),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Again(error)
    }
}

/// 出错后等一等再试，等得越来越久。有进展（返回 `true`）就重新数次数。
fn retry<T>(
    stop: &AtomicBool,
    cancel: &Cancel,
    mut attempt: impl FnMut(&mut bool) -> Result<T, Failure>,
) -> Result<T, Error> {
    let mut failures = 0;
    loop {
        cancel.check()?;
        let mut advanced = false;
        let error = match attempt(&mut advanced) {
            Ok(value) => return Ok(value),
            Err(Failure::Stop(error)) => return Err(error),
            Err(Failure::Again(error)) => error,
        };
        failures = if advanced { 1 } else { failures + 1 };
        if failures >= ATTEMPTS {
            return Err(error);
        }
        let until = Instant::now() + Duration::from_millis(500 << failures);
        while Instant::now() < until {
            cancel.check()?;
            if stop.load(Ordering::Relaxed) {
                return Err(error);
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

/// 服务器不支持分段，只能从头下到尾。
fn in_order(
    request: &Request,
    first: Response,
    cancel: &Cancel,
    progress: &dyn Fn(Progress),
) -> Result<(), Error> {
    let _permit = Permit::take(&AtomicBool::new(false), cancel)?;
    let mut ready = Some(first);
    retry(&AtomicBool::new(false), cancel, |_| {
        let mut response = match ready.take() {
            Some(response) => response,
            None => accept(
                request
                    .client
                    .get(request.url)
                    .send()
                    .map_err(net::network)?,
            )?,
        };
        let size = response.content_length();
        let stop = |error| Failure::Stop(Error::Io(error));
        let mut file = File::create(request.path).map_err(stop)?;
        let mut buffer = vec![0; 1 << 16];
        let mut speed = Speed::new(0);
        let mut done = 0;
        loop {
            cancel.check().map_err(Failure::Stop)?;
            let read = response.read(&mut buffer).map_err(network)?;
            if read == 0 {
                break;
            }
            file.write_all(&buffer[..read]).map_err(stop)?;
            done += read as u64;
            if let Some(bytes) = speed.update(done) {
                progress(Progress::Downloading {
                    done,
                    total: size,
                    speed: bytes,
                });
                if request.may_switch && size.is_some_and(|size| speed.too_slow(size - done)) {
                    return Err(Failure::Stop(Error::Slow));
                }
            }
        }
        if size.is_some_and(|size| size != done) {
            return Err(network("incomplete download").into());
        }
        check_size(request, done).map_err(Failure::Stop)?;
        file.sync_all().map_err(stop)
    })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn in_pieces(
    request: &Request,
    tag: Option<&str>,
    pieces: Pieces,
    cancel: &Cancel,
    progress: &dyn Fn(Progress),
) -> Result<(), Error> {
    let size = pieces.size;
    let length = |index: usize| PIECE.min(size - index as u64 * PIECE);
    let left: VecDeque<usize> = (0..pieces.done.len())
        .filter(|index| !pieces.done[*index])
        .collect();
    if left.is_empty() {
        return Ok(());
    }
    let kept = size - left.iter().map(|index| length(*index)).sum::<u64>();
    let workers = PER_FILE.min(left.len());
    let done = AtomicU64::new(kept);
    let stop = AtomicBool::new(false);
    let (left, pieces) = (Mutex::new(left), Mutex::new(pieces));
    let failed: Mutex<Option<Error>> = Mutex::new(None);

    let work = || -> Result<(), Error> {
        let mut file = File::options().write(true).open(request.path)?;
        while !stop.load(Ordering::Relaxed) {
            let permit = Permit::take(&stop, cancel)?;
            let Some(index) = lock(&left).pop_front() else {
                return Ok(());
            };
            let start = index as u64 * PIECE;
            let end = start + length(index);
            let mut at = start;
            file.seek(SeekFrom::Start(start))?;
            retry(&stop, cancel, |advanced| {
                let sent = request.client.get(request.url);
                let sent = sent.header(RANGE, format!("bytes={at}-{}", end - 1));
                let mut response = accept(sent.send().map_err(net::network)?)?;
                // 下到一半时官网换了新版，拼起来的文件不能用。
                if response.status() != StatusCode::PARTIAL_CONTENT
                    || total(&response) != Some(size)
                    || header(&response, ETAG) != tag
                {
                    return Err(Failure::Stop(network("the file changed")));
                }
                let mut buffer = vec![0; 1 << 16];
                while at < end {
                    if stop.load(Ordering::Relaxed) {
                        return Err(Failure::Stop(Error::Cancelled));
                    }
                    cancel.check().map_err(Failure::Stop)?;
                    let most = buffer.len().min((end - at) as usize);
                    let read = response.read(&mut buffer[..most]).map_err(network)?;
                    if read == 0 {
                        return Err(network("incomplete download").into());
                    }
                    file.write_all(&buffer[..read])
                        .map_err(|error| Failure::Stop(error.into()))?;
                    at += read as u64;
                    done.fetch_add(read as u64, Ordering::Relaxed);
                    *advanced = true;
                }
                Ok(())
            })?;
            drop(permit);
            let mut pieces = lock(&pieces);
            pieces.done[index] = true;
            if !pieces.id.is_empty() {
                file.sync_data()?;
                let text = serde_json::to_string(&*pieces).map_err(io::Error::from)?;
                files::write(&record(request.path), &text)?;
            }
        }
        Ok(())
    };

    thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    if let Err(error) = work() {
                        lock(&failed).get_or_insert(error);
                        stop.store(true, Ordering::Relaxed);
                    }
                })
            })
            .collect();
        let mut speed = Speed::new(kept);
        while handles.iter().any(|handle| !handle.is_finished()) {
            let now = done.load(Ordering::Relaxed);
            if let Some(bytes) = speed.update(now) {
                progress(Progress::Downloading {
                    done: now,
                    total: Some(size),
                    speed: bytes,
                });
                if request.may_switch && speed.too_slow(size - now) {
                    lock(&failed).get_or_insert(Error::Slow);
                    stop.store(true, Ordering::Relaxed);
                }
            }
            thread::sleep(Duration::from_millis(50));
        }
    });
    cancel.check()?;
    match failed.into_inner().unwrap_or_else(PoisonError::into_inner) {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// 最近一段时间的平均速度。
struct Speed {
    samples: VecDeque<(Instant, u64)>,
    started: Instant,
}

impl Speed {
    fn new(done: u64) -> Self {
        let now = Instant::now();
        Self {
            samples: [(now, done)].into(),
            started: now,
        }
    }

    /// 每四分之一秒算一次，返回每秒多少字节。
    fn update(&mut self, done: u64) -> Option<u64> {
        let now = Instant::now();
        if now - self.samples.back()?.0 < Duration::from_millis(250) {
            return None;
        }
        self.samples.push_back((now, done));
        while self.samples.len() > 2 && now - self.samples[0].0 > WINDOW {
            self.samples.pop_front();
        }
        Some(self.rate())
    }

    fn rate(&self) -> u64 {
        let (Some(first), Some(last)) = (self.samples.front(), self.samples.back()) else {
            return 0;
        };
        let seconds = (last.0 - first.0).as_secs_f64();
        ((last.1 - first.1) as f64 / seconds.max(0.001)) as u64
    }

    fn too_slow(&self, left: u64) -> bool {
        self.started.elapsed() > WINDOW && left / self.rate().max(1) > TOO_LONG.as_secs()
    }
}

/// 一个网络连接的名额，所有下载共用。
struct Permit;

static FREE: Mutex<usize> = Mutex::new(IN_TOTAL);
static RETURNED: Condvar = Condvar::new();

impl Permit {
    fn take(stop: &AtomicBool, cancel: &Cancel) -> Result<Self, Error> {
        let mut free = lock(&FREE);
        while *free == 0 {
            cancel.check()?;
            if stop.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            free = RETURNED
                .wait_timeout(free, Duration::from_millis(200))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        *free -= 1;
        Ok(Self)
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        *lock(&FREE) += 1;
        RETURNED.notify_one();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        io::{BufRead as _, BufReader},
        net::TcpListener,
        sync::Arc,
    };

    use super::*;

    #[derive(Clone, Default)]
    pub(crate) struct Page {
        pub body: Vec<u8>,
        /// 支持分段。
        pub ranges: bool,
        /// 每次最多发这么多就断开。
        pub cut: Option<usize>,
        /// 发完前几个请求后只返回 403。
        pub forbid_after: Option<usize>,
    }

    /// 按路径返回固定内容的本机服务，同时记下每次请求的范围。
    pub(crate) fn serve(pages: Vec<(&str, Page)>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let log = Arc::new(Mutex::new(Vec::new()));
        let pages: Arc<Vec<_>> = Arc::new(
            pages
                .into_iter()
                .map(|(path, page)| (path.to_string(), page))
                .collect(),
        );
        let seen = log.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let (pages, seen) = (pages.clone(), seen.clone());
                thread::spawn(move || {
                    let mut stream = stream.unwrap();
                    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                    let path = lines.next().unwrap().unwrap();
                    let path = path.split(' ').nth(1).unwrap().to_string();
                    let mut range = None;
                    for line in lines.map_while(Result::ok).take_while(|l| !l.is_empty()) {
                        if let Some(value) = line.to_lowercase().strip_prefix("range: bytes=") {
                            range = Some(value.to_string());
                        }
                    }
                    let count = {
                        let mut seen = lock(&seen);
                        seen.push(format!("{path} {}", range.clone().unwrap_or_default()));
                        seen.len()
                    };
                    let page = pages.iter().find(|(name, _)| *name == path);
                    let Some((_, page)) = page else {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        return;
                    };
                    if page.forbid_after.is_some_and(|after| count > after) {
                        let _ = stream.write_all(
                            b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        return;
                    }
                    let (head, body) = match range.filter(|_| page.ranges) {
                        Some(range) => {
                            let (from, to) = range.split_once('-').unwrap();
                            let (from, to): (usize, usize) =
                                (from.parse().unwrap(), to.parse().unwrap());
                            (
                                format!(
                                    "206 Partial Content\r\nETag: \"a\"\r\nContent-Range: bytes {from}-{to}/{}",
                                    page.body.len()
                                ),
                                &page.body[from..=to],
                            )
                        }
                        None => ("200 OK".to_string(), &page.body[..]),
                    };
                    let head = format!(
                        "HTTP/1.1 {head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ =
                        stream.write_all(&body[..page.cut.unwrap_or(body.len()).min(body.len())]);
                });
            }
        });
        (base, log)
    }

    fn sample(size: usize) -> Vec<u8> {
        (0..size).map(|i| (i * 7 + i / 251) as u8).collect()
    }

    fn get(base: &str, path: &Path, cancel: &Cancel) -> Result<(), Error> {
        let client = Client::builder().no_proxy().build().unwrap();
        let request = Request {
            client: &client,
            url: &format!("{base}/file"),
            path,
            digest: None,
            size: None,
            may_switch: false,
        };
        download(&request, cancel, &|_| {})
    }

    #[test]
    fn downloads_in_pieces_and_in_order() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.bin");
        let body = sample((PIECE * 3 + 12345) as usize);
        for ranges in [true, false] {
            let page = Page {
                body: body.clone(),
                ranges,
                ..Page::default()
            };
            let (base, log) = serve(vec![("/file", page)]);
            get(&base, &path, &Cancel::default()).unwrap();
            assert!(fs::read(&path).unwrap() == body);
            // 先问一次支不支持分段，再下四段。
            assert_eq!(lock(&log).len(), if ranges { 5 } else { 1 });
            remove(&path);
            assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn goes_on_after_the_connection_drops() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.bin");
        let body = sample((PIECE + 1000) as usize);
        let page = Page {
            body: body.clone(),
            ranges: true,
            cut: Some(PIECE as usize / 2 + 7),
            ..Page::default()
        };
        let (base, log) = serve(vec![("/file", page)]);
        get(&base, &path, &Cancel::default()).unwrap();
        assert!(fs::read(&path).unwrap() == body);
        let second = format!("/file {}-{}", PIECE / 2 + 7, PIECE - 1);
        assert!(lock(&log).contains(&second), "从断的地方接着下");
    }

    #[test]
    fn keeps_finished_pieces_for_the_next_time() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.bin");
        let body = sample((PIECE * 6) as usize);
        let page = |forbid_after| Page {
            body: body.clone(),
            ranges: true,
            forbid_after,
            ..Page::default()
        };
        let (base, _) = serve(vec![("/file", page(Some(5)))]);
        let result = get(&base, &path, &Cancel::default());
        assert!(matches!(result, Err(Error::Network(text)) if text.contains("403")));
        let text = fs::read_to_string(record(&path)).unwrap();
        let kept: Pieces = serde_json::from_str(&text).unwrap();
        let kept = kept.done.iter().filter(|done| **done).count();
        assert!(kept > 0);

        let (base, log) = serve(vec![("/file", page(None))]);
        get(&base, &path, &Cancel::default()).unwrap();
        assert!(fs::read(&path).unwrap() == body);
        assert_eq!(lock(&log).len(), 1 + 6 - kept);
    }

    #[test]
    fn cancelling_leaves_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.bin");
        let page = Page {
            body: sample(1000),
            ranges: true,
            ..Page::default()
        };
        let (base, _) = serve(vec![("/file", page)]);
        let cancel = Cancel::default();
        cancel.cancel();
        assert!(matches!(get(&base, &path, &cancel), Err(Error::Cancelled)));
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 0);
    }
}
