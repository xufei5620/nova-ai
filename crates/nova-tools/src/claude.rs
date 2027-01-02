//! Claude Code 的 `settings.json`。
//!
//! 设置了自己的密钥以后，Claude Code 不会发送官方登录，所以登录文件不用动。

use crate::{
    Endpoint, Machine,
    document::Document,
    switch::{Edit, edit},
};

const URL: &str = "ANTHROPIC_BASE_URL";

/// 认证信息。实测用户系统里留着 `ANTHROPIC_API_KEY` 时，
/// 即使另外写了 Nova 的密钥，它也会一起发出去。写成空的才会忽略。
const SECRETS: [&str; 2] = ["ANTHROPIC_API_KEY", "ANTHROPIC_CUSTOM_HEADERS"];

/// 选择亚马逊、谷歌等云服务，开着时不会用填的地址。
const CLOUDS: [&str; 6] = [
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_MANTLE",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
];

const MODELS: [&str; 7] = [
    "ANTHROPIC_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "ANTHROPIC_DEFAULT_FABLE_MODEL",
    "ANTHROPIC_SMALL_FAST_MODEL",
    "CLAUDE_CODE_SUBAGENT_MODEL",
];

/// 设置文件里的优先，写成空的也算，会盖过系统里的。
fn variable(doc: &Document, machine: &Machine, name: &str) -> Option<String> {
    match doc.get(&["env".into(), name.into()]) {
        Some(value) => value.as_str().map(|text| text.trim().to_string()),
        None => machine.env(name).map(String::from),
    }
    .filter(|value| !value.is_empty())
}

pub fn address(doc: &Document, machine: &Machine) -> Option<String> {
    CLOUDS
        .iter()
        .find(|name| variable(doc, machine, name).is_some_and(|v| v != "0" && v != "false"))
        .map(|name| {
            name.trim_start_matches("CLAUDE_CODE_USE_")
                .to_ascii_lowercase()
        })
        .or_else(|| variable(doc, machine, URL))
}

pub fn to_nova(doc: &Document, machine: &Machine, endpoint: &Endpoint) -> Vec<Edit> {
    let mut edits = vec![
        edit(&["env", URL], Some(endpoint.base_url.as_str().into())),
        edit(
            &["env", "ANTHROPIC_AUTH_TOKEN"],
            Some(endpoint.key.as_str().into()),
        ),
        edit(&["apiKeyHelper"], None),
    ];
    edits.extend(SECRETS.map(|name| edit(&["env", name], Some("".into()))));
    edits.extend(clear(doc, machine, &CLOUDS));
    edits.extend(models(doc, machine, endpoint.model.as_deref()));
    edits
}

pub fn to_official(doc: &Document, machine: &Machine, foreign: bool) -> Vec<Edit> {
    if !foreign {
        return Vec::new();
    }
    let mut edits = clear(doc, machine, &[URL, "ANTHROPIC_AUTH_TOKEN"]);
    edits.extend(clear(doc, machine, &SECRETS));
    edits.extend(clear(doc, machine, &CLOUDS));
    edits.push(edit(&["apiKeyHelper"], None));
    edits.extend(models(doc, machine, None));
    edits
}

/// 去掉几个变量。系统里也有时，删掉会换成系统里的那个，所以写成空的。
fn clear(doc: &Document, machine: &Machine, names: &[&str]) -> Vec<Edit> {
    names
        .iter()
        .filter_map(|name| {
            let path = &["env", name];
            if machine.env(name).is_some() {
                Some(edit(path, Some("".into())))
            } else {
                doc.get(&path.map(String::from)).map(|_| edit(path, None))
            }
        })
        .collect()
}

fn models(doc: &Document, machine: &Machine, wanted: Option<&str>) -> Vec<Edit> {
    let foreign: Vec<_> = MODELS
        .into_iter()
        .filter(|name| variable(doc, machine, name).is_some_and(|model| !is_claude(&model)))
        .collect();
    let mut edits = clear(doc, machine, &foreign);
    match wanted {
        Some(model) => edits.push(edit(&["model"], Some(model.into()))),
        None if doc.text(&["model"]).is_some_and(|name| !is_claude(&name)) => {
            edits.push(edit(&["model"], None));
        }
        None => {}
    }
    edits
}

fn is_claude(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    [
        "claude", "opus", "sonnet", "haiku", "fable", "default", "best",
    ]
    .iter()
    .any(|prefix| model.starts_with(prefix))
}

/// 系统里设置的、会影响连接的变量。
pub fn overrides(machine: &Machine) -> Vec<String> {
    [URL, "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN"]
        .iter()
        .chain(&SECRETS)
        .chain(&CLOUDS)
        .chain(&MODELS)
        .filter(|name| machine.env(name).is_some())
        .map(|name| name.to_string())
        .collect()
}

pub fn managed_marker(doc: &Document) -> bool {
    ["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"]
        .iter()
        .any(|name| doc.text(&["env", name]).as_deref() == Some("PROXY_MANAGED"))
}
