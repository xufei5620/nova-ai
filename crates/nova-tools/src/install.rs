//! 用官方提供的安装办法，都不经过微软商店。装好的位置和官方一致，之后能自己更新。

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use nova_core::tr;
use serde_json::Value;

use crate::{
    Error, Installation, Machine, Method, Tool,
    detect::CHATGPT_FAMILY,
    find, msix,
    net::{self, client},
    process, version,
};

const CLAUDE: &str = "https://downloads.claude.ai/claude-code-releases";
const CODEX: &str = "https://chatgpt.com/codex/install.ps1";
const CHATGPT: &str = "https://persistent.oaistatic.com/codex-app-prod";
const TIMEOUT: Duration = Duration::from_secs(20 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    Downloading { done: u64, total: Option<u64> },
    Checking,
    Installing,
}

/// 下载时可以取消。已经开始安装的不能中断，免得留下装了一半的程序。
#[derive(Debug, Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub(crate) fn check(&self) -> Result<(), Error> {
        match self.0.load(Ordering::Relaxed) {
            true => Err(Error::Cancelled),
            false => Ok(()),
        }
    }
}

pub struct Options<'a> {
    /// 用户同意不走系统代理。
    pub direct: bool,
    pub cancel: Cancel,
    pub progress: &'a dyn Fn(Progress),
}

/// 安装。已经装了就直接返回现有的，不重装。
pub fn install(machine: &Machine, tool: Tool, options: &Options) -> Result<Installation, Error> {
    if let Some(found) = find(machine, tool) {
        return Ok(found);
    }
    match tool {
        Tool::ChatGpt => chatgpt(machine, options, false)?,
        Tool::CodexCli => codex(machine, options)?,
        Tool::ClaudeCode => claude(machine, options)?,
    }
    find(machine, tool).ok_or_else(|| failed(tool, "not found after installing"))
}

/// `install` 返回 [`Error::NeedsAdmin`] 时，用户同意后再调用。Windows 会弹出确认框。
pub fn install_as_admin(
    machine: &Machine,
    tool: Tool,
    options: &Options,
) -> Result<Installation, Error> {
    match tool {
        Tool::ChatGpt => chatgpt(machine, options, true)?,
        Tool::CodexCli | Tool::ClaudeCode => return install(machine, tool, options),
    }
    find(machine, tool).ok_or_else(|| failed(tool, "not found after installing"))
}

/// 更新到官方的最新版，用当初安装的那种办法。返回更新后的情况，`version` 已经填好。
pub fn update(machine: &Machine, tool: Tool, options: &Options) -> Result<Installation, Error> {
    let found = find(machine, tool).ok_or(Error::NotInstalled)?;
    options.cancel.check()?;
    match (tool, found.method) {
        (Tool::ChatGpt, _) => chatgpt(machine, options, false)?,
        (_, Method::WinGet) => {
            let id = match tool {
                Tool::ClaudeCode => "Anthropic.ClaudeCode",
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
        _ => {
            (options.progress)(Progress::Installing);
            let mut command = Command::new(&found.path);
            command.arg("update");
            let output = process::run(with_proxy(&mut command, options), TIMEOUT)?;
            succeeded(tool, &output)?;
        }
    }
    let mut found = find(machine, tool).ok_or(Error::NotInstalled)?;
    found.version = version(&found);
    Ok(found)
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
    Err(failed(
        tool,
        &lines[lines.len().saturating_sub(5)..].join("\n"),
    ))
}

/// 这些程序不读 Windows 的系统代理，只认环境变量。
fn with_proxy<'a>(command: &'a mut Command, options: &Options) -> &'a mut Command {
    if options.direct {
        for name in ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY"] {
            command.env_remove(name);
        }
    } else if let Some(proxy) = net::system_proxy(options, CLAUDE) {
        command.env("HTTPS_PROXY", &proxy).env("HTTP_PROXY", proxy);
    }
    command
}

fn downloads(machine: &Machine, name: &str) -> PathBuf {
    machine.store("downloads").join(name)
}

/// ARM 电脑也能运行 x64 的 Nova，所以看电脑本身的处理器。
fn is_arm(machine: &Machine) -> bool {
    machine.env("PROCESSOR_ARCHITECTURE") == Some("ARM64")
        || machine
            .env("PROCESSOR_IDENTIFIER")
            .is_some_and(|text| text.starts_with("ARM"))
}

