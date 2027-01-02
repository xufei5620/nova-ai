use std::{
    cell::Cell,
    env,
    ffi::OsString,
    fs, io, iter,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use nova_core::tr;

use crate::{
    AgentKind, guard,
    kind::{Download, GUARD},
    node::{self, Node, PROBE_TIMEOUT, find_program, parse_version},
    process, proxy,
};

const INSTALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// 启动适配器要运行的命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCommand {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
}

/// 一个智能体在这台电脑上的准备情况。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Setup {
    Ready(AgentCommand),
    /// 要先下载。
    NeedsInstall {
        /// 可以直接用电脑上已有的命令行程序，下载量小得多。
        reuse: bool,
        /// 还要下载 Node.js。
        node: bool,
    },
    /// 没有合适的 Node.js，这个系统也不能自动下载。
    NodeMissing,
}

/// 下载进行到哪一步。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallStep {
    /// 下载 Node.js，已完成的百分比。
    Runtime(u8),
    /// 下载适配器，大约完成的百分比。npm 不报告进度，按已经写到磁盘上的大小估计。
    Connector(u8),
}

/// 电脑上已有的、版本够新的命令行程序。
fn installed_cli(kind: AgentKind) -> Option<PathBuf> {
    let cli = kind.tool().cli?;
    find_program(cli.name).find(|program| {
        process::run(Command::new(program).arg("--version"), PROBE_TIMEOUT)
            .ok()
            .and_then(|output| parse_version(&String::from_utf8_lossy(&output.stdout)))
            .is_some_and(|version| version >= cli.minimum)
    })
}

/// 完整安装自带命令行程序；精简安装使用电脑上已有的。
fn install_dir(kind: AgentKind, root: &Path, slim: bool) -> PathBuf {
    let suffix = if slim { "-slim" } else { "" };
    root.join(format!("{}-{}{suffix}", kind.key(), kind.tool().version))
}

fn entry(kind: AgentKind, dir: &Path) -> PathBuf {
    let tool = kind.tool();
    if tool.native {
        let suffix = env::consts::EXE_SUFFIX;
        return dir.join(format!("{}{suffix}", kind.key()));
    }
    packed(kind, dir)
}

/// 包里的脚本，或还没解压的程序。
fn packed(kind: AgentKind, dir: &Path) -> PathBuf {
    let tool = kind.tool();
    dir.join("node_modules")
        .join(tool.package)
        .join(tool.script)
}

/// 启动参数，其中规则文件的位置换成实际的。规则没写好时返回错误，不能启动。
fn arguments(kind: AgentKind, dir: &Path) -> io::Result<Vec<OsString>> {
    let guard = guard::prepare(kind, dir)?;
    Ok(kind
        .tool()
        .args
        .iter()
        .map(|arg| match &guard {
            Some(path) if *arg == GUARD => path.into(),
            _ => arg.into(),
        })
        .collect())
}

/// 检查能否启动。会运行外部程序，不要在界面线程上调用。`root` 是存放适配器的文件夹。
pub fn check(kind: AgentKind, root: &Path) -> Setup {
    let tool = kind.tool();
    let node = Node::find(root, tool.node);
    let full = entry(kind, &install_dir(kind, root, false));
    let slim = entry(kind, &install_dir(kind, root, true));
    let cli = (!full.is_file()).then(|| installed_cli(kind)).flatten();
    let args = arguments_if_installed(kind, root, &full);
    if let (true, Some(args)) = (tool.native, &args) {
        // 没有 Node.js 时只是 PATH 里少了它，不影响运行。
        let node = node.as_ref().map_or(&full, |node| &node.program);
        return Setup::Ready(AgentCommand {
            program: full.clone(),
            args: args.clone(),
            env: tool_environment(kind, node),
        });
    }
    if let (false, Some(node)) = (tool.native, &node) {
        let command = |script: PathBuf, args: Vec<OsString>| AgentCommand {
            program: node.program.clone(),
            args: iter::once(script.into()).chain(args).collect(),
            env: tool_environment(kind, &node.program),
        };
        if let Some(args) = args {
            return Setup::Ready(command(full, args));
        }
        if let (Some(program), Some(cli), true) = (&cli, &tool.cli, slim.is_file()) {
            let args = tool.args.iter().map(Into::into).collect();
            let mut command = command(slim, args);
            command.env.push((cli.variable.into(), program.into()));
            return Setup::Ready(command);
        }
    }
    if tool.download.is_some() {
        return Setup::NeedsInstall {
            reuse: false,
            node: false,
        };
    }
    let usable = node.is_some_and(|node| node.npm().is_some());
    if !usable && !node::can_download() {
        return Setup::NodeMissing;
    }
    Setup::NeedsInstall {
        reuse: cli.is_some(),
        node: !usable,
    }
}

