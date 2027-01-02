//! 用官方提供的安装包，都不经过微软商店。装好的位置和官方一致，之后能自己更新。

use std::{
    fs::{self, File},
    io::{self, BufReader, BufWriter},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use flate2::read::GzDecoder;
use nova_core::tr;
use sha2::{Sha256, Sha512};

use crate::{
    Error, Installation, Machine, Method, Source, Tool,
    detect::{CHATGPT_FAMILY, CLAUDE_FAMILY, official_folder},
    download::{self, Request},
    files, find, msix, net, process,
    source::{self, Digest, Found},
    version, workspace,
};

const TIMEOUT: Duration = Duration::from_secs(20 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// 正在看最新版在哪里下载。
    Connecting(Source),
    Downloading {
        done: u64,
        total: Option<u64>,
        /// 每秒多少字节。
        speed: u64,
    },
    Checking,
    /// 前面还有别的工具在安装。
    Waiting,
    Installing,
    /// 已经装好了，正在提前下载它第一次使用要的文件。
    Preparing {
        done: u64,
        total: Option<u64>,
        speed: u64,
    },
}

/// 下载和排队时可以取消。已经开始安装的不能中断，免得留下装了一半的程序。
#[derive(Debug, Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    pub(crate) fn check(&self) -> Result<(), Error> {
        match self.is_cancelled() {
            true => Err(Error::Cancelled),
            false => Ok(()),
        }
    }
}

/// 国内存储桶里的安装包怎么下。索引一直是公开的。
#[derive(Clone, Copy)]
pub enum Bucket<'a> {
    Off,
    /// 直接用公开地址。
    Open,
    /// 每个文件先问一次：传入文件在桶里的路径，返回临时地址，`None` 是这个用户不能用。
    /// 在下载的线程里调用，可以阻塞。
    Ask(&'a dyn Fn(&str) -> Option<String>),
}

pub struct Options<'a> {
    /// 用户同意不走系统代理。
    pub direct: bool,
    pub bucket: Bucket<'a>,
    pub cancel: Cancel,
    pub progress: &'a dyn Fn(Progress),
}

/// 正在走系统代理。下载失败时可以问用户要不要直连。
pub fn behind_proxy(options: &Options, tool: Tool) -> bool {
    net::system_proxy(options, source::website(tool)).is_some()
}

/// 安装。已经装了就直接返回现有的，不重装。
pub fn install(machine: &Machine, tool: Tool, options: &Options) -> Result<Installation, Error> {
    run(machine, tool, options, false)
}

/// `install` 返回 [`Error::NeedsAdmin`] 时，用户同意后再调用。Windows 会弹出确认框。
pub fn install_as_admin(
    machine: &Machine,
    tool: Tool,
    options: &Options,
) -> Result<Installation, Error> {
    run(machine, tool, options, true)
}

fn run(
    machine: &Machine,
    tool: Tool,
    options: &Options,
    admin: bool,
) -> Result<Installation, Error> {
    if !cfg!(windows) {
        return Err(Error::Unsupported);
    }
    if find(machine, tool).is_none() {
        fetch_and_install(machine, tool, options, admin)?;
    }
    let found = find(machine, tool).ok_or_else(|| failed(tool, "not found after installing"))?;
    prepare(machine, &found, options);
    Ok(found)
}

/// 官方的最新版本。查不到时返回 `None`。
pub fn latest(machine: &Machine, tool: Tool, options: &Options) -> Option<String> {
    places(tool, options).into_iter().find_map(|source| {
        let client = net::client(options, source == Source::Bucket).ok()?;
        source::find(&client, tool, source, is_arm(machine))
            .ok()?
            .version
    })
}

