use std::{
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{Machine, Tool, process};

pub(crate) const CHATGPT_FAMILY: &str = "OpenAI.Codex_2p2nqsd0c76g0";
pub(crate) const CLAUDE_FAMILY: &str = "Claude_pzs8sxrjxfjjc";

/// 当初是怎么装的，更新时要用同一种办法。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Method {
    /// 官方安装程序，会自己更新。
    Official,
    Npm,
    WinGet,
    /// Windows 应用包，来自商店或官方的独立安装包。
    Package,
    Other,
}

/// 可以存下来，下次先显示上次的结果，后台再更新。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installation {
    pub tool: Tool,
    pub method: Method,
    pub path: PathBuf,
    /// 桌面端马上就有，命令行工具要用 [`version`] 另外查。
    pub version: Option<String>,
    /// Windows 认为这个应用包是完好的。
    pub healthy: bool,
}

/// 有没有装。只看文件和系统里的登记，不运行程序，很快。
pub fn find(machine: &Machine, tool: Tool) -> Option<Installation> {
    let program = match tool {
        Tool::ChatGpt => return packaged(tool, CHATGPT_FAMILY),
        Tool::ClaudeDesktop => {
            // 官网的另一种安装程序装出来的不是应用包。
            return packaged(tool, CLAUDE_FAMILY)
                .or_else(|| registered(tool, &["AnthropicClaude"], "claude.exe"));
        }
        // 国内版和国际版都认。
        Tool::WorkBuddy => {
            let ids = [
                "BFD312E9-1019-4F57-9F44-F86246833B50",
                "C02C88CB-5DAE-4330-AEC1-572CFD048A59",
            ];
            return registered(tool, &ids, "WorkBuddy.exe");
        }
        Tool::DeepSeek => {
            let ids = ["1bf39983-50d0-5fe0-9ef4-cece76f67c5e"];
            return registered(tool, &ids, "DeepSeek Harness.exe");
        }
        Tool::Antigravity => {
            let ids = ["121a0be4-63bd-531e-acf8-fc3924c7e984"];
            return registered(tool, &ids, "Antigravity.exe");
        }
        Tool::CodexCli => "codex",
        Tool::ClaudeCode => "claude",
        Tool::GrokBuild => "grok",
        Tool::Agy => "agy",
    };
    candidates(machine, tool, program)
        .into_iter()
        .find(|path| path.is_file())
        .map(|path| Installation {
            tool,
            method: method(machine, &path),
            path,
            version: None,
            healthy: true,
        })
}

#[cfg(windows)]
fn packaged(tool: Tool, family: &str) -> Option<Installation> {
    let package = crate::windows::find_package(family)?;
    Some(Installation {
        tool,
        method: Method::Package,
        path: package.path,
        version: Some(package.version.map(|part| part.to_string()).join(".")),
        healthy: package.healthy,
    })
}

#[cfg(not(windows))]
fn packaged(_: Tool, _: &str) -> Option<Installation> {
    None
}

/// 普通安装程序装的软件，看它在系统的卸载列表里登记的位置。
#[cfg(windows)]
fn registered(tool: Tool, ids: &[&str], program: &str) -> Option<Installation> {
    ids.iter().find_map(|id| {
        let entry = crate::windows::uninstall_entry(id)?;
        let path = entry
            .programs(program)
            .into_iter()
            .find(|path| path.is_file())?;
        Some(Installation {
            tool,
            method: Method::Official,
            path,
            version: entry.version,
            healthy: true,
        })
    })
}

#[cfg(not(windows))]
fn registered(_: Tool, _: &[&str], _: &str) -> Option<Installation> {
    None
}

/// 命令行工具官方安装的位置。
pub(crate) fn official_folder(machine: &Machine, tool: Tool) -> PathBuf {
    match tool {
        Tool::CodexCli => machine.local.join("Programs/OpenAI/Codex/bin"),
        Tool::GrokBuild => machine.home.join(".grok/bin"),
        Tool::Agy => machine.local.join("agy/bin"),
        _ => machine.home.join(".local/bin"),
    }
}

/// 先找终端里实际会运行的那个，再找刚装好、还没进 PATH 的。
fn candidates(machine: &Machine, tool: Tool, program: &str) -> Vec<PathBuf> {
    let path = machine
        .env
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("PATH"));
    let mut folders: Vec<PathBuf> = path
        .map(|(_, value)| std::env::split_paths(value).collect())
        .unwrap_or_default();
    // 这里是商店应用的别名，不是真正的程序。
    folders.retain(|folder| !folder.ends_with("Microsoft/WindowsApps"));
    folders.push(official_folder(machine, tool));
    if let Some(roaming) = machine.env("APPDATA") {
        folders.push(Path::new(roaming).join("npm"));
    }
    folders.push(machine.local.join("Microsoft/WinGet/Links"));
    let names: Vec<String> = match cfg!(windows) {
        true => vec![format!("{program}.exe"), format!("{program}.cmd")],
        false => vec![program.to_string()],
    };
    folders
        .iter()
        .filter(|folder| folder.is_absolute())
        // 重新拼一遍，Windows 上就不会混着两种斜杠。
        .map(|folder| folder.components().collect::<PathBuf>())
        .flat_map(|folder| names.iter().map(move |name| folder.join(name)))
        .collect()
}

fn method(machine: &Machine, path: &Path) -> Method {
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = format!("{}|{}", path.display(), real.display())
        .replace('\\', "/")
        .to_lowercase();
    let official = [
        machine.home.join(".local/bin"),
        machine.local.join("Programs/OpenAI/Codex"),
        machine.home.join(".grok/bin"),
        machine.local.join("agy/bin"),
    ];
    if text.contains("/winget/") {
        Method::WinGet
    } else if text.contains("/npm/") || text.contains("/node_modules/") || text.contains(".cmd|") {
        Method::Npm
    } else if official.iter().any(|folder| path.starts_with(folder)) {
        Method::Official
    } else {
        Method::Other
    }
}

/// 命令行工具的版本。要运行一次它，放在后台做。
pub fn version(installation: &Installation) -> Option<String> {
    if !installation.tool.is_command_line() {
        return installation.version.clone();
    }
    let output = process::run(
        Command::new(&installation.path).arg("--version"),
        Duration::from_secs(20),
    )
    .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.split_whitespace()
        .find(|word| word.starts_with(|c: char| c.is_ascii_digit()) && word.contains('.'))
        .map(String::from)
}
