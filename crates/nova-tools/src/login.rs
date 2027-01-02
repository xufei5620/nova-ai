//! Codex 的登录文件。官方登录只移动不复制：它会定期换新，留两份会互相失效。

use std::{io, path::PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Machine, files};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// ChatGPT 账号，也包括认不出来的登录方式，按最需要保护的处理。
    Account,
    Key,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Live {
    Missing,
    /// Nova 写进去的密钥。
    Ours,
    Other(Kind),
}

/// 想让登录文件变成什么样。
#[derive(Clone, Copy)]
pub enum Place<'a> {
    Nova(&'a str),
    Saved(Kind),
    Empty,
}

pub fn file(machine: &Machine) -> PathBuf {
    machine.codex_home().join("auth.json")
}

/// 收好的登录放在这里。
pub fn saved(machine: &Machine, kind: Kind) -> PathBuf {
    machine.store(match kind {
        Kind::Account => "codex-account.json",
        Kind::Key => "codex-key.json",
    })
}

/// `ours` 是 Nova 上次写入的密钥的哈希。
pub fn inspect(machine: &Machine, ours: Option<&str>) -> io::Result<Live> {
    let Some(text) = files::read(&file(machine))? else {
        return Ok(Live::Missing);
    };
    let Ok(auth) = serde_json::from_str::<Value>(&text) else {
        return Ok(Live::Other(Kind::Account));
    };
    let key = auth["OPENAI_API_KEY"].as_str().filter(|k| !k.is_empty());
    let account = [
        "tokens",
        "agent_identity",
        "personal_access_token",
        "bedrock_api_key",
        "bedrock_access_keys",
    ]
    .iter()
    .any(|name| !auth[name].is_null());
    Ok(match key {
        Some(key) if !account && ours == Some(files::hash(key.as_bytes()).as_str()) => Live::Ours,
        Some(_) if !account => Live::Other(Kind::Key),
        None if !account && auth["auth_mode"].is_null() => Live::Missing,
        _ => Live::Other(Kind::Account),
    })
}

pub fn place(machine: &Machine, ours: Option<&str>, target: Place) -> io::Result<()> {
    let path = file(machine);
    let live = inspect(machine, ours)?;
    match (live, target) {
        (Live::Other(live), Place::Saved(kind)) if live == kind => return Ok(()),
        // 用户退出后重新登录过，或者 Nova 的密钥换了，都按现在的为准。
        (Live::Other(kind), _) => files::relocate(&path, &saved(machine, kind))?,
        (Live::Ours | Live::Missing, _) => files::remove(&path)?,
    }
    match target {
        Place::Nova(key) => {
            let auth = json!({ "auth_mode": "apikey", "OPENAI_API_KEY": key });
            files::write(&path, &format!("{auth:#}\n"))
        }
        Place::Saved(kind) => {
            let saved = saved(machine, kind);
            if saved.exists() {
                files::relocate(&saved, &path)?;
            }
            Ok(())
        }
        Place::Empty => Ok(()),
    }
}