/// 更新到官方的最新版，用当初安装的那种办法。返回更新后的情况，`version` 已经填好。
pub fn update(machine: &Machine, tool: Tool, options: &Options) -> Result<Installation, Error> {
    if !cfg!(windows) {
        return Err(Error::Unsupported);
    }
    let found = find(machine, tool).ok_or(Error::NotInstalled)?;
    options.cancel.check()?;
    match (tool, found.method) {
        (Tool::CodexCli | Tool::ClaudeCode | Tool::GrokBuild | Tool::Agy, Method::WinGet) => {
            let id = match tool {
                Tool::ClaudeCode => "Anthropic.ClaudeCode",
                Tool::GrokBuild => "xAI.GrokBuild",
                Tool::Agy => "Google.AntigravityCLI",
                _ => "OpenAI.Codex",
            };
            (options.progress)(Progress::Installing);
            let mut command = Command::new("winget");
            command
                .args(["upgrade", "--id", id, "--exact", "--silent"])
                .args([
                    "--accept-source-agreements",
                    "--accept-package-agreements",
                    "--disable-interactivity",
                ]);
            let output = process::run(&mut command, TIMEOUT)?;
            // 已经是最新版时也返回错误码。
            const NO_UPDATE: i32 = 0x8A15_002B_u32 as i32;
            if output.status.code() != Some(NO_UPDATE) {
                succeeded(tool, &output)?;
            }
        }
        // 装在官方位置的，直接换成新下载的，这样也能走国内的下载地址。
        (Tool::CodexCli | Tool::ClaudeCode | Tool::GrokBuild | Tool::Agy, method)
            if method != Method::Official =>
        {
            (options.progress)(Progress::Installing);
            let mut command = Command::new(&found.path);
            command.arg("update");
            let output = process::run(with_proxy(&mut command, options), TIMEOUT)?;
            succeeded(tool, &output)?;
        }
        _ => {
            let open = process::among(program(tool));
            if !tool.is_command_line() && !open.is_empty() {
                return Err(Error::Running(open));
            }
            fetch_and_install(machine, tool, options, tool == Tool::ClaudeDesktop)?;
        }
    }
    let mut found = find(machine, tool).ok_or(Error::NotInstalled)?;
    found.version = version(&found);
    prepare(machine, &found, options);
    Ok(found)
}

/// 桌面端开着时的进程名，更新前要先退出。应用包由 Windows 自己检查。
fn program(tool: Tool) -> &'static [(&'static str, &'static str)] {
    match tool {
        Tool::DeepSeek => &[("deepseek harness", "DeepSeek Harness")],
        Tool::WorkBuddy => &[("workbuddy", "WorkBuddy")],
        Tool::Antigravity => &[("antigravity", "Antigravity")],
        _ => &[],
    }
}

fn failed(tool: Tool, reason: &str) -> Error {
    let text = tr("安装没有成功", "Installation failed");
    Error::Install(format!("{} {text}: {reason}", tool.name()))
}

fn succeeded(tool: Tool, output: &Output) -> Result<(), Error> {
    if output.status.success() {
        return Ok(());
    }
    let mut text = String::from_utf8_lossy(&output.stderr).into_owned();
    if text.trim().is_empty() {
        text = String::from_utf8_lossy(&output.stdout).into_owned();
    }
    let lines: Vec<_> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let reason = match lines.is_empty() {
        true => output.status.to_string(),
        false => lines[lines.len().saturating_sub(5)..].join("\n"),
    };
    Err(failed(tool, &reason))
}

/// 这些程序不读 Windows 的系统代理，只认环境变量。
fn with_proxy<'a>(command: &'a mut Command, options: &Options) -> &'a mut Command {
    if options.direct {
        for name in ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY"] {
            command.env_remove(name);
        }
    } else if let Some(proxy) = net::system_proxy(options, source::website(Tool::ClaudeCode)) {
        command.env("HTTPS_PROXY", &proxy).env("HTTP_PROXY", proxy);
    }
    command
}

/// ARM 电脑也能运行 x64 的 Nova，所以看电脑本身的处理器。
fn is_arm(machine: &Machine) -> bool {
    machine.env("PROCESSOR_ARCHITECTURE") == Some("ARM64")
        || machine
            .env("PROCESSOR_IDENTIFIER")
            .is_some_and(|text| text.starts_with("ARM"))
}

