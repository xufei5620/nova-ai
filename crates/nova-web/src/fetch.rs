//! 打开一个网址，拿到内容。只去公开的网站，到不了用户电脑里和家里路由器上的页面。

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use nova_core::tr;
use nova_providers::system_proxy;
use reqwest::{
    Client, StatusCode, Url,
    dns::{Addrs, Name, Resolve, Resolving},
    header::{ACCEPT, ACCEPT_LANGUAGE, CONTENT_TYPE, LOCATION},
    redirect::Policy,
};
use tokio::time::timeout;

/// 打开一个网页最多等这么久，包括跳转。
const LIMIT: Duration = Duration::from_secs(25);
/// 走代理时先查一下域名，最多等这么久。
const LOOKUP: Duration = Duration::from_secs(2);
/// 再大的多半不是文章。
const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_REDIRECTS: usize = 6;
/// 不少网站不理没写浏览器名字的请求。
const AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (compatible; Nova)";

pub(crate) struct Fetched {
    /// 跳转以后的地址。
    pub url: Url,
    pub kind: String,
    pub body: Vec<u8>,
}

/// 只有公开的网站能去。`10.0.0.1`、`localhost`、`nas.local` 之类是用户自己的设备。
pub(crate) fn is_public(url: &Url) -> bool {
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() {
        return false;
    }
    let host = url.host_str().unwrap_or_default();
    let literal = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = literal.parse::<IpAddr>() {
        return is_public_ip(ip);
    }
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let inside = [
        ".localhost",
        ".local",
        ".lan",
        ".internal",
        ".home",
        ".corp",
    ];
    host.contains('.') && !inside.iter().any(|end| host.ends_with(end))
}

fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_multicast()
                || ip.is_documentation()
                || a == 0
                || a >= 240
                || (a == 100 && (64..128).contains(&b))
                || (a, b, c) == (192, 0, 0))
        }
        IpAddr::V6(ip) => {
            let parts = ip.segments();
            // 有几种写法里面包着 IPv4 地址，按里面的算。
            let inner = match parts {
                [0, 0, 0, 0, 0, 0xffff | 0, high, low]
                | [0x64, 0xff9b, 0, 0, 0, 0, high, low]
                | [0x2002, high, low, ..] => Some((high, low)),
                _ => None,
            };
            if let Some((high, low)) = inner {
                let ip = Ipv4Addr::from((u32::from(high) << 16) | u32::from(low));
                return is_public_ip(ip.into());
            }
            // 公开的地址都以 2 或 3 开头。
            parts[0] & 0xe000 == 0x2000 && !(parts[0] == 0x2001 && parts[1] == 0xdb8)
        }
    }
}

/// 直连时自己查域名，把指向内网的结果去掉。域名可以随便指到 `192.168.1.1`，只看名字拦不住。
///
/// 有些 VPN 软件会让所有域名都指到 `198.18.x.x`，这个不能拦。
struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let found: Vec<SocketAddr> = found.filter(|addr| is_public_ip(addr.ip())).collect();
            if found.is_empty() {
                return Err("not a public address".into());
            }
            Ok(Box::new(found.into_iter()) as Addrs)
        })
    }
}

/// 走代理时由代理去查域名，代理又常常就在这台电脑上，所以指向内网的域名它也能打开。
/// 先自己查一遍：查到内网就不去；查不到很正常（所以才用代理），照常交给代理。
async fn leads_inside(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return true;
    };
    let port = url.port_or_known_default().unwrap_or(443);
    let found = timeout(LOOKUP, tokio::net::lookup_host((host, port))).await;
    let Ok(Ok(mut found)) = found else {
        return false;
    };
    found.any(|addr| !is_public_ip(addr.ip()))
}

fn client(url: &Url, local: bool) -> Result<Client, String> {
    let builder = Client::builder()
        .user_agent(AGENT)
        .connect_timeout(Duration::from_secs(10))
        // 每次跳转都要先看去哪里，所以自己跳。
        .redirect(Policy::none());
    // 走代理时由代理去查域名，这里查不到，查了也不准。
    let builder = match (local, system_proxy(url)) {
        (false, Some(_)) => builder,
        (false, None) => builder.no_proxy().dns_resolver(Arc::new(PublicOnly)),
        (true, _) => builder.no_proxy(),
    };
    builder
        .build()
        .map_err(|e| format!("{}: {e}", tr("无法初始化网络", "Cannot set up networking")))
}

