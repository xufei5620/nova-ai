use std::{
    env,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use nova_core::tr;

use crate::{AgentKind, process};

const MIN_NODE: u32 = 22;
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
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
    /// 要先下载适配器。`reuse` 表示可以直接用电脑上已有的命令行程序，下载量小得多。
    NeedsInstall {
        reuse: bool,
    },
    NodeMissing,
    NodeTooOld(String),
    /// 找到的 Node.js 都不带 npm，没法下载适配器。
    NpmMissing,
}

struct Node {
    program: PathBuf,
    version: String,
}

impl Node {
    /// 电脑上可能有好几份 Node.js，别的软件自带的往往较旧或不带 npm。
    fn find() -> Option<Self> {
        Self::best(Self::candidates())
    }

    /// 优先用版本够新又带 npm 的，其次是版本够新的。找到最合适的就不再往后看。
    fn best(nodes: impl Iterator<Item = Self>) -> Option<Self> {
        let mut best: Option<(u8, Self)> = None;
        for node in nodes {
            let rank = match (node.is_supported(), node.npm()) {
                (true, Some(_)) => return Some(node),
                (true, None) => 1,
                (false, _) => 0,
            };
            if best.as_ref().is_none_or(|(known, _)| rank > *known) {
                best = Some((rank, node));
            }
        }
        best.map(|(_, node)| node)
    }

    fn is_supported(&self) -> bool {
        parse_version(&self.version).is_some_and(|version| version[0] >= MIN_NODE)
    }

    fn candidates() -> impl Iterator<Item = Self> {
        find_program("node").filter_map(|candidate| {
            // 版本管理工具放在 PATH 里的可能只是转发程序，问出真正的位置。
            let output = process::run(
                Command::new(candidate)
                    .args(["-p", "process.execPath + '\\n' + process.versions.node"]),
                PROBE_TIMEOUT,
            )
            .ok()
            .filter(|output| output.status.success())?;
            let text = String::from_utf8(output.stdout).ok()?;
            let (program, version) = text.trim().split_once('\n')?;
            Some(Self {
                program: program.trim().into(),
                version: version.trim().into(),
            })
        })
    }

    /// npm 随 Node.js 安装。直接运行它的脚本，不经过 npm.cmd，省去批处理的转义问题。
    fn npm(&self) -> Option<PathBuf> {
        let dir = self.program.parent()?;
        ["node_modules", "../lib/node_modules"]
            .into_iter()
            .map(|modules| dir.join(modules).join("npm/bin/npm-cli.js"))
            .find(|path| path.is_file())
    }
}

/// 按 PATH 的顺序找程序，再找常见的安装位置。应用启动后才装的程序不在当前 PATH 里。
fn find_program(name: &str) -> impl Iterator<Item = PathBuf> {
    let extensions: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd"]
    } else {
        &[""]
    };
    let path = env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = env::split_paths(&path).collect();
    let extra = [
        ("ProgramFiles", "nodejs"),
        ("APPDATA", "npm"),
        ("USERPROFILE", ".local/bin"),
        ("HOME", ".local/bin"),
    ];
    for (variable, dir) in extra {
        dirs.extend(env::var_os(variable).map(|base| PathBuf::from(base).join(dir)));
    }
    let names: Vec<_> = extensions
        .iter()
        .map(|ext| format!("{name}{ext}"))
        .collect();
    dirs.into_iter()
        .filter(|dir| dir.is_absolute())
        .flat_map(move |dir| names.clone().into_iter().map(move |name| dir.join(name)))
        .filter(|path| path.is_file())
}

fn parse_version(text: &str) -> Option<[u32; 3]> {
    text.split(|c: char| !c.is_ascii_digit() && c != '.')
        .find_map(|word| {
            let mut parts = word.split('.').map(str::parse);
            match (parts.next(), parts.next(), parts.next()) {
                (Some(Ok(a)), Some(Ok(b)), Some(Ok(c))) => Some([a, b, c]),
                _ => None,
            }
        })
}

/// 电脑上已有的、版本够新的命令行程序。
fn installed_cli(kind: AgentKind) -> Option<PathBuf> {
    let (name, minimum, _) = kind.cli();
    find_program(name).find(|program| {
        process::run(Command::new(program).arg("--version"), PROBE_TIMEOUT)
            .ok()
            .and_then(|output| parse_version(&String::from_utf8_lossy(&output.stdout)))
            .is_some_and(|version| version >= minimum)
    })
}