fn places(tool: Tool, options: &Options) -> Vec<Source> {
    let order = source::order(tool).iter().copied();
    order
        .filter(|source| *source != Source::Bucket || !matches!(options.bucket, Bucket::Off))
        .collect()
}

fn fetch_and_install(
    machine: &Machine,
    tool: Tool,
    options: &Options,
    admin: bool,
) -> Result<(), Error> {
    let extension = match tool {
        Tool::ChatGpt | Tool::ClaudeDesktop => "msix",
        _ => "exe",
    };
    let name = tool.name().replace(' ', "-").to_lowercase();
    let path = machine
        .store("downloads")
        .join(format!("{name}.{extension}"));
    let arm = is_arm(machine);
    let found = fetch(
        &places(tool, options),
        &path,
        options,
        &|source| {
            let client = net::client(options, source == Source::Bucket)?;
            source::find(&client, tool, source, arm)
        },
        &|found, path| genuine(tool, found, path),
    )?;
    let result = {
        let _turn = turn(options)?;
        (options.progress)(Progress::Installing);
        place(machine, tool, &found, &path, options, admin)
    };
    // 等用户同意管理员权限时留着，不用再下一遍。
    if !matches!(
        result,
        Err(Error::NeedsAdmin | Error::Cancelled | Error::Running(_))
    ) {
        download::remove(&path);
    }
    result
}

/// 从存储桶下载。临时地址过期了就重新要一个，接着下。
pub(crate) fn from_bucket(
    request: Request,
    options: &Options,
    progress: &dyn Fn(Progress),
) -> Result<(), Error> {
    let Bucket::Ask(ask) = options.bucket else {
        return download::download(&request, &options.cancel, progress);
    };
    let ask = || source::bucket_key(request.url).and_then(ask);
    signed(request, &ask, &options.cancel, progress)
}

fn signed(
    request: Request,
    ask: &dyn Fn() -> Option<String>,
    cancel: &Cancel,
    progress: &dyn Fn(Progress),
) -> Result<(), Error> {
    let mut renewed = 0;
    loop {
        // 只认同一个文件的地址，后面只能多签名参数。地址里有签名，不写进错误和记录。
        let signed = ask().filter(|url| {
            url.strip_prefix(request.url)
                .is_some_and(|rest| rest.starts_with('?'))
        });
        let signed = signed.ok_or_else(|| {
            Error::Network(
                tr(
                    "登录 Nova 并有余额或订阅时才能用",
                    "needs a Nova account with a balance or subscription",
                )
                .into(),
            )
        })?;
        let request = Request {
            url: &signed,
            ..request
        };
        match download::download(&request, cancel, progress) {
            Err(Error::Network(reason)) if reason == "HTTP 403" && renewed < 3 => renewed += 1,
            result => return result,
        }
    }
}

/// 挨个地方试，直到下到一个没问题的文件。太慢的放到最后再试一次。
fn fetch(
    places: &[Source],
    path: &Path,
    options: &Options,
    look_up: &dyn Fn(Source) -> Result<Found, Error>,
    genuine: &dyn Fn(&Found, &Path) -> Result<(), Error>,
) -> Result<Found, Error> {
    let mut reasons = Vec::new();
    let attempt = |source: Source, may_switch: bool| {
        options.cancel.check()?;
        (options.progress)(Progress::Connecting(source));
        let found = look_up(source)?;
        let client = net::client(options, source == Source::Bucket)?;
        let request = Request {
            client: &client,
            url: &found.url,
            path,
            digest: found.digest.as_ref().map(Digest::text),
            size: found.size,
            may_switch,
        };
        match source {
            Source::Bucket => from_bucket(request, options, options.progress)?,
            _ => download::download(&request, &options.cancel, options.progress)?,
        }
        (options.progress)(Progress::Checking);
        let actual = match &found.digest {
            Some(Digest::Sha256(_)) => Some(Digest::Sha256(files::hash_file::<Sha256>(path)?)),
            Some(Digest::Sha512(_)) => Some(Digest::Sha512(files::hash_file::<Sha512>(path)?)),
            None => None,
        };
        let checked = match actual == found.digest {
            true => genuine(&found, path),
            false => Err(Error::Untrusted(
                tr("校验值不一致", "Checksum mismatch").into(),
            )),
        };
        if checked.is_err() {
            download::remove(path);
        }
        checked.map(|()| found)
    };
    let mut slow = Vec::new();
    for (index, source) in places.iter().enumerate() {
        match attempt(*source, index + 1 < places.len()) {
            Ok(found) => return Ok(found),
            // 这些换个地方下也一样。
            Err(error @ (Error::Cancelled | Error::Io(_))) => return Err(error),
            Err(error) => {
                if matches!(error, Error::Slow) {
                    slow.push(*source);
                }
                reasons.push((*source, error));
            }
        }
    }
    for source in slow {
        match attempt(source, false) {
            Ok(found) => return Ok(found),
            Err(error @ (Error::Cancelled | Error::Io(_))) => return Err(error),
            Err(error) => {
                reasons.retain(|(other, _)| *other != source);
                reasons.push((source, error));
            }
        }
    }
    Err(Error::Everywhere(reasons))
}

