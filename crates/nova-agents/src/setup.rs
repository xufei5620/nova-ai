use std::{
    env,
    ffi::OsString,
    fs, io, iter,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use nova_core::tr;

use crate::{
    AgentKind,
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
    /// 下载适配器。npm 不报告进度。
    Connector,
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
    dir.join("node_modules")
        .join(tool.package)
        .join(tool.script)
}

/// 检查能否启动。会运行外部程序，不要在界面线程上调用。`root` 是存放适配器的文件夹。
pub fn check(kind: AgentKind, root: &Path) -> Setup {
    let tool = kind.tool();
    let node = Node::find(root, tool.node);
    let full = entry(kind, &install_dir(kind, root, false));
    let slim = entry(kind, &install_dir(kind, root, true));
    let cli = (!full.is_file()).then(|| installed_cli(kind)).flatten();
    if let Some(node) = &node {
        let command = |script: PathBuf| AgentCommand {
            program: node.program.clone(),
            args: iter::once(script.into())
                .chain(tool.args.iter().map(Into::into))
                .collect(),
            env: environment(&node.program),
        };
        if full.is_file() {
            return Setup::Ready(command(full));
        }
        if let (Some(program), Some(cli), true) = (&cli, &tool.cli, slim.is_file()) {
            let mut command = command(slim);
            command.env.push((cli.variable.into(), program.into()));
            return Setup::Ready(command);
        }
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

/// 下载适配器。耗时较长，不要在界面线程上调用。
pub fn install(
    kind: AgentKind,
    root: &Path,
    reuse: bool,
    progress: &dyn Fn(InstallStep),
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
    progress(InstallStep::Connector);
    let target = install_dir(kind, root, reuse);
    // 先装到临时文件夹，成功后再改名，中断的下载不会被当成装好的。
    let partial = target.with_extension("partial");
    let prepare = || -> io::Result<()> {
        if partial.exists() {
            fs::remove_dir_all(&partial)?;
        }
        fs::create_dir_all(&partial)?;
        fs::write(partial.join("package.json"), "{\"private\":true}\n")
    };
    let failed = |error: &dyn std::fmt::Display| {
        format!("{}: {error}", tr("安装失败", "Installation failed"))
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
        .current_dir(&partial);
    let output = process::run(&mut command, INSTALL_TIMEOUT).map_err(|error| failed(&error))?;
    if !output.status.success() || !entry(kind, &partial).is_file() {
        let text = String::from_utf8_lossy(&output.stderr);
        let lines: Vec<_> = text.lines().filter(|l| l.contains("npm error")).collect();
        let _ = fs::remove_dir_all(&partial);
        return Err(explain_npm(&lines.join("\n")));
    }
    let publish = || -> io::Result<()> {
        if target.exists() {
            fs::remove_dir_all(&target)?;
        }
        process::rename(&partial, &target)
    };
    publish().map_err(|error| failed(&error))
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
}