/// 装好了而且规则也写好了才有。写不进去时当作没装，重新安装会说明原因。
fn arguments_if_installed(kind: AgentKind, root: &Path, entry: &Path) -> Option<Vec<OsString>> {
    entry
        .is_file()
        .then(|| arguments(kind, &install_dir(kind, root, false)).ok())
        .flatten()
}

fn tool_environment(kind: AgentKind, node: &Path) -> Vec<(OsString, OsString)> {
    let own = kind.tool().env.iter();
    let mut variables = environment(node);
    variables.extend(own.map(|(name, value)| (name.into(), value.into())));
    variables
}

/// 代理设置，以及能找到 Node.js 的 PATH：用户没装 Node.js 时，智能体运行的命令也能用上这一份。
fn environment(node: &Path) -> Vec<(OsString, OsString)> {
    let mut variables = proxy::environment();
    let path = env::var_os("PATH").unwrap_or_default();
    let dirs = env::split_paths(&path).chain(node.parent().map(Into::into));
    if let Ok(path) = env::join_paths(dirs) {
        variables.push(("PATH".into(), path));
    }
    variables
}

/// 下载适配器。耗时较长，不要在界面线程上调用。`progress` 返回 `false` 就停下，并清掉下了一半的文件。
pub fn install(
    kind: AgentKind,
    root: &Path,
    reuse: bool,
    progress: &dyn Fn(InstallStep) -> bool,
) -> Result<(), String> {
    let target = install_dir(kind, root, reuse);
    // 先装到临时文件夹，成功后再改名，中断的下载不会被当成装好的。
    let partial = target.with_extension("partial");
    let result = match kind.tool().download {
        Some(download) => fetch_program(kind, &download, &partial, progress),
        None => install_package(kind, root, reuse, &partial, progress),
    };
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&partial);
        return Err(error);
    }
    let publish = || -> io::Result<()> {
        arguments(kind, &partial)?;
        if target.exists() {
            fs::remove_dir_all(&target)?;
        }
        process::rename(&partial, &target)
    };
    publish().map_err(|error| failed(&error))
}

fn failed(error: &dyn std::fmt::Display) -> String {
    format!("{}: {error}", tr("安装失败", "Installation failed"))
}

/// 清空后重新建好。
fn empty_dir(dir: &Path) -> io::Result<()> {
    if dir.exists() {
        fs::remove_dir_all(dir)?;
    }
    fs::create_dir_all(dir)
}

/// 从官方地址下载程序，核对无误才使用。
fn fetch_program(
    kind: AgentKind,
    download: &Download,
    dir: &Path,
    progress: &dyn Fn(InstallStep) -> bool,
) -> Result<(), String> {
    if !progress(InstallStep::Connector(0)) {
        return Err(cancelled());
    }
    empty_dir(dir).map_err(|error| failed(&error))?;
    let program = entry(kind, dir);
    let file = match download.inner {
        Some(_) => dir.join("archive.tar.gz"),
        None => program.clone(),
    };
    let stopped = Cell::new(false);
    let report = |percent: u8| {
        stopped.set(!progress(InstallStep::Connector(percent.min(99))));
        !stopped.get()
    };
    let digest = node::fetch(download.url, &file, &report).map_err(|error| {
        if stopped.get() {
            return cancelled();
        }
        format!(
            "{}\n{error}",
            tr(
                "没有下载成功。请检查网络或代理后再试一次。",
                "The download failed. Check your network or proxy and try again.",
            )
        )
    })?;
    if digest != download.sha256 {
        return Err(failed(&tr(
            "下载的文件不完整或被改动过",
            "The downloaded file is incomplete or was altered",
        )));
    }
    let Some(inner) = download.inner else {
        return Ok(());
    };
    let unpack = || {
        node::untar(&file, dir)?;
        fs::remove_file(&file)?;
        fs::rename(dir.join(inner), program)
    };
    unpack().map_err(|error| failed(&error))
}