/// 下载的文件是不是那家公司做的。npm 的压缩包在解压后再看。
fn genuine(tool: Tool, found: &Found, path: &Path) -> Result<(), Error> {
    match tool {
        Tool::ChatGpt => of_family(path, CHATGPT_FAMILY),
        Tool::ClaudeDesktop => of_family(path, CLAUDE_FAMILY),
        _ if is_npm(found) => Ok(()),
        _ => signed_by(path, makers(tool)),
    }
}

fn is_npm(found: &Found) -> bool {
    found.url.ends_with(".tgz")
}

fn of_family(path: &Path, family: &str) -> Result<(), Error> {
    match msix::identity(path) {
        Some(identity) if identity.family == family => Ok(()),
        _ => Err(Error::Untrusted(
            tr("发布者不对", "Unexpected publisher").into(),
        )),
    }
}

/// 数字签名里的公司名。最后两家没有查到完整的写法，只认名字里有这家公司。
fn makers(tool: Tool) -> &'static [&'static str] {
    match tool {
        Tool::CodexCli => &["OpenAI OpCo, LLC"],
        Tool::ClaudeCode => &["Anthropic, PBC"],
        Tool::GrokBuild => &["X Corp.", "X.AI LLC"],
        Tool::Antigravity | Tool::Agy => &["Google LLC"],
        Tool::DeepSeek => &["*deepseek"],
        Tool::WorkBuddy => &["*tencent"],
        Tool::ChatGpt | Tool::ClaudeDesktop => &[],
    }
}

fn is_maker(signer: &str, makers: &[&str]) -> bool {
    makers.iter().any(|maker| match maker.strip_prefix('*') {
        Some(part) => signer.to_lowercase().contains(part),
        None => signer == *maker,
    })
}

/// 核对 Windows 数字签名，以及签名的公司。
fn signed_by(path: &Path, makers: &[&str]) -> Result<(), Error> {
    #[cfg(windows)]
    let signer = crate::windows::signer(path);
    #[cfg(not(windows))]
    let signer: Option<String> = {
        let _ = path;
        None
    };
    match signer {
        Some(signer) if is_maker(&signer, makers) => Ok(()),
        other => Err(Error::Untrusted(other.unwrap_or_else(|| {
            tr("没有有效的数字签名", "No valid digital signature").into()
        }))),
    }
}

