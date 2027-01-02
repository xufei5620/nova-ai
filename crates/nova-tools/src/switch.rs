//! 官方账号、Nova、保持原样三种状态的切换，以及发现设置后来被谁改了。

use std::{fs::File, io};

use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    Endpoint, Error, Machine, Rivals, Settings, claude, codex,
    document::Document,
    files,
    login::{self, Kind, Live, Place},
    rivals,
};

/// 要改的一项：在哪里，改成什么。`None` 是删掉。
pub(crate) type Edit = (Vec<String>, Option<Value>);

pub(crate) fn edit(path: &[&str], value: Option<Value>) -> Edit {
    (path.iter().map(|key| key.to_string()).collect(), value)
}

/// 用户选的状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// 去掉 Nova 写的每一项，回到第一次改之前。
    Keep,
    Official,
    Nova(Endpoint),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    #[default]
    Keep,
    Official,
    Nova,
}

/// 工具现在实际连到哪里。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case", tag = "kind", content = "address")]
pub enum Service {
    Official,
    Nova,
    /// 本机的另一个程序，它没开时工具连不上。
    Local(String),
    Other(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LoginState {
    /// 登录归工具自己管，Nova 不需要看。
    Untouched,
    /// 官方登录就在原处。
    Account,
    Key,
    Missing,
    /// Nova 收着，切回官方账号或恢复原样时放回去。
    KeptByNova,
    /// CC Switch 收着，在它那里切回官方就会还回来。
    KeptByCcSwitch,
    /// 在系统凭据库里，Nova 看不到。
    Keyring,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    /// 用户上次在 Nova 里选的。
    pub mode: Mode,
    pub service: Service,
    /// Nova 写好之后又被改掉的项。不为空时提示用户，再调用一次 `apply` 就恢复。
    pub changed: Vec<String>,
    pub login: LoginState,
    /// 官方登录和别家的地址放在一起，继续用会把登录发给那家。要马上提醒。
    pub exposed: bool,
    /// 上次切换中途断了，重新选一次就好。
    pub interrupted: bool,
    pub rivals: Rivals,
    /// 系统里设置的、会影响这个工具的环境变量。
    pub variables: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Outcome {
    /// 设置有没有变。变了的话，正开着的工具要重新打开才生效。
    pub changed: bool,
    pub login: LoginState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Applied {
    path: Vec<String>,
    before: Option<Value>,
    /// 写入的值的哈希。不存原文，免得密钥多一份。
    after: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Original {
    /// 备份的文件名。
    Backup(String),
    Missing,
}

/// 一份设置的切换记录。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    mode: Mode,
    original: Original,
    /// 写完后整个文件的哈希。没变过就能用备份一字不差地还原。
    written: String,
    applied: Vec<Applied>,
    /// 改之前的地址和登录。
    address: Option<String>,
    login: Option<Kind>,
    /// Nova 的地址和密钥的哈希。
    nova: Option<(String, String)>,
    language: Option<String>,
    pending: bool,
}

fn record_file(machine: &Machine, settings: Settings) -> std::path::PathBuf {
    machine.store(match settings {
        Settings::Codex => "codex-state.json",
        Settings::ClaudeCode => "claude-code-state.json",
    })
}

fn load(machine: &Machine, settings: Settings) -> Result<Option<Record>, Error> {
    let path = record_file(machine, settings);
    files::read(&path)?
        .map(|text| {
            serde_json::from_str(&text).map_err(|error| Error::Unreadable {
                path,
                reason: error.to_string(),
            })
        })
        .transpose()
}

fn save(machine: &Machine, settings: Settings, record: Option<&Record>) -> io::Result<()> {
    let path = record_file(machine, settings);
    match record {
        Some(record) => files::write(&path, &serde_json::to_string_pretty(record)?),
        None => files::remove(&path),
    }
}

fn parse(machine: &Machine, settings: Settings, text: Option<&str>) -> Result<Document, Error> {
    let text = text.unwrap_or_default();
    match settings {
        Settings::Codex => Document::toml(text),
        Settings::ClaudeCode => Document::json(text),
    }
    .map_err(|reason| Error::Unreadable {
        path: machine.settings_file(settings),
        reason,
    })
}

fn address(machine: &Machine, settings: Settings, doc: &Document) -> Option<String> {
    match settings {
        Settings::Codex => codex::address(doc),
        Settings::ClaudeCode => claude::address(doc, machine),
    }
}

fn is_official(address: Option<&str>) -> bool {
    let Some(address) = address else { return true };
    let Ok(url) = Url::parse(address) else {
        return false;
    };
    url.scheme() == "https"
        && matches!(
            url.host_str(),
            Some("api.openai.com" | "chatgpt.com" | "api.anthropic.com")
        )
}

fn fingerprint(value: Option<&Value>) -> String {
    files::hash(serde_json::to_string(&value).unwrap_or_default().as_bytes())
}

/// 去掉多余的 `/v1`。除了本机，只接受加密的地址，密钥不能明文上网。
fn normalize(endpoint: &Endpoint) -> Result<Endpoint, Error> {
    let base = endpoint.base_url.trim().trim_end_matches('/');
    let base = base
        .strip_suffix("/v1")
        .unwrap_or(base)
        .trim_end_matches('/');
    let key = endpoint.key.trim();
    let url = Url::parse(base).map_err(|_| Error::Endpoint)?;
    let safe = url.scheme() == "https" || (url.scheme() == "http" && rivals::is_local(&url));
    let plain = url.username().is_empty() && url.query().is_none() && url.fragment().is_none();
    if !safe || !plain || key.is_empty() || key.contains(char::is_whitespace) {
        return Err(Error::Endpoint);
    }
    Ok(Endpoint {
        base_url: base.into(),
        key: key.into(),
        model: endpoint.model.clone().filter(|m| !m.trim().is_empty()),
    })
}

/// 切换一份设置。`language` 是 ChatGPT 桌面端的界面语言，例如 `zh-CN`，
/// 不填就不管；其他工具没有这一项。
///
/// 中途失败会退回原来的样子；被强行结束时，再选一次就会接着做完。
pub fn apply(
    machine: &Machine,
    settings: Settings,
    choice: &Choice,
    language: Option<&str>,
) -> Result<Outcome, Error> {
    std::fs::create_dir_all(&machine.store)?;
    // 两个 Nova 窗口同时切换时排队。
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(machine.store("lock"))?;
    lock.lock()?;

    let language = language.filter(|_| settings == Settings::Codex);
    let endpoint = match choice {
        Choice::Nova(endpoint) => Some(normalize(endpoint)?),
        _ => None,
    };
    let path = machine.settings_file(settings);
    let current = files::read(&path)?;
    let record = load(machine, settings)?;
    if *choice == Choice::Keep && language.is_none() && record.is_none() {
        return Ok(Outcome {
            changed: false,
            login: status(machine, settings)?.login,
        });
    }

    // 先在内存里回到 Nova 改之前的样子，再从那里算要改什么。
    let (base, exact) = baseline(machine, settings, current.as_deref(), record.as_ref())?;
    let before = address(machine, settings, &base);
    let ours = record.as_ref().and_then(|r| r.nova.as_ref());
    let ours = ours.map(|(_, key)| key.as_str());
    let live = match settings {
        Settings::Codex => login::inspect(machine, ours)?,
        Settings::ClaudeCode => Live::Missing,
    };
    let login = original_login(record.as_ref(), live, before.as_deref());

    let foreign = !is_official(before.as_deref());
    let (mode, mut edits) = match (&endpoint, settings) {
        (Some(nova), Settings::Codex) => (Mode::Nova, codex::to_nova(&base, nova)),
        (Some(nova), Settings::ClaudeCode) => (Mode::Nova, claude::to_nova(&base, machine, nova)),
        (None, _) if *choice == Choice::Keep => (Mode::Keep, Vec::new()),
        (None, Settings::Codex) => (Mode::Official, codex::to_official(&base, foreign)),
        (None, Settings::ClaudeCode) => {
            (Mode::Official, claude::to_official(&base, machine, foreign))
        }
    };
    edits.extend(language.map(codex::language));

    let mut doc = base.clone();
    let mut applied = Vec::new();
    for (key, value) in edits {
        let old = base.get(&key);
        if old != value && !doc.set(&key, value.as_ref()) {
            return Err(Error::Unreadable {
                path,
                reason: key.join("."),
            });
        }
        applied.push(Applied {
            path: key,
            before: old,
            after: fingerprint(value.as_ref()),
        });
    }
    let after = address(machine, settings, &doc);
    let untouched = applied
        .iter()
        .all(|item| fingerprint(item.before.as_ref()) == item.after);
    let text = match &exact {
        Some(original) if untouched => original.clone(),
        _ if untouched && record.is_none() => current.clone(),
        _ => Some(doc.render()),
    };

    let target = match (&endpoint, mode) {
        (Some(nova), _) => Place::Nova(&nova.key),
        // 原来就连着官方时，用户用的是账号还是官方的密钥都照旧。
        (None, Mode::Official) if foreign => Place::Saved(Kind::Account),
        (None, Mode::Official) => Place::Saved(login.unwrap_or(Kind::Account)),
        (None, _) => login.map_or(Place::Empty, Place::Saved),
    };
    let login_changes = settings == Settings::Codex
        && !match (live, target) {
            (Live::Ours, Place::Nova(key)) => ours == Some(files::hash(key.as_bytes()).as_str()),
            (Live::Other(live), Place::Saved(kind)) => live == kind,
            (Live::Missing, Place::Saved(kind)) => !login::saved(machine, kind).exists(),
            (Live::Missing, Place::Empty) => true,
            _ => false,
        };
    let changed = text != current || login_changes;
    // ChatGPT 和 Codex 开着时，内存里的官方登录会跟着新地址发出去，还会写回登录文件。
    if changed && settings == Settings::Codex {
        let running = (machine.running)(settings);
        if !running.is_empty() {
            return Err(Error::Running(running));
        }
    }

    let original = match (&record, &exact, &current) {
        (Some(record), Some(_), _) => record.original.clone(),
        (None, _, None) => Original::Missing,
        // 中途被别的软件改过时，原件是它改完、再去掉 Nova 那几项的样子。
        (_, _, current) => {
            let name = match settings {
                Settings::Codex => "codex-config.toml",
                Settings::ClaudeCode => "claude-code-settings.json",
            };
            let text = match (&record, current) {
                (None, Some(current)) => current.clone(),
                _ => base.render(),
            };
            Original::Backup(files::back_up(&text, &machine.store("backups"), name)?)
        }
    };
    let mut next = Record {
        mode,
        original,
        written: files::hash(text.as_deref().unwrap_or_default().as_bytes()),
        applied,
        address: before,
        login,
        nova: endpoint
            .as_ref()
            .map(|nova| (nova.base_url.clone(), files::hash(nova.key.as_bytes()))),
        language: language.map(String::from),
        pending: true,
    };
    save(machine, settings, Some(&next))?;

    let put_login = || match settings {
        Settings::Codex if login_changes => login::place(machine, ours, target),
        _ => Ok(()),
    };
    let put_settings = || match &text {
        _ if text == current => Ok(()),
        Some(text) => files::write(&path, text),
        None => files::remove(&path),
    };
    let old_login = match live {
        Live::Ours => files::read(&login::file(machine))?,
        _ => None,
    };
    // 官方登录不能和别家的地址同时出现，哪怕只有一瞬间：
    // 换到别家时先收登录，回到官方时先改地址。
    let result = if is_official(after.as_deref()) {
        put_settings().and_then(|()| put_login())
    } else {
        put_login().and_then(|()| put_settings())
    };
    if let Err(error) = result {
        undo(
            machine,
            settings,
            current.as_deref(),
            live,
            old_login.as_deref(),
            next.nova.as_ref().map(|(_, key)| key.as_str()).or(ours),
        );
        let _ = save(machine, settings, record.as_ref());
        return Err(error.into());
    }

    next.pending = false;
    let done = mode == Mode::Keep && next.applied.is_empty();
    save(machine, settings, (!done).then_some(&next))?;
    Ok(Outcome {
        changed,
        login: status(machine, settings)?.login,
    })
}

/// 切换没做完时退回去。尽力而为，做不到的部分由 `status` 报告。
fn undo(
    machine: &Machine,
    settings: Settings,
    current: Option<&str>,
    live: Live,
    old_login: Option<&str>,
    ours: Option<&str>,
) {
    let path = machine.settings_file(settings);
    let same = |text: Option<&str>| files::read(&path).is_ok_and(|now| now.as_deref() == text);
    if !same(current) {
        let _ = match current {
            Some(text) => files::write(&path, text),
            None => files::remove(&path),
        };
    }
    // 设置没退回去就不放官方登录。
    if settings == Settings::Codex && same(current) {
        let _ = match (live, old_login) {
            (Live::Ours, Some(text)) => login::place(machine, ours, Place::Empty)
                .and_then(|()| files::write(&login::file(machine), text)),
            (Live::Other(kind), _) => login::place(machine, ours, Place::Saved(kind)),
            _ => login::place(machine, ours, Place::Empty),
        };
    }
}

/// Nova 改之前的设置，以及能一字不差还原时的原文（`Some(None)` 是原来没有文件）。
#[allow(clippy::option_option)]
fn baseline(
    machine: &Machine,
    settings: Settings,
    current: Option<&str>,
    record: Option<&Record>,
) -> Result<(Document, Option<Option<String>>), Error> {
    let Some(record) = record else {
        return Ok((parse(machine, settings, current)?, None));
    };
    if files::hash(current.unwrap_or_default().as_bytes()) == record.written {
        let original = match &record.original {
            Original::Backup(name) => files::read(&machine.store("backups").join(name))?.map(Some),
            Original::Missing => Some(None),
        };
        if let Some(original) = original {
            return Ok((
                parse(machine, settings, original.as_deref())?,
                Some(original),
            ));
        }
    }
    let mut doc = parse(machine, settings, current)?;
    for item in record.applied.iter().rev() {
        // 后来被改成别的值的，以现在的为准。
        if fingerprint(doc.get(&item.path).as_ref()) == item.after {
            doc.set(&item.path, item.before.as_ref());
        }
    }
    Ok((doc, None))
}

/// Nova 改之前用的是哪种登录。
fn original_login(record: Option<&Record>, live: Live, address: Option<&str>) -> Option<Kind> {
    let now = match live {
        Live::Other(kind) => Some(kind),
        _ => None,
    };
    match record {
        Some(record) if record.mode != Mode::Keep || record.pending => match now {
            Some(Kind::Key) => now,
            Some(Kind::Account) if is_official(address) => now,
            // 设置已经被别的软件指到另一家，把官方登录放回去会发给它，所以先替用户收着。
            _ if record.login == Some(Kind::Account)
                && !is_official(address)
                && record.address.as_deref() != address =>
            {
                None
            }
            _ => record.login,
        },
        _ => now,
    }
}

/// 看一眼现在的情况，不改任何东西。从 Nova 打开工具之前，以及平时在后台都可以调用。
pub fn status(machine: &Machine, settings: Settings) -> Result<Status, Error> {
    let text = files::read(&machine.settings_file(settings))?;
    let doc = parse(machine, settings, text.as_deref())?;
    let record = load(machine, settings)?;
    let address = address(machine, settings, &doc);
    let nova = record.as_ref().and_then(|record| record.nova.as_ref());

    let mut changed: Vec<String> = record
        .iter()
        .flat_map(|record| &record.applied)
        .filter(|item| fingerprint(doc.get(&item.path).as_ref()) != item.after)
        .map(|item| item.path.join("."))
        .collect();

    let service = match &address {
        address if is_official(address.as_deref()) => Service::Official,
        Some(address)
            if nova
                .is_some_and(|(url, _)| address.strip_suffix("/v1").unwrap_or(address) == url) =>
        {
            Service::Nova
        }
        Some(address) => match Url::parse(address) {
            Ok(url) if rivals::is_local(&url) => Service::Local(address.clone()),
            _ => Service::Other(address.clone()),
        },
        None => Service::Official,
    };
    let marked = match settings {
        Settings::Codex => codex::managed_marker(&doc),
        Settings::ClaudeCode => claude::managed_marker(&doc),
    };
    let rivals = rivals::inspect(machine, settings, address.as_deref(), marked);

    let (login, exposed) = match settings {
        Settings::ClaudeCode => (LoginState::Untouched, false),
        Settings::Codex => {
            let live = login::inspect(machine, nova.map(|(_, key)| key.as_str()))?;
            if nova.is_some() && live != Live::Ours {
                changed.push("auth.json".into());
            }
            let login = match live {
                Live::Other(Kind::Account) => LoginState::Account,
                Live::Other(Kind::Key) => LoginState::Key,
                _ if login::saved(machine, Kind::Account).exists() => LoginState::KeptByNova,
                _ if nova.is_none() && codex::uses_keyring(&doc) => LoginState::Keyring,
                _ if rivals.holds_login => LoginState::KeptByCcSwitch,
                _ => LoginState::Missing,
            };
            // 发给本机转发程序的不算，那是 CC Switch 的正常用法。
            let away = matches!(service, Service::Nova | Service::Other(_));
            (login, away && sends_login(&doc, live))
        }
    };
    Ok(Status {
        mode: record.as_ref().map(|r| r.mode).unwrap_or_default(),
        service,
        changed,
        login,
        exposed,
        interrupted: record.as_ref().is_some_and(|record| record.pending),
        rivals,
        variables: match settings {
            Settings::Codex => codex::overrides(machine),
            Settings::ClaudeCode => claude::overrides(machine),
        },
    })
}

/// 自定义服务默认用自己的密钥，写明要用官方登录时才会把它发出去。
fn sends_login(doc: &Document, live: Live) -> bool {
    let custom = codex::custom(doc);
    live == Live::Other(Kind::Account)
        && custom.is_none_or(|name| {
            doc.get(&["model_providers", &name, "requires_openai_auth"].map(String::from))
                == Some(true.into())
        })
}
