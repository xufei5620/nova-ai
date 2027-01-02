//! 让 bot 上网：搜索，以及读网页和订阅源。没有界面。
//!
//! 模型只能打开用户给的网址，和搜到、读到的链接。不能自己拼一个：
//! 网页和邮件里可能藏着话，骗它把看到的内容写进网址里带出去。

mod fetch;
mod page;

use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, MutexGuard, PoisonError},
};

use futures_util::future::join_all;
use reqwest::Url;

use fetch::{fetch, is_public};
use page::{Item, clip, feed, list, read};

/// 一次搜索最多给模型这么多条。
const MAX_RESULTS: usize = 25;
/// 一页一次给模型这么多字，再长的分几次看。
const PART: usize = 16_000;
const MAX_QUERY: usize = 200;
/// 一条回复里最多上这么多次网。
const MAX_VISITS: usize = 40;

/// 去哪里搜。都是公开的订阅格式，不需要密钥。
#[derive(Debug, Clone)]
pub struct Sites {
    /// 新闻搜索。`{q}` 是要搜的词，`{days}` 是最近几天，`{market}` 是地区。
    pub news: Vec<String>,
    /// 网页搜索。
    pub pages: Vec<String>,
    /// 允许访问本机，只在测试里用。
    pub local: bool,
}

impl Default for Sites {
    fn default() -> Self {
        Self {
            news: vec![
                "https://www.bing.com/news/search?q={q}&qft=interval%3d%22{span}%22&format=rss&mkt={market}".into(),
                "https://news.google.com/rss/search?q={q}+when:{days}d&{edition}".into(),
            ],
            pages: vec!["https://www.bing.com/search?q={q}&format=rss&mkt={market}".into()],
            local: false,
        }
    }
}

/// 一条回复期间的上网。几个 bot 共用，一个搜到的另一个也能打开。
pub struct Web {
    sites: Sites,
    /// 用户写过的话（小写），里面出现的网址可以打开。
    said: String,
    seen: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    /// 搜到的，以及之前的回复里列出过的。
    found: HashSet<String>,
    /// 网页和订阅源里的链接。
    linked: HashSet<String>,
    /// 看过邮件这类私人内容。
    private: bool,
    /// 打开过的长网页，接着看后面时不用再下载。
    pages: HashMap<String, (String, Vec<char>)>,
    visits: usize,
}

impl Web {
    pub fn new(sites: Sites, said: String) -> Self {
        Self {
            sites,
            said: said.to_lowercase(),
            seen: Mutex::default(),
        }
    }

    fn visit(&self) -> Result<(), String> {
        let mut seen = self.seen();
        seen.visits += 1;
        match seen.visits > MAX_VISITS {
            true => {
                Err("no more lookups are possible in this reply. Finish with what you have".into())
            }
            false => Ok(()),
        }
    }

    /// 之前的回复里列出过的网址，可以接着打开。
    pub fn remember(&self, urls: impl IntoIterator<Item = String>) {
        self.seen().found.extend(keys(urls));
    }

    /// 从现在起不再跟着网页上的链接走。网页可以放一千个链接，点哪一个就等于把看到的私人内容
    /// 说出去几个字。
    pub fn keep_private(&self) {
        self.seen().private = true;
    }

    pub fn is_private(&self) -> bool {
        self.seen().private
    }

    /// `text` 里的网址，哪些是真的搜到或读到过的。别的可能是模型拼出来的。
    pub fn cited(&self, text: &str) -> Vec<String> {
        let text = text.to_lowercase();
        let seen = self.seen();
        let known = seen.found.union(&seen.linked);
        let mut cited: Vec<_> = known
            .filter(|known| Url::parse(known).is_ok_and(|url| mentions(&text, &bare(&url))))
            .cloned()
            .collect();
        cited.sort();
        cited
    }

    /// 能不能打开：用户写过，是这个 bot 的固定网站，或者刚才搜到、读到过。
    fn allowed(&self, url: &Url, sources: &[String]) -> bool {
        let key = key(url);
        let bare = bare(url);
        let seen = self.seen();
        seen.found.contains(&key)
            || (!seen.private && seen.linked.contains(&key))
            // 下载过的接着看后面，不会再去网站。
            || seen.pages.contains_key(&key)
            || sources
                .iter()
                .filter_map(|source| address(source))
                .any(|source| self::key(&source) == key)
            || mentions(&self.said, &bare)
    }