/// 安装一个一个来，下载不受影响。
fn turn(options: &Options) -> Result<MutexGuard<'static, ()>, Error> {
    static TURN: Mutex<()> = Mutex::new(());
    let mut told = false;
    loop {
        options.cancel.check()?;
        match TURN.try_lock() {
            Ok(turn) => return Ok(turn),
            Err(TryLockError::Poisoned(turn)) => return Ok(PoisonError::into_inner(turn)),
            Err(TryLockError::WouldBlock) => {
                if !told {
                    told = true;
                    (options.progress)(Progress::Waiting);
                }
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

fn place(
    machine: &Machine,
    tool: Tool,
    found: &Found,
    path: &Path,
    options: &Options,
    admin: bool,
) -> Result<(), Error> {
    match tool {
        Tool::ChatGpt => add_package(path, CHATGPT_FAMILY, tool, admin),
        // 里面带一个系统服务，Windows 规定一定要管理员同意。
        Tool::ClaudeDesktop => add_package(path, CLAUDE_FAMILY, tool, true),
        Tool::DeepSeek | Tool::WorkBuddy | Tool::Antigravity => {
            let mut command = Command::new(path);
            command.arg("/S");
            if tool == Tool::WorkBuddy {
                command.arg("/currentuser");
            }
            succeeded(tool, &process::run(&mut command, TIMEOUT)?)
        }
        Tool::CodexCli => codex(machine, found, path),
        Tool::ClaudeCode if !is_npm(found) => {
            // 官方安装脚本也是运行它自带的安装命令。这一步还要联网，连不上就直接放好。
            let mut command = Command::new(path);
            command.arg("install");
            match succeeded(
                tool,
                &process::run(with_proxy(&mut command, options), TIMEOUT)?,
            ) {
                Ok(()) => Ok(()),
                Err(_) => program_file(machine, tool, path),
            }
        }
        Tool::ClaudeCode | Tool::GrokBuild | Tool::Agy => {
            if !is_npm(found) {
                return program_file(machine, tool, path);
            }
            let unpacked = path.with_extension("unpacked.exe");
            let result = unpack_program(path, &unpacked)
                .map_err(Error::from)
                .and_then(|()| signed_by(&unpacked, makers(tool)))
                .and_then(|()| program_file(machine, tool, &unpacked));
            let _ = fs::remove_file(&unpacked);
            result
        }
    }
}

fn add_package(path: &Path, family: &str, tool: Tool, admin: bool) -> Result<(), Error> {
    #[cfg(windows)]
    {
        use crate::windows;
        let identity = msix::identity(path).ok_or(Error::Unsupported)?;
        // 已经一样新就不用装。
        if windows::find_package(family)
            .is_some_and(|found| found.healthy && found.version >= identity.version)
        {
            return Ok(());
        }
        windows::add_package(path, family, tool.name(), admin)
    }
    #[cfg(not(windows))]
    {
        let _ = (path, family, tool, admin);
        Err(Error::Unsupported)
    }
}

/// 只有一个程序文件的工具，放到官方的位置，并加到 PATH。
fn program_file(machine: &Machine, tool: Tool, path: &Path) -> Result<(), Error> {
    let folder = official_folder(machine, tool);
    let name = match tool {
        Tool::ClaudeCode => "claude.exe",
        Tool::GrokBuild => "grok.exe",
        _ => "agy.exe",
    };
    swap_in(path, &folder.join(name))?;
    add_to_path(&folder)?;
    Ok(())
}

/// 正在运行的程序不能覆盖，但可以改名。旧的下次再删。
fn swap_in(from: &Path, to: &Path) -> io::Result<()> {
    let folder = to.parent().unwrap_or(to);
    fs::create_dir_all(folder)?;
    let fresh = to.with_extension("nova-new");
    fs::copy(from, &fresh)?;
    let old = to.with_extension("nova-old");
    if to.exists() {
        if fs::remove_file(&old).is_err() && old.exists() {
            fs::rename(&old, files::numbered(&old))?;
        }
        fs::rename(to, &old)?;
    }
    if let Err(error) = fs::rename(&fresh, to) {
        let _ = fs::rename(&old, to);
        let _ = fs::remove_file(&fresh);
        return Err(error);
    }
    for entry in fs::read_dir(folder)?.flatten() {
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "nova-old")
        {
            let _ = fs::remove_file(path);
        }
    }
    Ok(())
}

fn add_to_path(folder: &Path) -> io::Result<()> {
    #[cfg(windows)]
    return crate::windows::add_to_path(folder);
    #[cfg(not(windows))]
    {
        let _ = folder;
        Ok(())
    }
}

fn entries(
    path: &Path,
    mut each: impl FnMut(&Path, &mut dyn io::Read) -> io::Result<bool>,
) -> io::Result<()> {
    let file = BufReader::new(File::open(path)?);
    let mut archive = tar::Archive::new(GzDecoder::new(file));
    for entry in archive.entries()? {
        let mut entry = entry?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let name = entry.path()?.into_owned();
        if each(&name, &mut entry)? {
            return Ok(());
        }
    }
    Ok(())
}

/// 从 npm 包里取出唯一的程序。Grok 的又压缩了一层。
fn unpack_program(path: &Path, to: &Path) -> io::Result<()> {
    let mut done = false;
    entries(path, |name, content| {
        let name = name.to_string_lossy();
        let compressed = name.ends_with(".exe.br");
        if !compressed && !name.ends_with(".exe") {
            return Ok(false);
        }
        let mut file = BufWriter::new(File::create(to)?);
        match compressed {
            true => io::copy(
                &mut brotli_decompressor::Decompressor::new(content, 1 << 16),
                &mut file,
            )?,
            false => io::copy(content, &mut file)?,
        };
        file.into_inner()?.sync_all()?;
        done = true;
        Ok(true)
    })?;
    match done {
        true => Ok(()),
        false => Err(io::Error::new(io::ErrorKind::NotFound, "no program")),
    }
}

/// 和官方安装脚本放成一样的文件夹，这样 `codex update` 照常能用。
fn codex(machine: &Machine, found: &Found, path: &Path) -> Result<(), Error> {
    let version = found.version.as_deref().ok_or(Error::Unsupported)?;
    let root = machine.codex_home().join("packages/standalone");
    let releases = root.join("releases");
    let staging = releases.join(format!(".staging.nova.{}", std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    let result = (|| {
        let target = unpack_codex(path, &staging)?;
        signed_by(&staging.join("bin/codex.exe"), makers(Tool::CodexCli))?;
        let name = format!("{version}-{target}");
        let release = releases.join(&name);
        // 同一版已经在了就用它，可能正在运行。
        if !release.join("bin/codex.exe").is_file() {
            if release.exists() {
                fs::remove_dir_all(&release)?;
            }
            fs::rename(&staging, &release)?;
        }
        let bin = official_folder(machine, Tool::CodexCli);
        #[cfg(windows)]
        {
            let current = root.join("current");
            crate::windows::junction(&current, &release)?;
            crate::windows::junction(&bin, &current.join("bin"))?;
        }
        files::write(&root.join("auto-update-version"), &name)?;
        add_to_path(&bin)?;
        Ok(())
    })();
    let _ = fs::remove_dir_all(&staging);
    result
}

/// 解压到 `folder`，返回包里写的平台名。
fn unpack_codex(path: &Path, folder: &Path) -> io::Result<String> {
    let mut target = None;
    entries(path, |name, content| {
        // `package/vendor/<平台>/bin/codex.exe`
        let mut parts = name.components().skip(2);
        if !name.starts_with("package/vendor") {
            return Ok(false);
        }
        let platform = parts.next().map(|part| part.as_os_str().to_string_lossy());
        let inside: PathBuf = parts.collect();
        let safe = inside
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)));
        if !safe || inside.as_os_str().is_empty() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        target = platform.map(|platform| platform.into_owned());
        let to = folder.join(inside);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        io::copy(content, &mut File::create(to)?)?;
        Ok(false)
    })?;
    target.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no program"))
}

/// 装好以后再做，不成功也不影响使用，Claude 会自己去官网下载。
fn prepare(machine: &Machine, found: &Installation, options: &Options) {
    if found.tool == Tool::ClaudeDesktop
        && found.method == Method::Package
        && !matches!(options.bucket, Bucket::Off)
    {
        let _ = workspace::prepare(machine, &found.path, is_arm(machine), options);
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, io::Write as _};

    use super::*;
    use crate::download::tests::{Page, serve};

    fn options() -> Options<'static> {
        Options {
            direct: true,
            bucket: Bucket::Open,
            cancel: Cancel::default(),
            progress: &|_| {},
        }
    }

    fn found(source: Source, url: String, digest: Option<&[u8]>) -> Found {
        Found {
            source,
            url,
            version: Some("1.2.3".into()),
            size: None,
            digest: digest.map(|body| Digest::Sha256(files::hash(body))),
        }
    }

    #[test]
    fn moves_on_to_the_next_address() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.exe");
        let page = |body: &[u8]| Page {
            body: body.into(),
            ranges: true,
            ..Page::default()
        };
        let places = [Source::Bucket, Source::Official, Source::Mirror];
        let (base, _) = serve(vec![
            ("/wrong", page(b"wrong file")),
            ("/fake", page(b"fake file")),
            ("/right", page(b"right file")),
        ]);
        let tried = RefCell::new(Vec::new());
        // 第一个校验值不对，第二个签名不对，第三个没问题。
        let result = fetch(
            &places,
            &path,
            &options(),
            &|source| {
                tried.borrow_mut().push(source);
                Ok(match source {
                    Source::Bucket => found(source, format!("{base}/wrong"), Some(b"right file")),
                    Source::Official => found(source, format!("{base}/fake"), None),
                    Source::Mirror => found(source, format!("{base}/right"), Some(b"right file")),
                })
            },
            &|found, _| match found.source {
                Source::Official => Err(Error::Untrusted("signature".into())),
                _ => Ok(()),
            },
        );
        assert_eq!(result.unwrap().source, Source::Mirror);
        assert_eq!(*tried.borrow(), places);
        assert_eq!(fs::read(&path).unwrap(), b"right file");

        // 存储桶以后改成私有时返回 403，官网也连不上，要说清楚各自的原因。
        let result = fetch(
            &places[..2],
            &path,
            &options(),
            &|source| match source {
                Source::Bucket => Ok(found(source, format!("{base}/gone"), None)),
                _ => Err(Error::Network("offline".into())),
            },
            &|_, _| Ok(()),
        );
        let text = result.unwrap_err().to_string();
        assert!(
            text.contains("HTTP 404") && text.contains("offline"),
            "{text}"
        );

        let cancelled = options();
        cancelled.cancel.cancel();
        let result = fetch(
            &places,
            &path,
            &cancelled,
            &|_| unreachable!(),
            &|_, _| unreachable!(),
        );
        assert!(matches!(result, Err(Error::Cancelled)));
    }

    #[test]
    fn leaves_out_the_bucket_when_told() {
        let mut options = options();
        assert_eq!(places(Tool::GrokBuild, &options).len(), 3);
        options.bucket = Bucket::Off;
        assert_eq!(
            places(Tool::GrokBuild, &options),
            [Source::Official, Source::Mirror]
        );
        for tool in Tool::ALL {
            let places = places(tool, &options);
            assert!(places.contains(&Source::Official));
            assert!(tool.is_command_line() || !places.contains(&Source::Mirror));
        }
    }

    #[test]
    fn rejects_a_package_from_someone_else() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.msix");
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        zip.start_file("AppxManifest.xml", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"<Package><Identity Name=\"OpenAI.Codex\" Publisher=\"CN=Someone\" Version=\"1.0.0.0\"/></Package>")
            .unwrap();
        zip.finish().unwrap();
        let result = of_family(&path, CHATGPT_FAMILY);
        assert!(matches!(result, Err(Error::Untrusted(_))), "{result:?}");
        assert!(is_maker("Google LLC", makers(Tool::Agy)));
        assert!(!is_maker("Google LLC Fake", makers(Tool::Agy)));
        assert!(!is_maker("Someone", makers(Tool::WorkBuddy)));
    }

    fn package(path: &Path, files: &[(&str, &[u8])]) {
        let file = File::create(path).unwrap();
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            file,
            flate2::Compression::fast(),
        ));
        for (name, body) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            tar.append_data(&mut header, name, *body).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn unpacks_npm_packages() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.tgz");
        package(
            &path,
            &[
                ("package/package.json", b"{}"),
                (
                    "package/vendor/x86_64-pc-windows-msvc/bin/codex.exe",
                    b"codex",
                ),
                (
                    "package/vendor/x86_64-pc-windows-msvc/codex-path/rg.exe",
                    b"rg",
                ),
            ],
        );
        let out = folder.path().join("out");
        assert_eq!(unpack_codex(&path, &out).unwrap(), "x86_64-pc-windows-msvc");
        assert_eq!(fs::read(out.join("bin/codex.exe")).unwrap(), b"codex");
        assert_eq!(fs::read(out.join("codex-path/rg.exe")).unwrap(), b"rg");

        package(
            &path,
            &[("package/a.txt", b"no"), ("package/claude.exe", b"yes")],
        );
        let program = folder.path().join("claude.exe");
        unpack_program(&path, &program).unwrap();
        assert_eq!(fs::read(&program).unwrap(), b"yes");
        package(&path, &[("package/a.txt", b"no")]);
        assert!(unpack_program(&path, &program).is_err());
    }

    #[test]
    fn swaps_in_a_new_program() {
        let folder = tempfile::tempdir().unwrap();
        let (new, to) = (folder.path().join("new"), folder.path().join("bin/a.exe"));
        for text in ["one", "two"] {
            fs::write(&new, text).unwrap();
            swap_in(&new, &to).unwrap();
            assert_eq!(fs::read_to_string(&to).unwrap(), text);
        }
        assert_eq!(fs::read_dir(folder.path().join("bin")).unwrap().count(), 1);
    }

    /// 真的从存储桶下载两个工具，看速度和校验，手动运行。
    #[test]
    #[ignore]
    fn downloads_real_installers() {
        let folder = tempfile::tempdir().unwrap();
        thread::scope(|scope| {
            for tool in [Tool::Antigravity, Tool::GrokBuild] {
                let path = folder.path().join(tool.name());
                scope.spawn(move || {
                    let options = options();
                    let started = std::time::Instant::now();
                    let look_up =
                        |source| source::find(&net::client(&options, true)?, tool, source, false);
                    fetch(&[Source::Bucket], &path, &options, &look_up, &|_, _| Ok(())).unwrap();
                    println!(
                        "{} {} bytes {:?}",
                        tool.name(),
                        fs::metadata(&path).unwrap().len(),
                        started.elapsed()
                    );
                });
            }
        });
    }

    /// 临时地址过期后换一个新的，从断开的地方接着下。
    #[test]
    fn renews_expired_addresses() {
        let body: Vec<u8> = (0..40_000_000u32).map(|n| (n % 251) as u8).collect();
        let page = |forbid_after| Page {
            body: body.clone(),
            ranges: true,
            forbid_after,
            ..Page::default()
        };
        let (base, log) = serve(vec![
            ("/a.exe?sign=1", page(Some(3))),
            ("/a.exe?sign=2", page(None)),
        ]);
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.exe");
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .build()
            .unwrap();
        let url = format!("{base}/a.exe");
        let request = Request {
            client: &client,
            url: &url,
            path: &path,
            digest: Some("same"),
            size: Some(body.len() as u64),
            may_switch: false,
        };
        let asked = std::cell::Cell::new(0);
        let ask = || {
            asked.set(asked.get() + 1);
            Some(format!("{url}?sign={}", asked.get()))
        };
        signed(request, &ask, &Cancel::default(), &|_| {}).unwrap();
        assert_eq!(asked.get(), 2);
        assert!(std::fs::read(&path).unwrap() == body);
        assert!(!log.lock().unwrap().is_empty());

        // 不能用，或者给的是别处的地址，都当作这里下不了。
        for answer in [None, Some("https://example.com/a.exe?sign=1".to_string())] {
            let result = signed(request, &|| answer.clone(), &Cancel::default(), &|_| {});
            assert!(matches!(result, Err(Error::Network(_))));
        }
    }
}