/// 完整安装自带命令行程序；精简安装使用电脑上已有的。
fn install_dir(kind: AgentKind, root: &Path, slim: bool) -> PathBuf {
    let suffix = if slim { "-slim" } else { "" };
    root.join(format!("{}-{}{suffix}", kind.key(), kind.package_version()))
}

fn entry(kind: AgentKind, dir: &Path) -> PathBuf {
    dir.join("node_modules")
        .join(kind.package())
        .join("dist/index.js")
}

/// 检查能否启动。会运行外部程序，不要在界面线程上调用。`root` 是存放适配器的文件夹。
pub fn check(kind: AgentKind, root: &Path) -> Setup {
    let Some(node) = Node::find() else {
        return Setup::NodeMissing;
    };
    if !node.is_supported() {
        return Setup::NodeTooOld(node.version);
    }
    let command = |script: PathBuf, env| {
        Setup::Ready(AgentCommand {
            program: node.program.clone(),
            args: vec![script.into()],
            env,
        })
    };
    let full = entry(kind, &install_dir(kind, root, false));
    if full.is_file() {
        return command(full, Vec::new());
    }
    let cli = installed_cli(kind);
    let slim = entry(kind, &install_dir(kind, root, true));
    match cli {
        Some(cli) if slim.is_file() => {
            command(slim, vec![(kind.cli().2.into(), cli.into_os_string())])
        }
        _ if node.npm().is_none() => Setup::NpmMissing,
        cli => Setup::NeedsInstall {
            reuse: cli.is_some(),
        },
    }
}

/// 下载适配器。耗时较长，不要在界面线程上调用。
pub fn install(kind: AgentKind, root: &Path, reuse: bool) -> Result<(), String> {
    let node = Node::find().ok_or_else(|| tr("没有找到 Node.js", "Node.js not found"))?;
    let npm = node
        .npm()
        .ok_or_else(|| tr("Node.js 里没有 npm", "npm is missing from Node.js"))?;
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
        .arg(format!("{}@{}", kind.package(), kind.package_version()))
        .current_dir(&partial);
    let output = process::run(&mut command, INSTALL_TIMEOUT).map_err(|error| failed(&error))?;
    if !output.status.success() || !entry(kind, &partial).is_file() {
        let text = String::from_utf8_lossy(&output.stderr);
        let lines: Vec<_> = text.lines().filter(|l| l.contains("npm error")).collect();
        let _ = fs::remove_dir_all(&partial);
        return Err(failed(&lines.join("\n")));
    }
    let publish = || -> io::Result<()> {
        if target.exists() {
            fs::remove_dir_all(&target)?;
        }
        fs::rename(&partial, &target)
    };
    publish().map_err(|error| failed(&error))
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
    fn reads_versions_from_cli_output() {
        assert_eq!(parse_version("2.1.327 (Claude Code)"), Some([2, 1, 327]));
        assert_eq!(
            parse_version("codex-cli 0.180.0-alpha.1"),
            Some([0, 180, 0])
        );
        assert_eq!(parse_version("22.24.0"), Some([22, 24, 0]));
        assert_eq!(parse_version("未知"), None);
    }

    #[test]
    fn prefers_a_supported_node_with_npm() {
        let root = std::env::temp_dir().join(format!("nova-node-{}", std::process::id()));
        let npm = root.join("full/node_modules/npm/bin");
        fs::create_dir_all(&npm).unwrap();
        fs::write(npm.join("npm-cli.js"), "").unwrap();
        let node = |dir: &str, version: &str| Node {
            program: root.join(dir).join("node"),
            version: version.into(),
        };
        let pick = |nodes: Vec<Node>| Node::best(nodes.into_iter()).map(|node| node.version);

        let all = vec![
            node("full", "18.0.0"),
            node("bare", "22.1.0"),
            node("full", "24.0.0"),
        ];
        assert_eq!(pick(all).as_deref(), Some("24.0.0"));
        let without_npm = vec![node("full", "18.0.0"), node("bare", "22.1.0")];
        assert_eq!(pick(without_npm).as_deref(), Some("22.1.0"));
        assert_eq!(pick(Vec::new()), None);
        fs::remove_dir_all(&root).unwrap();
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
