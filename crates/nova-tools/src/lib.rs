//! 安装、打开用户电脑上独立的 AI 工具，并在官方账号和 Nova 之间切换它们的设置。
//!
//! 几条规则：
//! - 先看再动，已经装好的不重装；不改官方程序，只改它们自己的设置文件。
//! - 只改需要的几项，第一次改之前留备份，随时能恢复原样。
//! - 被别的软件改了只报告，不在后台抢着改回去。
//! - 官方登录只移动不复制，任何时候都不和 Nova 的地址放在一起。
//! - 不碰旧会话文件。
//!
//! 接入新工具：在 [`Tool`] 里加一项，设置文件不同的再加一个 [`Settings`]，
//! 并照 `codex.rs`、`claude.rs` 写出它的地址在哪、每种状态要改哪几项。

mod claude;
mod codex;
mod detect;
mod document;
mod download;
mod error;
mod files;
mod install;
mod launch;
mod login;
mod machine;
mod msix;
mod net;
mod process;
mod rivals;
mod source;
mod switch;
#[cfg(windows)]
mod windows;
mod workspace;

pub use detect::{Installation, Method, find, version};
pub use error::Error;
pub use install::{
    Bucket, Cancel, Options, Progress, behind_proxy, install, install_as_admin, latest, update,
};
pub use launch::{Started, explain_exit, open};
pub use machine::Machine;
pub use rivals::{Rival, Rivals};
pub use source::{Source, newer, website};
pub use switch::{Choice, LoginState, Mode, Outcome, Service, Status, apply, status};

use serde::{Deserialize, Serialize};

/// 可以单独安装和打开的工具。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Tool {
    /// ChatGPT 桌面端，里面带 Codex。
    ChatGpt,
    CodexCli,
    ClaudeDesktop,
    ClaudeCode,
    DeepSeek,
    WorkBuddy,
    /// Grok Build 的命令行版。
    GrokBuild,
    /// Antigravity 桌面端。
    Antigravity,
    /// Antigravity 的命令行版。
    Agy,
}

impl Tool {
    pub const ALL: [Self; 9] = [
        Self::ChatGpt,
        Self::CodexCli,
        Self::ClaudeDesktop,
        Self::ClaudeCode,
        Self::DeepSeek,
        Self::WorkBuddy,
        Self::GrokBuild,
        Self::Antigravity,
        Self::Agy,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::ChatGpt => "ChatGPT",
            Self::CodexCli => "Codex",
            Self::ClaudeDesktop => "Claude",
            Self::ClaudeCode => "Claude Code",
            Self::DeepSeek => "DeepSeek Harness",
            Self::WorkBuddy => "WorkBuddy",
            Self::GrokBuild => "Grok Build",
            Self::Antigravity => "Antigravity",
            Self::Agy => "agy",
        }
    }

    /// 在终端窗口里用的工具。
    pub fn is_command_line(self) -> bool {
        matches!(
            self,
            Self::CodexCli | Self::ClaudeCode | Self::GrokBuild | Self::Agy
        )
    }

    /// 这个工具读哪一份设置，`None` 是 Nova 还不会切换它的账号。
    /// ChatGPT 桌面端和 Codex 命令行共用一份，切换时一起变。
    pub fn settings(self) -> Option<Settings> {
        match self {
            Self::ChatGpt | Self::CodexCli => Some(Settings::Codex),
            Self::ClaudeCode => Some(Settings::ClaudeCode),
            _ => None,
        }
    }
}

/// 一份设置文件。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Settings {
    Codex,
    ClaudeCode,
}

/// 要接入的服务。地址和密钥由调用者给，这里不写死任何站点。
#[derive(Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// 站点的根地址，不带 `/v1`。
    pub base_url: String,
    pub key: String,
    /// 不填就保留用户原来的选择，原来的模型属于别家时交给工具自己选。
    pub model: Option<String>,
}

// 避免密钥进日志。
impl std::fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Endpoint")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}
