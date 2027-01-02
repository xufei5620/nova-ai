//! 每个工具从哪里下载。所有下载地址都集中在这里。
//!
//! 顺序是存储桶、官网、命令行工具的 npm 国内镜像。不用别人的私人镜像。
//! 存储桶和星芒共用，只读它现有的索引。以后它改成要临时签名地址时，只用改 [`bucket`]。

use nova_core::tr;
use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::Value;

use crate::{Error, Tool, files, net};

const BUCKET: &str = "https://xingmang-downloads-1342302199.cos.ap-shanghai.myqcloud.com";
const CHATGPT: &str = "https://persistent.oaistatic.com/codex-app-prod";
const CLAUDE: &str = "https://claude.ai/api/desktop/win32";
const CLAUDE_CODE: &str = "https://downloads.claude.ai/claude-code-releases";
const GROK: &str = "https://x.ai/cli";
const ANTIGRAVITY: &str =
    "https://antigravity-hub-auto-updater-974169037036.us-central1.run.app/manifest/";
const AGY: &str = "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests";
const DEEPSEEK: &str = "https://download.deepseek.com";
const WORKBUDDY: &str = "https://copilot.tencent.com/v2/update?platform=workbuddy-win32-x64-user";
/// 校验值只信官方的登记处，镜像只用来下载文件。
const NPM: &str = "https://registry.npmjs.org";
const NPM_MIRROR: &str = "https://registry.npmmirror.com";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Bucket,
    Official,
    /// npm 国内镜像。
    Mirror,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Self::Bucket => tr("国内存储桶", "Nova's mirror"),
            Self::Official => tr("官网", "Official site"),
            Self::Mirror => tr("npm 国内镜像", "npm mirror"),
        }
    }
}

/// 小写十六进制。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Digest {
    Sha256(String),
    Sha512(String),
}

impl Digest {
    pub fn text(&self) -> &str {
        match self {
            Self::Sha256(text) | Self::Sha512(text) => text,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub source: Source,
    pub url: String,
    pub version: Option<String>,
    pub size: Option<u64>,
    pub digest: Option<Digest>,
}

/// 这个工具可以从哪些地方下载，按先后顺序。
pub fn order(tool: Tool) -> &'static [Source] {
    use Source::*;
    match tool {
        Tool::ChatGpt | Tool::ClaudeDesktop | Tool::Antigravity | Tool::Agy => &[Bucket, Official],
        Tool::GrokBuild => &[Bucket, Official, Mirror],
        Tool::CodexCli | Tool::ClaudeCode => &[Official, Mirror],
        Tool::DeepSeek | Tool::WorkBuddy => &[Official],
    }
}

/// 官网的下载页，自动安装都不行时让用户自己去。
pub fn website(tool: Tool) -> &'static str {
    match tool {
        Tool::ChatGpt => "https://chatgpt.com/download",
        Tool::CodexCli => "https://github.com/openai/codex",
        Tool::ClaudeDesktop => "https://claude.com/download",
        Tool::ClaudeCode => "https://code.claude.com/docs/en/setup",
        Tool::GrokBuild => "https://x.ai/cli",
        Tool::Antigravity | Tool::Agy => "https://antigravity.google/download",
        Tool::DeepSeek => "https://www.deepseek.com",
        Tool::WorkBuddy => "https://www.workbuddy.cn",
    }
}

fn malformed(what: &str) -> Error {
    Error::Network(format!(
        "{}: {what}",
        tr("返回的内容不对", "unexpected reply")
    ))
}

fn json(client: &Client, url: &str) -> Result<Value, Error> {
    serde_json::from_str(&net::text(client, url)?).map_err(|error| malformed(&error.to_string()))
}

/// 网络被拦时常常返回一个网页，所以版本号要看着像版本号。
fn plausible(version: &str) -> Result<&str, Error> {
    let version = version.trim();
    let good = version.starts_with(|c: char| c.is_ascii_digit())
        && version.len() < 40
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-+".contains(c));
    good.then_some(version).ok_or_else(|| malformed("version"))
}

