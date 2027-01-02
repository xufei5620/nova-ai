//! 请求走系统代理还是直连，以及连不上时分清是哪一段不通。

use std::{
    sync::{Mutex, PoisonError},
    time::Duration,
};

use hyper_util::client::proxy::matcher::Matcher;
use nova_core::tr;
use reqwest::{Client, Url};
use tokio::{net::TcpStream, time::timeout};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// 两段数据之间的最长等待。思考型模型首字较慢，所以留得宽。
pub const READ_TIMEOUT: Duration = Duration::from_secs(180);
/// 代理大多在本机，用不了多久就知道通不通。
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// 请求失败的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestError {
    pub reason: String,
    /// 问题出在系统代理，改为直连可能有用。
    pub proxy: bool,
}

impl<T: Into<String>> From<T> for RequestError {
    fn from(reason: T) -> Self {
        Self {
            reason: reason.into(),
            proxy: false,
        }
    }
}

/// 到一个接口的路线。
pub struct Route {
    pub client: Client,
    /// 代理的主机和端口。直连时没有。
    proxy: Option<(String, u16)>,
    /// 用户选择了直连。
    direct: bool,
}

/// 代理地址（直连时没有）和两段数据之间的最长等待。
type ClientKey = (Option<String>, Duration);

/// 复用连接。系统代理换了以后要重建，否则中途打开或关掉 VPN，要重启才生效。
static CLIENTS: Mutex<Vec<(ClientKey, Client)>> = Mutex::new(Vec::new());

/// 系统里给这个地址设置的代理：完整地址，以及主机和端口。没有就是直连。
pub fn system_proxy(url: &Url) -> Option<(String, (String, u16))> {
    let found = Matcher::from_system().intercept(&url.as_str().parse().ok()?)?;
    let uri = found.uri().clone();
    let port = uri.port_u16().unwrap_or(match uri.scheme_str() {
        Some("https") => 443,
        Some(scheme) if scheme.starts_with("socks") => 1080,
        _ => 80,
    });
    Some((uri.to_string(), (uri.host()?.to_string(), port)))
}

impl Route {
    pub fn to(url: &Url, direct: bool) -> Result<Self, String> {
        Self::patient(url, direct, READ_TIMEOUT)
    }

    /// 同 [`to`](Self::to)，自己定两段数据之间最多等多久。
    pub fn patient(url: &Url, direct: bool, read_timeout: Duration) -> Result<Self, String> {
        let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        let proxy = match direct || local {
            true => None,
            false => system_proxy(url),
        };
        let (key, proxy) = proxy.unzip();
        let key = (key, read_timeout);
        let mut clients = CLIENTS.lock().unwrap_or_else(PoisonError::into_inner);
        let known = clients.iter().find(|(known, _)| *known == key);
        let client = match known {
            Some((_, client)) => client.clone(),
            None => {
                let builder = Client::builder()
                    .connect_timeout(CONNECT_TIMEOUT)
                    .read_timeout(read_timeout);
                let builder = match &key.0 {
                    Some(_) => builder,
                    None => builder.no_proxy(),
                };
                let client = builder.build().map_err(|e| {
                    format!("{}: {e}", tr("无法初始化网络", "Cannot set up networking"))
                })?;
                // 只留直连的和当前代理的。
                clients.retain(|((proxy, _), _)| proxy.is_none() || *proxy == key.0);
                clients.push((key, client.clone()));
                client
            }
        };
        Ok(Self {
            client,
            proxy,
            direct,
        })
    }

    /// 说明请求为什么没有发出去或中断。
    pub async fn explain(&self, error: reqwest::Error) -> RequestError {
        if !error.is_connect() {
            return if error.is_timeout() {
                tr(
                    "等了太久没有回应，请稍后再试",
                    "The service took too long to answer. Try again later",
                )
            } else {
                tr("网络连接中断", "The network connection was lost")
            }
            .into();
        }
        let Some((host, port)) = &self.proxy else {
            return if self.direct {
                tr(
                    "直连连不上服务。请检查网络，或者在设置里改回跟随系统代理。接口地址是自己填的，也请核对一下",
                    "Cannot reach the service directly. Check your network, or switch back to the system proxy in Settings. If you typed the API address yourself, check it too",
                )
            } else {
                tr(
                    "连不上服务，请检查网络。接口地址是自己填的，也请核对一下",
                    "Cannot reach the service. Check your network. If you typed the API address yourself, check it too",
                )
            }
            .into();
        };
        let probe = timeout(PROBE_TIMEOUT, TcpStream::connect((host.as_str(), *port))).await;
        let reason = if matches!(probe, Ok(Ok(_))) {
            tr(
                "VPN 或代理软件开着，但通过它连不到服务，可能是它的线路不通",
                "Your VPN or proxy is running but cannot reach the service. Its connection may be down",
            )
            .to_string()
        } else {
            format!(
                "{} ({host}:{port})",
                tr(
                    "连不上系统里设置的 VPN 或代理，它可能没有打开",
                    "Cannot reach the VPN or proxy set up on this computer. It may not be running",
                )
            )
        };
        RequestError {
            reason,
            proxy: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{io::Write as _, net::TcpListener, thread};

    use super::*;
    use crate::http::runtime;

    /// 通过指定的本机代理发请求，返回失败的说明。
    fn fail_through(port: u16) -> RequestError {
        let proxy = reqwest::Proxy::all(format!("http://127.0.0.1:{port}")).unwrap();
        let route = Route {
            client: Client::builder().proxy(proxy).build().unwrap(),
            proxy: Some(("127.0.0.1".into(), port)),
            direct: false,
        };
        runtime().block_on(async {
            let error = route.client.get("https://example.com/").send().await;
            route.explain(error.unwrap_err()).await
        })
    }

    #[test]
    fn tells_a_dead_proxy_from_a_blocked_one() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let serve = thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                // 第二次是检查代理通不通，不发内容，对方可能已经断开。
                let _ = stream
                    .unwrap()
                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
            }
        });
        let error = fail_through(port);
        assert!(
            error.proxy && error.reason.contains("线路不通"),
            "{error:?}"
        );
        serve.join().unwrap();

        // 监听已经关闭，相当于 VPN 退出后系统里还留着它的设置。
        let error = fail_through(port);
        assert!(
            error.proxy && error.reason.contains("没有打开"),
            "{error:?}"
        );
    }

    #[test]
    fn says_when_the_service_is_down() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://127.0.0.1:{}/",
            listener.local_addr().unwrap().port()
        );
        drop(listener);
        let route = Route::to(&Url::parse(&url).unwrap(), false).unwrap();
        let error = runtime().block_on(async {
            let error = route.client.get(&url).send().await.unwrap_err();
            route.explain(error).await
        });
        assert!(
            !error.proxy && error.reason.contains("连不上服务"),
            "{error:?}"
        );
    }
}