/// 官方安装脚本做的也是这几步：查最新版、下载、核对、运行它自带的安装命令。
fn claude(machine: &Machine, options: &Options) -> Result<(), Error> {
    if !cfg!(windows) {
        return Err(Error::Unsupported);
    }
    let platform = match is_arm(machine) {
        true => "win32-arm64",
        false => "win32-x64",
    };
    let program = downloads(machine, "claude.exe");
    fetch_claude(CLAUDE, platform, &program, options)?;
    let result = (|| {
        signed_by(&program, "Anthropic, PBC")?;
        (options.progress)(Progress::Installing);
        let mut command = Command::new(&program);
        command.arg("install");
        succeeded(
            Tool::ClaudeCode,
            &process::run(with_proxy(&mut command, options), TIMEOUT)?,
        )
    })();
    let _ = fs::remove_file(&program);
    result
}

fn fetch_claude(
    base: &str,
    platform: &str,
    program: &Path,
    options: &Options,
) -> Result<(), Error> {
    let client = client(options)?;
    let latest = net::text(&client, &format!("{base}/latest"))?;
    let latest = latest.trim();
    // 网络被拦时常常返回一个网页。
    let plausible = latest.starts_with(|c: char| c.is_ascii_digit())
        && latest.len() < 40
        && latest
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-".contains(c));
    if !plausible {
        return Err(Error::Network("unexpected version".into()));
    }
    let manifest = net::text(&client, &format!("{base}/{latest}/manifest.json"))?;
    let manifest: Value = serde_json::from_str(&manifest)
        .map_err(|error| Error::Network(format!("manifest: {error}")))?;
    let expected = manifest["platforms"][platform]["checksum"]
        .as_str()
        .ok_or_else(|| Error::Network("no checksum".into()))?;
    let url = format!("{base}/{latest}/{platform}/claude.exe");
    let actual = net::download(&client, &url, program, options)?;
    (options.progress)(Progress::Checking);
    if !actual.eq_ignore_ascii_case(expected) {
        let _ = fs::remove_file(program);
        return Err(Error::Untrusted("SHA-256".into()));
    }
    Ok(())
}

/// Codex 的安装牵涉版本文件夹和 PATH，直接用官方脚本，由它核对下载的文件。
fn codex(machine: &Machine, options: &Options) -> Result<(), Error> {
    if !cfg!(windows) {
        return Err(Error::Unsupported);
    }
    let script = downloads(machine, "codex-install.ps1");
    net::download(&client(options)?, CODEX, &script, options)?;
    let result = (|| {
        if !fs::read_to_string(&script)?.contains("Codex") {
            return Err(Error::Network("unexpected installer".into()));
        }
        (options.progress)(Progress::Installing);
        let mut command = powershell(machine);
        command
            .args(["-ExecutionPolicy", "Bypass", "-File"])
            .arg(&script)
            .env("CODEX_NON_INTERACTIVE", "1");
        succeeded(Tool::CodexCli, &process::run(&mut command, TIMEOUT)?)
    })();
    let _ = fs::remove_file(&script);
    result
}

fn powershell(machine: &Machine) -> Command {
    let root = machine.env("SystemRoot").unwrap_or(r"C:\Windows");
    let path = Path::new(root).join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let mut command = Command::new(path);
    command.args(["-NoProfile", "-NonInteractive"]);
    command
}

fn chatgpt(machine: &Machine, options: &Options, admin: bool) -> Result<(), Error> {
    if !cfg!(windows) {
        return Err(Error::Unsupported);
    }
    let name = match is_arm(machine) {
        true => "ChatGPT-arm64.msix",
        false => "ChatGPT-x64.msix",
    };
    let package = downloads(machine, name);
    // 需要管理员同意时，刚下载好的还在，不用再下一遍。
    if !admin || !package.exists() {
        net::download(
            &client(options)?,
            &format!("{CHATGPT}/{name}"),
            &package,
            options,
        )?;
    }
    (options.progress)(Progress::Checking);
    let result = add_package(&package, CHATGPT_FAMILY, admin, options);
    if !matches!(result, Err(Error::NeedsAdmin)) {
        let _ = fs::remove_file(&package);
    }
    result
}

