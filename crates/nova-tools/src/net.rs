use std::{
    fs::{self, File},
    io::{Read as _, Write as _},
    path::Path,
    time::Duration,
};

use hyper_util::client::proxy::matcher::Matcher;
use reqwest::blocking::{Client, Response};
use sha2::{Digest as _, Sha256};

use crate::{Error, Options, Progress, files};

/// 每次操作新建一个，这样中途开关 VPN 后再试就会用新的代理设置。
pub fn client(options: &Options) -> Result<Client, Error> {
    let builder = Client::builder()
        .user_agent("nova-ai")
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

fn network(error: reqwest::Error) -> Error {
    Error::Network(error.to_string())
}

fn get(client: &Client, url: &str) -> Result<Response, Error> {
    let response = client.get(url).send().map_err(network)?;
    response.error_for_status().map_err(network)
}

pub fn text(client: &Client, url: &str) -> Result<String, Error> {
    get(client, url)?.text().map_err(network)
}

/// 下载到文件，返回 SHA-256。没下完的会删掉。
pub fn download(
    client: &Client,
    url: &str,
    path: &Path,
    options: &Options,
) -> Result<String, Error> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let result = fetch(client, url, path, options);
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

fn fetch(client: &Client, url: &str, path: &Path, options: &Options) -> Result<String, Error> {
    let mut response = get(client, url)?;
    let total = response.content_length();
    let mut file = File::create(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 16];
    let (mut done, mut shown) = (0, 0);
    loop {
        options.cancel.check()?;
        let size = response
            .read(&mut buffer)
            .map_err(|error| Error::Network(error.to_string()))?;
        if size == 0 {
            break;
        }
        file.write_all(&buffer[..size])?;
        hasher.update(&buffer[..size]);
        done += size as u64;
        // 每兆报告一次就够了。
        if done - shown >= 1 << 20 {
            shown = done;
            (options.progress)(Progress::Downloading { done, total });
        }
    }
    if total.is_some_and(|total| total != done) {
        return Err(Error::Network("incomplete download".into()));
    }
    file.sync_all()?;
    Ok(files::hex(&hasher.finalize()))
}