pub fn find(client: &Client, tool: Tool, source: Source, arm: bool) -> Result<Found, Error> {
    match source {
        Source::Bucket => bucket(client, tool, arm),
        Source::Official => official(client, tool, arm),
        Source::Mirror => npm(client, tool, arm, NPM_MIRROR),
    }
}

/// 存储桶里的文件地址。
pub fn bucket_url(key: &str) -> String {
    format!("{BUCKET}/{key}")
}

/// 公开地址对应的文件路径。
pub fn bucket_key(url: &str) -> Option<&str> {
    url.strip_prefix(BUCKET)?.strip_prefix('/')
}

/// 读星芒现有的索引。
fn bucket(client: &Client, tool: Tool, arm: bool) -> Result<Found, Error> {
    let index = match tool {
        Tool::ChatGpt => "chatgpt/latest.json",
        Tool::ClaudeDesktop => "xingmang/offline/claude/latest.json",
        Tool::GrokBuild => "xingmang/offline/grok/latest.json",
        Tool::Antigravity => "xingmang/offline/antigravity-desktop/windows.json",
        Tool::Agy => "xingmang/offline/antigravity-cli/windows.json",
        _ => return Err(Error::Unsupported),
    };
    in_bucket(&json(client, &bucket_url(index))?, tool, arm)
}

fn in_bucket(index: &Value, tool: Tool, arm: bool) -> Result<Found, Error> {
    #[derive(Deserialize)]
    struct Entry {
        key: String,
        url: String,
        #[serde(alias = "bytes")]
        size: u64,
        sha256: String,
    }
    let platform = if arm { "windows-arm64" } else { "windows-x64" };
    let pick = |list: &Value| {
        let files = list.as_array().into_iter().flatten();
        let mut files = files.filter(|file| file["platformId"] == platform);
        files.next().cloned().unwrap_or_default()
    };
    let (version, file) = match tool {
        Tool::ChatGpt => {
            let platform = &index["platforms"][platform];
            (&platform["packageVersion"], platform["artifact"].clone())
        }
        Tool::GrokBuild => {
            let stable = &index["stable"]["version"];
            let releases = index["releases"].as_array().into_iter().flatten();
            let mut releases = releases.filter(|release| release["version"] == *stable);
            let files = releases.next().map(|release| pick(&release["files"]));
            (stable, files.unwrap_or_default())
        }
        Tool::Agy => {
            let newest = &index["releases"][0];
            (&newest["version"], pick(&newest["files"]))
        }
        _ => {
            let file = pick(&index["files"]);
            let version = file["version"].as_str().map(String::from);
            let entry = serde_json::from_value::<Entry>(file).map_err(|_| malformed("index"))?;
            return checked(version, entry.key, entry.url, entry.size, entry.sha256);
        }
    };
    let version = version.as_str().map(String::from);
    let entry = serde_json::from_value::<Entry>(file).map_err(|_| malformed("index"))?;
    return checked(version, entry.key, entry.url, entry.size, entry.sha256);

    /// 地址必须就是桶里的这个位置，不跟着索引去别的地方。
    fn checked(
        version: Option<String>,
        key: String,
        url: String,
        size: u64,
        sha256: String,
    ) -> Result<Found, Error> {
        let good = url == bucket_url(&key)
            && !key.contains("..")
            && sha256.len() == 64
            && sha256.bytes().all(|byte| byte.is_ascii_hexdigit());
        if !good {
            return Err(malformed("index"));
        }
        Ok(Found {
            source: Source::Bucket,
            url,
            version,
            size: Some(size),
            digest: Some(Digest::Sha256(sha256.to_lowercase())),
        })
    }
}