/// 用 npm 安装到 `partial`。
fn install_package(
    kind: AgentKind,
    root: &Path,
    reuse: bool,
    partial: &Path,
    progress: &dyn Fn(InstallStep) -> bool,
) -> Result<(), String> {
    let tool = kind.tool();
    let usable = || Node::find(root, tool.node).and_then(|node| node.npm().map(|npm| (node, npm)));
    let (node, npm) = match usable() {
        Some(found) => found,
        None => {
            progress(InstallStep::Runtime(0));
            node::download(root, &|percent| progress(InstallStep::Runtime(percent)))?;
            usable().ok_or_else(|| tr("没有找到 Node.js", "Node.js was not found"))?
        }
    };
    if !progress(InstallStep::Connector(0)) {
        return Err(cancelled());
    }
    let prepare = || {
        empty_dir(partial)?;
        fs::write(partial.join("package.json"), "{\"private\":true}\n")
    };
    prepare().map_err(|error| failed(&error))?;

    let mut command = Command::new(&node.program);
    command
        .arg(npm)
        .args(["install", "--save-exact", "--no-audit", "--no-fund"])
        // 两个适配器都不需要安装脚本，不给依赖包运行脚本的机会。
        .arg("--ignore-scripts")
        .args(reuse.then_some("--omit=optional"))
        .arg(format!("{}@{}", tool.package, tool.version))
        .envs(environment(&node.program))
        .current_dir(partial);
    let expected = u64::from(kind.download_size(reuse)) * 1024 * 1024 / 100;
    let checked = Cell::new(Instant::now());
    let output = process::run_while(&mut command, INSTALL_TIMEOUT, &|| {
        if checked.get().elapsed() >= Duration::from_secs(1) {
            checked.set(Instant::now());
            let done = (folder_size(partial) / expected).min(99) as u8;
            return progress(InstallStep::Connector(done));
        }
        true
    })
    .map_err(|error| {
        if error.kind() == io::ErrorKind::Interrupted {
            return cancelled();
        }
        failed(&error)
    })?;
    if !output.status.success() || !packed(kind, partial).is_file() {
        let text = String::from_utf8_lossy(&output.stderr);
        let lines: Vec<_> = text.lines().filter(|l| l.contains("npm error")).collect();
        return Err(explain_npm(&lines.join("\n")));
    }
    if tool.native {
        unpack(&node, kind, partial).map_err(|error| failed(&error))?;
    }
    Ok(())
}

fn cancelled() -> String {
    tr("已取消", "Cancelled").into()
}

/// 文件夹里所有文件的大小。读不到的当作没有。
fn folder_size(dir: &Path) -> u64 {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    entries
        .filter_map(|entry| {
            let info = entry.metadata().ok()?;
            Some(if info.is_dir() {
                folder_size(&entry.path())
            } else {
                info.len()
            })
        })
        .sum()
}

/// 解压程序。用 Node.js 自带的解压，不为这一处增加依赖。
fn unpack(node: &Node, kind: AgentKind, dir: &Path) -> io::Result<()> {
    const SCRIPT: &str = "const [, from, to] = process.argv, fs = require('fs');\
        require('stream').pipeline(fs.createReadStream(from),\
        require('zlib').createBrotliDecompress(), fs.createWriteStream(to, {mode: 0o755}),\
        error => { if (error) throw error });";
    let (from, to) = (packed(kind, dir), entry(kind, dir));
    let mut command = Command::new(&node.program);
    command.args(["-e", SCRIPT]).arg(&from).arg(&to);
    let output = process::run(&mut command, INSTALL_TIMEOUT)?;
    if !output.status.success() {
        let text = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(io::Error::other(text));
    }
    fs::remove_file(from)
}