    pub async fn search_news(&self, query: &str, days: u32) -> String {
        let days = days.clamp(1, 30);
        self.search(query, days, &self.sites.news).await
    }

    pub async fn search_pages(&self, query: &str) -> String {
        self.search(query, 30, &self.sites.pages).await
    }

    async fn search(&self, query: &str, days: u32, sites: &[String]) -> String {
        let query = clip(query.trim(), MAX_QUERY);
        if query.is_empty() {
            return "Error: say what to search for.".into();
        }
        if let Err(reason) = self.visit() {
            return format!("Error: {reason}.");
        }
        let results = join_all(sites.iter().map(|site| async {
            let url = search_url(site, &query, days);
            let url = Url::parse(&url).map_err(|e| e.to_string())?;
            let page = fetch(url, self.sites.local).await?;
            feed(&page.body).ok_or_else(|| "it gave no list of results".to_string())
        }))
        .await;
        if let Some(Err(reason)) = results.iter().find(|_| results.iter().all(Result::is_err)) {
            return format!(
                "Error: searching is not possible right now ({reason}). Tell the user that the \
                 search site cannot be reached; a VPN or network problem is the usual cause."
            );
        }
        let mut items: Vec<Item> = Vec::new();
        for mut item in results.into_iter().flatten().flatten() {
            item.url = direct(&item.url);
            let known = |other: &Item| other.url == item.url || other.title == item.title;
            if !items.iter().any(known) {
                items.push(item);
            }
        }
        items.truncate(MAX_RESULTS);
        self.remember(items.iter().map(|item| item.url.clone()));
        list(&items)
    }

    /// 打开网页、订阅源或网上的 PDF。`sources` 是这个 bot 的固定网站，`part` 从 1 开始。
    pub async fn open(&self, url: &str, part: usize, sources: &[String]) -> String {
        let Some(url) = address(url) else {
            return "Error: that is not a web address.".into();
        };
        if !self.sites.local && !is_public(&url) {
            return "Error: only public websites can be opened.".into();
        }
        if !self.allowed(&url, sources) {
            return "Error: only addresses given by the user, or found by searching or on a page \
                    you opened, can be opened. Copy them exactly, or search first."
                .into();
        }
        let key = key(&url);
        let known = self.seen().pages.get(&key).cloned();
        let (at, text) = match known {
            Some(page) => page,
            None => match self.load(url).await {
                Ok(page) => {
                    self.seen().pages.insert(key, page.clone());
                    page
                }
                Err(reason) => return format!("Error: {reason}."),
            },
        };
        let parts = text.len().div_ceil(PART).max(1);
        let part = part.clamp(1, parts);
        let shown: String = text.iter().skip((part - 1) * PART).take(PART).collect();
        match parts {
            1 => format!("{at}\n\n{shown}"),
            _ => format!("{at} (part {part} of {parts})\n\n{shown}"),
        }
    }