fn official(client: &Client, tool: Tool, arm: bool) -> Result<Found, Error> {
    let cpu = if arm { "arm64" } else { "x64" };
    let found = |url: String| Found {
        source: Source::Official,
        url,
        version: None,
        size: None,
        digest: None,
    };
    Ok(match tool {
        // 这两个没有公布校验值，靠安装包的系列名和 Windows 核对签名。
        Tool::ChatGpt => found(format!("{CHATGPT}/ChatGPT-{cpu}.msix")),
        Tool::ClaudeDesktop => found(format!("{CLAUDE}/{cpu}/msix/latest/redirect")),
        Tool::ClaudeCode => claude_code(client, CLAUDE_CODE, cpu)?,
        Tool::GrokBuild => {
            let version = net::text(client, &format!("{GROK}/stable"))?;
            let version = plausible(&version)?;
            let cpu = if arm { "aarch64" } else { "x86_64" };
            Found {
                version: Some(version.into()),
                ..found(format!("{GROK}/grok-{version}-windows-{cpu}.exe"))
            }
        }
        Tool::CodexCli => npm(client, tool, arm, NPM)?,
        Tool::Antigravity => {
            let feed = net::text(client, &format!("{ANTIGRAVITY}latest-x64-win.yml"))?;
            let file = from_feed(&feed, ANTIGRAVITY)?;
            match arm {
                // 官方的清单只写了 x64 的校验值，ARM 版靠签名。
                true => Found {
                    url: file.url.replace(
                        "windows-x64/Antigravity-x64.exe",
                        "windows-arm/Antigravity-arm64.exe",
                    ),
                    size: None,
                    digest: None,
                    ..file
                },
                false => file,
            }
        }
        Tool::Agy => {
            let cpu = if arm { "arm64" } else { "amd64" };
            let manifest = json(client, &format!("{AGY}/windows_{cpu}.json"))?;
            let sha512 = manifest["sha512"].as_str();
            Found {
                version: manifest["version"].as_str().map(String::from),
                digest: sha512.map(|text| Digest::Sha512(text.to_lowercase())),
                ..found(https(&manifest["url"])?)
            }
        }
        Tool::DeepSeek => {
            let feeds = format!("{DEEPSEEK}/dsh-desk/feeds/win-x64/");
            // 读不到清单时用官网固定的下载地址，那里没有校验值，靠签名。
            net::text(client, &format!("{feeds}stable.yml"))
                .and_then(|feed| from_feed(&feed, &feeds))
                .unwrap_or_else(|_| found(format!("{DEEPSEEK}/desktop/dsh-latest-windows-x64.exe")))
        }
        Tool::WorkBuddy => {
            let latest = json(client, WORKBUDDY)?;
            let sha256 = latest["sha256hash"].as_str();
            let sha256 = sha256.filter(|text| text.len() == 64);
            Found {
                version: latest["productVersion"].as_str().map(String::from),
                digest: sha256.map(|text| Digest::Sha256(text.to_lowercase())),
                ..found(https(&latest["url"])?)
            }
        }
    })
}

fn https(url: &Value) -> Result<String, Error> {
    let url = url.as_str().filter(|url| url.starts_with("https://"));
    url.map(String::from).ok_or_else(|| malformed("url"))
}

fn claude_code(client: &Client, base: &str, cpu: &str) -> Result<Found, Error> {
    let latest = net::text(client, &format!("{base}/latest"))?;
    let latest = plausible(&latest)?;
    let manifest = json(client, &format!("{base}/{latest}/manifest.json"))?;
    let platform = format!("win32-{cpu}");
    let sha256 = manifest["platforms"][&platform]["checksum"].as_str();
    Ok(Found {
        source: Source::Official,
        url: format!("{base}/{latest}/{platform}/claude.exe"),
        version: Some(latest.into()),
        size: None,
        digest: Some(Digest::Sha256(
            sha256.ok_or_else(|| malformed("checksum"))?.to_lowercase(),
        )),
    })
}

/// electron-builder 的更新清单，只要里面第一个文件。
fn from_feed(feed: &str, base: &str) -> Result<Found, Error> {
    let value = |name: &str| {
        let mut lines = feed
            .lines()
            .map(|line| line.trim().trim_start_matches("- "));
        let value = lines.find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?;
        // 长的值会另起一行写。
        let value = match value.trim() {
            ">-" | ">" | "|-" | "|" => lines.next()?,
            value => value,
        };
        Some(value.trim().trim_matches(['"', '\'']))
    };
    let url = value("url").ok_or_else(|| malformed("url"))?;
    let base = reqwest::Url::parse(base).map_err(|_| malformed("url"))?;
    let url = base.join(url).map_err(|_| malformed("url"))?;
    if url.scheme() != "https" {
        return Err(malformed("url"));
    }
    Ok(Found {
        source: Source::Official,
        url: url.into(),
        version: value("version").map(String::from),
        size: value("size").and_then(|size| size.parse().ok()),
        digest: Some(sha512(value("sha512")).ok_or_else(|| malformed("sha512"))?),
    })
}