fn add_package(package: &Path, family: &str, admin: bool, options: &Options) -> Result<(), Error> {
    let identity = msix::identity(package)
        .filter(|identity| identity.family == family)
        .ok_or_else(|| Error::Untrusted(tr("发布者不对", "Unexpected publisher").into()))?;
    #[cfg(windows)]
    {
        use crate::windows;
        // 已经一样新就不用装。
        if windows::find_package(family)
            .is_some_and(|found| found.healthy && found.version >= identity.version)
        {
            return Ok(());
        }
        (options.progress)(Progress::Installing);
        windows::add_package(package, admin)
    }
    #[cfg(not(windows))]
    {
        let _ = (identity, admin, options);
        Err(Error::Unsupported)
    }
}

/// 核对 Windows 数字签名，以及签名的公司。
fn signed_by(path: &Path, company: &str) -> Result<(), Error> {
    #[cfg(windows)]
    let signer = crate::windows::signer(path);
    #[cfg(not(windows))]
    let signer: Option<String> = {
        let _ = path;
        None
    };
    match signer {
        Some(signer) if signer == company => Ok(()),
        other => Err(Error::Untrusted(other.unwrap_or_else(|| {
            tr("没有有效的数字签名", "No valid digital signature").into()
        }))),
    }
}

#[cfg(test)]
mod tests {
    use std::{io::Write as _, net::TcpListener, thread};

    use super::*;
    use crate::files;

    /// 按路径返回固定内容的本机服务。
    fn serve(pages: Vec<(&'static str, Vec<u8>)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = [0; 2048];
                let size = std::io::Read::read(&mut stream, &mut request).unwrap();
                let request = String::from_utf8_lossy(&request[..size]).into_owned();
                let path = request.split(' ').nth(1).unwrap_or_default();
                let page = pages.iter().find(|(name, _)| *name == path);
                let (status, body) = match page {
                    Some((_, body)) => ("200 OK", body.as_slice()),
                    None => ("404 Not Found", &b""[..]),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
            }
        });
        base
    }

    fn options() -> Options<'static> {
        Options {
            direct: true,
            cancel: Cancel::default(),
            progress: &|_| {},
        }
    }

    #[test]
    fn checks_the_download() {
        let folder = tempfile::tempdir().unwrap();
        let program = folder.path().join("claude.exe");
        let body = vec![7; 3 << 20];
        let manifest = |sum: &str| {
            format!("{{\"platforms\":{{\"win32-x64\":{{\"checksum\":\"{sum}\"}}}}}}").into_bytes()
        };
        let pages = |sum: &str| {
            vec![
                ("/latest", b"2.1.0\n".to_vec()),
                ("/2.1.0/manifest.json", manifest(sum)),
                ("/2.1.0/win32-x64/claude.exe", body.clone()),
            ]
        };
        let good = serve(pages(&files::hash(&body)));
        fetch_claude(&good, "win32-x64", &program, &options()).unwrap();
        assert_eq!(fs::read(&program).unwrap(), body);

        let bad = serve(pages(&files::hash(b"other")));
        let result = fetch_claude(&bad, "win32-x64", &program, &options());
        assert!(matches!(result, Err(Error::Untrusted(_))));
        assert!(!program.exists());

        let cancelled = options();
        cancelled.cancel.cancel();
        let result = fetch_claude(&good, "win32-x64", &program, &cancelled);
        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(!program.exists());

        let blocked = serve(vec![("/latest", b"<html>blocked</html>".to_vec())]);
        let result = fetch_claude(&blocked, "win32-x64", &program, &options());
        assert!(matches!(result, Err(Error::Network(_))));
    }

    #[test]
    fn rejects_a_package_from_someone_else() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.msix");
        let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        zip.start_file("AppxManifest.xml", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"<Package><Identity Name=\"OpenAI.Codex\" Publisher=\"CN=Someone\" Version=\"1.0.0.0\"/></Package>")
            .unwrap();
        zip.finish().unwrap();
        let result = add_package(&path, CHATGPT_FAMILY, false, &options());
        assert!(matches!(result, Err(Error::Untrusted(_))), "{result:?}");
    }
}