    async fn load(&self, url: Url) -> Result<(String, Vec<char>), String> {
        self.visit()?;
        let page = fetch(url, self.sites.local).await?;
        let at = page.url.to_string();
        // 解析大网页要一会儿，不占着网络线程。
        let read = tokio::task::spawn_blocking(move || read(&page)).await;
        let read = read.unwrap_or_else(|_| Err("the page could not be read".into()))?;
        self.seen().linked.extend(keys(read.links));
        Ok((at, read.text.chars().collect()))
    }

    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// 用户写网址时常常省掉 `https://`。
fn address(text: &str) -> Option<Url> {
    let text = text.trim();
    match text.contains("://") {
        true => Url::parse(text).ok(),
        false => Url::parse(&format!("https://{text}")).ok(),
    }
}

fn keys(urls: impl IntoIterator<Item = String>) -> impl Iterator<Item = String> {
    let urls = urls.into_iter().filter_map(|url| Url::parse(&url).ok());
    urls.map(|url| key(&url))
}

/// 比较两个网址是不是同一个。
fn key(url: &Url) -> String {
    let mut url = url.clone();
    url.set_fragment(None);
    url.to_string()
}

fn bare(url: &Url) -> String {
    let key = key(url).to_lowercase();
    let key = key.split_once("://").map_or(key.as_str(), |(_, rest)| rest);
    let key = key.strip_prefix("www.").unwrap_or(key);
    key.trim_end_matches('/').to_string()
}

/// 用户的话里有没有这个网址。前后不能还连着别的字母，否则 `a.com` 会算进 `aa.com`。
fn mentions(said: &str, bare: &str) -> bool {
    !bare.is_empty()
        && said.match_indices(bare).any(|(at, _)| {
            let word = |c: char| c.is_ascii_alphanumeric() || c == '-';
            let before = said[..at].chars().next_back();
            let www = said[..at].ends_with("www.");
            let after = said[at + bare.len()..].chars().next();
            (www || !before.is_some_and(|c| word(c) || c == '.')) && !after.is_some_and(word)
        })
}

fn search_url(site: &str, query: &str, days: u32) -> String {
    // 有汉字就搜中文的，否则搜英文的。
    let chinese = query
        .chars()
        .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));
    let mut encoded = Url::parse("https://q.invalid/").expect("固定的网址");
    encoded.query_pairs_mut().append_pair("q", query);
    let encoded = encoded.query().unwrap_or_default().trim_start_matches("q=");
    // 必应只分一天、一周和一个月。
    let span = match days {
        0..=1 => "7",
        2..=7 => "8",
        _ => "9",
    };
    site.replace("{market}", if chinese { "zh-CN" } else { "en-US" })
        .replace(
            "{edition}",
            match chinese {
                true => "hl=zh-CN&gl=CN&ceid=CN:zh-Hans",
                false => "hl=en-US&gl=US&ceid=US:en",
            },
        )
        .replace("{span}", span)
        .replace("{days}", &days.to_string())
        .replace("{q}", encoded)
}

/// 必应的新闻链接先经过它自己的统计页，真正的地址写在里面。
fn direct(url: &str) -> String {
    let inner = Url::parse(url).ok().and_then(|url| {
        let bing = url.host_str()?.ends_with("bing.com") && url.path().ends_with("apiclick.aspx");
        let (_, to) = url.query_pairs().find(|(name, _)| bing && name == "url")?;
        Some(to.into_owned())
    });
    inner.unwrap_or_else(|| url.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_only_what_was_given_or_found() {
        let said = "看看 36kr.com，还有 https://www.example.com/News/1?a=b。别的不用";
        let web = Web::new(Sites::default(), said.into());
        web.remember(["https://found.example/x#part".into()]);
        let sources = ["blog.example/feed".to_string()];
        for (url, allowed) in [
            ("https://36kr.com", true),
            ("https://www.36kr.com/", true),
            ("http://example.com/News/1?a=b", true),
            ("https://found.example/x", true),
            ("https://blog.example/feed", true),
            // 加了东西的、像而不是的，都不行。
            ("https://36kr.com/?secret=1", false),
            ("https://6kr.com", false),
            ("https://found.example/x?mail=hello", false),
            ("https://blog.example/", false),
            ("https://evil.example/", false),
        ] {
            let url = address(url).unwrap();
            assert_eq!(web.allowed(&url, &sources), allowed, "{url}");
        }
    }

    #[test]
    fn builds_search_addresses() {
        let url = search_url(&Sites::default().news[0], "留学 签证&费用", 7);
        assert!(
            url.contains("q=%E7%95%99%E5%AD%A6+%E7%AD%BE%E8%AF%81%26"),
            "{url}"
        );
        assert!(
            url.contains("%22%38%22") || url.contains("%228%22"),
            "{url}"
        );
        assert!(url.contains("zh-CN"));
        assert_eq!(
            direct("http://www.bing.com/news/apiclick.aspx?ref=x&url=https%3a%2f%2fa.com%2f1&c=2"),
            "https://a.com/1"
        );
        assert_eq!(
            direct("https://a.com/?url=https://b.com"),
            "https://a.com/?url=https://b.com"
        );
    }
}