fn sha512(base64: Option<&str>) -> Option<Digest> {
    use base64::{Engine as _, prelude::BASE64_STANDARD};
    let bytes = BASE64_STANDARD.decode(base64?).ok()?;
    (bytes.len() == 64).then(|| Digest::Sha512(files::hex(&bytes)))
}

fn npm(client: &Client, tool: Tool, arm: bool, from: &str) -> Result<Found, Error> {
    let cpu = if arm { "arm64" } else { "x64" };
    let latest = |package: &str| {
        let latest = json(client, &format!("{NPM}/{package}/latest"))?;
        let version = latest["version"].as_str().unwrap_or_default();
        plausible(version).map(String::from)
    };
    let (package, version, tag) = match tool {
        Tool::CodexCli => {
            let version = latest("@openai/codex")?;
            let tag = format!("{version}-win32-{cpu}");
            ("@openai/codex".to_string(), version, tag)
        }
        Tool::ClaudeCode => {
            let version = latest("@anthropic-ai/claude-code")?;
            let package = format!("@anthropic-ai/claude-code-win32-{cpu}");
            (package, version.clone(), version)
        }
        Tool::GrokBuild => {
            // 子包自己的 latest 标记是旧的，版本要看外层的包。
            let version = latest("@xai-official/grok")?;
            let package = format!("@xai-official/grok-win32-{cpu}");
            (package, version.clone(), version)
        }
        _ => return Err(Error::Unsupported),
    };
    let meta = json(client, &format!("{NPM}/{package}/{tag}"))?;
    let integrity = meta["dist"]["integrity"].as_str();
    let digest = sha512(integrity.and_then(|text| text.strip_prefix("sha512-")));
    let name = package.rsplit('/').next().unwrap_or_default();
    Ok(Found {
        source: match from {
            NPM => Source::Official,
            _ => Source::Mirror,
        },
        url: format!("{from}/{package}/-/{name}-{tag}.tgz"),
        version: Some(version),
        size: None,
        digest: Some(digest.ok_or_else(|| malformed("integrity"))?),
    })
}