/// 打开 `url`。`local` 只在测试里用，允许访问本机。
pub(crate) async fn fetch(url: Url, local: bool) -> Result<Fetched, String> {
    timeout(LIMIT, follow(url, local))
        .await
        .unwrap_or_else(|_| Err("it took too long to answer".into()))
}

async fn follow(mut url: Url, local: bool) -> Result<Fetched, String> {
    for _ in 0..=MAX_REDIRECTS {
        if !local && !is_public(&url) {
            return Err("only public websites can be opened".into());
        }
        if !local && system_proxy(&url).is_some() && leads_inside(&url).await {
            return Err("only public websites can be opened".into());
        }
        let request = client(&url, local)?
            .get(url.clone())
            .header(
                ACCEPT,
                "text/html,application/xhtml+xml,application/rss+xml,application/atom+xml,*/*;q=0.8",
            )
            .header(ACCEPT_LANGUAGE, tr("zh-CN,zh;q=0.9,en;q=0.7", "en,*;q=0.7"));
        let mut response = request.send().await.map_err(|error| {
            match (error.is_connect(), error.is_timeout()) {
                (_, true) => "it took too long to answer",
                (true, _) => "the site could not be reached",
                _ => "the connection was lost",
            }
            .to_string()
        })?;
        let status = response.status();
        if status.is_redirection() {
            let to = response.headers().get(LOCATION);
            let to = to.and_then(|to| url.join(to.to_str().ok()?).ok());
            url = to.ok_or("the page moved but did not say where")?;
            continue;
        }
        if !status.is_success() {
            return Err(match status {
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::PAYMENT_REQUIRED => {
                    format!(
                        "the site does not let programs or visitors without an account read it ({status})"
                    )
                }
                StatusCode::NOT_FOUND | StatusCode::GONE => "the page does not exist".into(),
                _ => format!("the site answered {status}"),
            });
        }
        let kind = response.headers().get(CONTENT_TYPE);
        let kind = kind.and_then(|kind| kind.to_str().ok()).unwrap_or_default();
        let kind = kind.to_ascii_lowercase();
        let mut body = Vec::new();
        let lost = |_| "the connection was lost";
        while let Some(chunk) = response.chunk().await.map_err(lost)? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_BYTES {
                body.truncate(MAX_BYTES);
                break;
            }
        }
        return Ok(Fetched { url, kind, body });
    }
    Err("the page keeps redirecting".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stays_away_from_private_places() {
        for (url, public) in [
            ("https://example.com/a", true),
            ("https://8.8.8.8/", true),
            ("http://198.18.0.5/", true),
            ("http://[2606:4700::1111]/", true),
            ("file:///c:/secret.txt", false),
            ("https://me:pass@example.com/", false),
            ("http://localhost:8080/", false),
            ("http://router/", false),
            ("http://nas.local/", false),
            ("http://127.0.0.1/", false),
            // 换种写法也是 127.0.0.1。
            ("http://2130706433/", false),
            ("http://192.168.1.1/", false),
            ("http://169.254.169.254/latest", false),
            ("http://100.64.0.1/", false),
            ("http://[::1]/", false),
            ("http://[::ffff:10.0.0.1]/", false),
            ("http://[fe80::1]/", false),
            ("http://[fd00::1]/", false),
        ] {
            assert_eq!(is_public(&Url::parse(url).unwrap()), public, "{url}");
        }
    }

    /// 域名看着正常，但指向本机。
    #[test]
    fn names_that_point_inside_do_not_resolve() {
        let found =
            nova_providers::runtime().block_on(PublicOnly.resolve("localhost".parse().unwrap()));
        assert!(found.is_err());
        // 走代理时也一样；查不到的交给代理。
        for (url, inside) in [
            ("http://localhost/", true),
            ("http://nothing.invalid/", false),
        ] {
            let url = Url::parse(url).unwrap();
            let found = nova_providers::runtime().block_on(leads_inside(&url));
            assert_eq!(found, inside, "{url}");
        }
    }
}
