use std::time::Duration;

use hyper_util::client::proxy::matcher::Matcher;
use reqwest::{StatusCode, blocking::Client, redirect::Policy};

use crate::{Error, Options};

/// 每次操作新建一个，这样中途开关 VPN 后再试就会用新的代理设置。
///
/// `fixed` 是不跟着跳转去别的地址，用在存储桶上。
pub fn client(options: &Options, fixed: bool) -> Result<Client, Error> {
    let builder = Client::builder()
        .user_agent("nova-ai")
        .redirect(match fixed {
            true => Policy::none(),
            false => Policy::default(),
        })
        .connect_timeout(Duration::from_secs(15));
    let builder = match options.direct {
        true => builder.no_proxy(),
        false => builder,
    };
    builder.build().map_err(network)
}

/// 系统代理的地址。有的官方安装程序不读系统代理，要通过环境变量告诉它。
pub fn system_proxy(options: &Options, url: &str) -> Option<String> {
    if options.direct {
        return None;
    }
    let found = Matcher::from_system().intercept(&url.parse().ok()?)?;
    Some(found.uri().to_string())
}

/// 只说最里面的原因，外面几层是地址和重复的话。
pub fn network(error: reqwest::Error) -> Error {
    let mut reason: &dyn std::error::Error = &error;
    while let Some(source) = reason.source() {
        reason = source;
    }
    Error::Network(reason.to_string())
}

/// 读一小段文字。服务器忙的时候过一会儿再试。
pub fn text(client: &Client, url: &str) -> Result<String, Error> {
    let mut wait = Duration::from_secs(1);
    loop {
        let response = client.get(url).send().map_err(network)?;
        let status = response.status();
        if status == StatusCode::OK {
            return response.text().map_err(network);
        }
        let busy = status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS;
        if !busy || wait > Duration::from_secs(4) {
            return Err(Error::Network(format!("HTTP {}", status.as_u16())));
        }
        std::thread::sleep(wait);
        wait *= 2;
    }
}