/// `latest` 是不是比 `installed` 新。两边写法可能不一样长，只比都有的部分。
pub fn newer(latest: &str, installed: &str) -> bool {
    let split = |text: &str| {
        let (core, rest) = match text.split_once('-') {
            Some((core, rest)) => (core, Some(rest)),
            None => (text, None),
        };
        let numbers = |text: &str| -> Vec<u64> {
            text.split(|c: char| !c.is_ascii_digit())
                .filter_map(|part| part.parse().ok())
                .collect()
        };
        (numbers(core), rest.map(numbers))
    };
    let ((a, a_rest), (b, b_rest)) = (split(latest), split(installed));
    let length = a.len().min(b.len());
    match a[..length].cmp(&b[..length]) {
        std::cmp::Ordering::Equal => match (a_rest, b_rest) {
            (None, Some(_)) => true,
            (Some(a), Some(b)) => a > b,
            _ => false,
        },
        other => other.is_gt(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::tests::{Page, serve};

    #[test]
    fn reads_the_existing_bucket_indexes() {
        let hash = "ab".repeat(32);
        let file = |key: &str, size: &str| {
            serde_json::json!({
                "platformId": "windows-x64", "version": "20.1.0.0", "key": key,
                "url": format!("{BUCKET}/{key}"), size: 12, "sha256": hash,
            })
        };
        let chatgpt = serde_json::json!({"platforms": {"windows-x64": {
            "packageVersion": "26.1.2.0", "artifact": file("chatgpt/a.msix", "bytes"),
        }}});
        let found = in_bucket(&chatgpt, Tool::ChatGpt, false).unwrap();
        assert_eq!(found.version.as_deref(), Some("26.1.2.0"));
        assert_eq!(found.size, Some(12));
        assert_eq!(found.digest, Some(Digest::Sha256(hash.clone())));
        assert!(in_bucket(&chatgpt, Tool::ChatGpt, true).is_err());

        let claude = serde_json::json!({"files": [file("claude/a.msix", "size")]});
        let found = in_bucket(&claude, Tool::ClaudeDesktop, false).unwrap();
        assert_eq!(found.version.as_deref(), Some("20.1.0.0"));

        let releases = serde_json::json!({"stable": {"version": "1.0.1"}, "releases": [
            {"version": "1.0.2", "files": [file("grok/new.exe", "bytes")]},
            {"version": "1.0.1", "files": [file("grok/stable.exe", "bytes")]},
        ]});
        let found = in_bucket(&releases, Tool::GrokBuild, false).unwrap();
        assert!(found.url.ends_with("grok/stable.exe"));
        let found = in_bucket(&releases, Tool::Agy, false).unwrap();
        assert_eq!(found.version.as_deref(), Some("1.0.2"));

        // 索引被改成指向别处时不跟过去。
        let mut elsewhere = claude;
        elsewhere["files"][0]["url"] = "https://example.com/claude/a.msix".into();
        assert!(in_bucket(&elsewhere, Tool::ClaudeDesktop, false).is_err());
    }

    #[test]
    fn reads_update_feeds() {
        let feed = format!(
            "version: 0.4.0\nfiles:\n  - url: ../../bin/win-x64/stable/a-0.4.0.exe\n    sha512: {}\n    size: 289\npath: a.exe\nsha512: other\n",
            "A".repeat(86) + "=="
        );
        let base = format!("{DEEPSEEK}/dsh-desk/feeds/win-x64/");
        let found = from_feed(&feed, &base).unwrap();
        assert_eq!(
            found.url,
            "https://download.deepseek.com/dsh-desk/bin/win-x64/stable/a-0.4.0.exe"
        );
        assert_eq!(found.version.as_deref(), Some("0.4.0"));
        assert_eq!(found.size, Some(289));
        assert_eq!(found.digest, Some(Digest::Sha512("0".repeat(128))));
        let long = feed
            .replace(": ../", ": >-\n      ../")
            .replace("sha512: A", "sha512: >-\n      A");
        assert_eq!(from_feed(&long, &base).unwrap(), found);
        assert!(from_feed("<html>blocked</html>", &base).is_err());
    }

    #[test]
    fn reads_the_claude_code_release() {
        let page = |body: &str| Page {
            body: body.into(),
            ..Page::default()
        };
        let client = Client::builder().no_proxy().build().unwrap();
        let manifest = r#"{"platforms":{"win32-x64":{"checksum":"ABC"}}}"#;
        let (base, _) = serve(vec![
            ("/latest", page("2.1.0\n")),
            ("/2.1.0/manifest.json", page(manifest)),
        ]);
        let found = claude_code(&client, &base, "x64").unwrap();
        assert_eq!(found.url, format!("{base}/2.1.0/win32-x64/claude.exe"));
        assert_eq!(found.digest, Some(Digest::Sha256("abc".into())));
        let (blocked, _) = serve(vec![("/latest", page("<html>blocked</html>"))]);
        assert!(claude_code(&client, &blocked, "x64").is_err());
    }

    #[test]
    fn compares_versions() {
        assert!(newer("1.0.122", "1.0.54"));
        assert!(!newer("1.0.54", "1.0.122"));
        assert!(!newer("5.13.2", "5.13.2.46730741"));
        assert!(newer("0.4.0", "0.4.0-rc.2"));
        assert!(!newer("0.4.0-rc.2", "0.4.0"));
        assert!(newer("0.4.0-rc.10", "0.4.0-rc.2"));
    }

    /// 真的去各处查一遍最新版，手动运行。
    #[test]
    #[ignore]
    fn finds_every_tool() {
        let client = Client::new();
        for tool in Tool::ALL {
            for source in order(tool) {
                println!(
                    "{tool:?} {source:?} {:?}",
                    find(&client, tool, *source, false)
                );
            }
        }
    }
}