/// 把 npm 的报错变成看得懂的原因，原文留在后面。
fn explain_npm(text: &str) -> String {
    let has = |codes: &[&str]| codes.iter().any(|code| text.contains(code));
    let reason = if has(&["ENOSPC"]) {
        tr(
            "磁盘空间不够，请先清理一些空间再试。",
            "The disk is full. Free some space and try again.",
        )
    } else if has(&[
        "ENOTFOUND",
        "ETIMEDOUT",
        "ECONNRESET",
        "ECONNREFUSED",
        "EAI_AGAIN",
        "ERR_SOCKET",
        "network",
    ]) {
        tr(
            "连不上下载服务器。请检查网络或代理后再试一次。",
            "The download server could not be reached. Check your network or proxy and try again.",
        )
    } else if has(&["EPERM", "EACCES", "EBUSY"]) {
        tr(
            "文件被别的程序占用或没有权限。关掉安全软件的拦截后再试一次。",
            "A file is in use or access was denied. Check your security software and try again.",
        )
    } else {
        tr("安装失败，请再试一次。", "Installation failed. Try again.")
    };
    format!("{reason}\n{text}").trim_end().to_string()
}

/// 打开一个终端窗口，让用户在里面完成登录。
pub fn open_login(command: &AgentCommand, args: &[String]) -> io::Result<()> {
    let mut process = Command::new(&command.program);
    process
        .args(&command.args)
        .args(args)
        .envs(command.env.iter().map(|(key, value)| (key, value)));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        process.creation_flags(windows::Win32::System::Threading::CREATE_NEW_CONSOLE.0);
    }
    process.spawn().map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explains_npm_errors() {
        let text = explain_npm("npm error code ENOTFOUND");
        assert!(text.contains('\n') && text.ends_with("ENOTFOUND"));
        assert_ne!(explain_npm("ENOSPC").lines().next(), text.lines().next());
        assert!(!explain_npm("").contains('\n'));
    }

    #[test]
    fn commands_can_find_node() {
        let variables = environment(Path::new("/data/node-1/bin/node"));
        let (_, path) = variables.iter().find(|(name, _)| name == "PATH").unwrap();
        assert_eq!(
            env::split_paths(path).last().unwrap(),
            Path::new("/data/node-1/bin")
        );
    }

    #[test]
    fn versions_are_installed_side_by_side() {
        let root = Path::new("/data");
        let full = install_dir(AgentKind::Codex, root, false);
        assert_eq!(full, root.join("codex-2.18.0"));
        assert_ne!(full, install_dir(AgentKind::Codex, root, true));
        assert_ne!(full, full.with_extension("partial"));
    }

    /// 会联网下载几百 MB，平时不运行。
    #[test]
    #[ignore]
    fn downloads_with_progress_and_can_stop() {
        let root = env::temp_dir().join(format!("nova-install-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let seen = std::cell::RefCell::new(Vec::new());
        for kind in [AgentKind::Claude, AgentKind::Codex] {
            let stop = |step| !matches!(step, InstallStep::Connector(percent) if percent > 0);
            assert!(install(kind, &root, false, &stop).is_err());
            assert!(
                !install_dir(kind, &root, false)
                    .with_extension("partial")
                    .exists()
            );
            install(kind, &root, false, &|step| {
                seen.borrow_mut().push(step);
                true
            })
            .unwrap();
            println!("{:?}", seen.take());
            let size = folder_size(&install_dir(kind, &root, false)) / 1024 / 1024;
            println!("{kind:?} {size} MB");
            assert!(matches!(check(kind, &root), Setup::Ready(_)));
        }
        fs::remove_dir_all(&root).unwrap();
    }
}
