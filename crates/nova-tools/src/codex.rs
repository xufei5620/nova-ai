//! Codex 命令行和 ChatGPT 桌面端共用的 `config.toml`。
//!
//! Codex 的会话列表按服务名称筛选，所以这里只换地址、不换名称，旧会话照样看得到。

use crate::{
    Endpoint, Machine,
    document::Document,
    switch::{Edit, edit},
};

/// 会改变登录方式或多带内容的项。换了地址以后，不能把给原来那家的东西发给 Nova。
const PROVIDER_EXTRAS: [&str; 14] = [
    "env_key",
    "env_key_instructions",
    "experimental_bearer_token",
    "auth",
    "gateway_oauth",
    "aws",
    "project_id",
    "location",
    "credential_file",
    "query_params",
    "http_headers",
    "env_http_headers",
    "model_catalog_url",
    "usage_url",
];

/// 正在用的自定义服务名称。
pub fn custom(doc: &Document) -> Option<String> {
    let name = doc.text(&["model_provider"])?;
    let table = ["model_providers".to_string(), name.clone()];
    (name != "openai" && doc.get(&table).is_some()).then_some(name)
}

/// 现在连到哪里，`None` 是官方默认的地址。
pub fn address(doc: &Document) -> Option<String> {
    match (doc.text(&["model_provider"]), custom(doc)) {
        (_, Some(name)) => doc
            .text(&["model_providers", &name, "base_url"])
            .or(Some(name)),
        // 内置的其他服务，例如本机的 ollama。
        (Some(name), None) if name != "openai" => Some(name),
        _ => doc.text(&["openai_base_url"]),
    }
}

pub fn to_nova(doc: &Document, endpoint: &Endpoint) -> Vec<Edit> {
    let url = format!("{}/v1", endpoint.base_url);
    let mut edits = match custom(doc) {
        // 沿用原来的名称，在它下面开的会话才不会从列表里消失。
        Some(name) => {
            let at = |key: &str| ["model_providers", &name, key].map(String::from).to_vec();
            let mut edits = vec![
                (at("base_url"), Some(url.into())),
                (at("wire_api"), Some("responses".into())),
                (at("requires_openai_auth"), Some(true.into())),
            ];
            edits.extend(PROVIDER_EXTRAS.iter().map(|key| (at(key), None)));
            edits
        }
        None => {
            let mut edits = vec![edit(&["openai_base_url"], Some(url.into()))];
            if doc.text(&["model_provider"]).is_some() {
                edits.push(edit(&["model_provider"], Some("openai".into())));
            }
            edits
        }
    };
    edits.extend([
        // 登录存在系统凭据库的用户，改成只读文件里的 Nova 密钥，凭据库里的官方登录不动。
        edit(&["cli_auth_credentials_store"], Some("file".into())),
        edit(&["model_catalog_json"], None),
    ]);
    // 不用 forced_login_method 拦住官方登录：别的软件切回官方时不会清掉它，
    // Codex 会因此删掉用户的登录。改由 `status` 发现后提醒。
    edits.extend(model(doc, endpoint.model.as_deref()));
    edits
}

pub fn to_official(doc: &Document, foreign: bool) -> Vec<Edit> {
    if !foreign {
        return Vec::new();
    }
    let mut edits = vec![
        edit(&["openai_base_url"], None),
        edit(&["model_provider"], None),
        edit(&["model_catalog_json"], None),
    ];
    edits.extend(model(doc, None));
    edits
}

/// 原来选的模型属于别家时，换了服务就不存在了，去掉以后由 Codex 选默认的。
fn model(doc: &Document, wanted: Option<&str>) -> Option<Edit> {
    let name = doc.text(&["model"]);
    let openai = name.as_deref().is_none_or(|name| {
        let mut chars = name.chars();
        name.starts_with("gpt-")
            || name.starts_with("codex")
            || (chars.next() == Some('o') && chars.next().is_some_and(|c| c.is_ascii_digit()))
    });
    match wanted {
        Some(model) => Some(edit(&["model"], Some(model.into()))),
        None if openai => None,
        None => Some(edit(&["model"], None)),
    }
}

pub fn language(language: &str) -> Edit {
    edit(&["desktop", "localeOverride"], Some(language.into()))
}

/// 登录存在系统凭据库，Nova 看不到有没有登录。
pub fn uses_keyring(doc: &Document) -> bool {
    matches!(
        doc.text(&["cli_auth_credentials_store"]).as_deref(),
        Some("keyring" | "auto")
    )
}

/// 会盖过登录文件的环境变量。
pub fn overrides(machine: &Machine) -> Vec<String> {
    let names = ["CODEX_API_KEY"];
    names
        .iter()
        .filter(|name| machine.env(name).is_some())
        .map(|name| name.to_string())
        .collect()
}

pub fn managed_marker(doc: &Document) -> bool {
    let token = custom(doc)
        .and_then(|name| doc.text(&["model_providers", &name, "experimental_bearer_token"]));
    token.as_deref() == Some("PROXY_MANAGED")
}
