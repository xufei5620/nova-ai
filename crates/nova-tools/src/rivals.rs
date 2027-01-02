//! 同类软件。只看它们有没有在管这个工具，不改它们的任何文件。

use serde::Serialize;
use serde_json::Value;

use crate::{Machine, Settings, files};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Rival {
    CcSwitch,
    CodexPlusPlus,
}

impl Rival {
    pub fn name(self) -> &'static str {
        match self {
            Self::CcSwitch => "CC Switch",
            Self::CodexPlusPlus => "Codex++",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Rivals {
    /// 电脑上有它们留下的文件。
    pub present: Vec<Rival>,
    /// 正在接管这份设置：启动和退出时会改写它，要先在那边退出管理。
    pub managing: Option<Rival>,
    /// CC Switch 替用户收着 ChatGPT 的登录，在它那里切回官方就会还回来。
    pub holds_login: bool,
}

/// CC Switch 本机转发用的端口。
const CC_SWITCH_PORT: u16 = 15721;

pub fn inspect(
    machine: &Machine,
    settings: Settings,
    address: Option<&str>,
    marked: bool,
) -> Rivals {
    let folder = machine.home.join(".cc-switch");
    let mut present = Vec::new();
    if folder.is_dir() {
        present.push(Rival::CcSwitch);
    }
    if settings == Settings::Codex && machine.home.join(".codex-session-delete").is_dir() {
        present.push(Rival::CodexPlusPlus);
    }
    let state = files::read(&folder.join("live-state.json"))
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or_default();
    let app = match settings {
        Settings::Codex => "codex",
        Settings::ClaudeCode => "claude",
    };
    let routed = address
        .and_then(|address| reqwest::Url::parse(address).ok())
        .is_some_and(|url| is_local(&url) && url.port() == Some(CC_SWITCH_PORT));
    let managing = marked || routed || state["apps"][app]["mode"] == "proxy";
    Rivals {
        present,
        managing: managing.then_some(Rival::CcSwitch),
        holds_login: settings == Settings::Codex && folder.join("codex-login-stash.json").exists(),
    }
}

pub fn is_local(url: &reqwest::Url) -> bool {
    matches!(
        url.host_str(),
        Some("localhost" | "127.0.0.1" | "[::1]" | "0.0.0.0")
    )
}
