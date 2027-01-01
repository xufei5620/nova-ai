use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
    sync::{Arc, OnceLock, mpsc::Sender},
};

use reqwest::{StatusCode, blocking::Client};
use semver::Version;
use serde_json::Value;
use velopack::{Error, VelopackAsset, VelopackAssetFeed, bundle::Manifest, sources::UpdateSource};

const RELEASES: &str = "https://github.com/xufei5620/nova-ai/releases/download";

/// GitHub Releases 上的更新。
///
/// 版本清单固定放在 `feed` 这个 Release 里，安装包在各自版本的 Release 里。
/// 这样不用调用 GitHub 接口：接口对未登录的请求按 IP 限次，走代理时很容易用完。
pub struct ReleaseSource {
    base: String,
    client: Client,
    min_version: Arc<OnceLock<Version>>,
}

impl ReleaseSource {
    /// 测试更新时可以用 `NOVA_UPDATE_URL` 换成本地服务器。
    pub fn new() -> reqwest::Result<Self> {
        Self::with_base(std::env::var("NOVA_UPDATE_URL").unwrap_or_else(|_| RELEASES.into()))
    }

    fn with_base(base: String) -> reqwest::Result<Self> {
        // 默认的 30 秒超时按每次读取计算，不限制整个下载的时间。
        let client = Client::builder().user_agent("nova-ai").build()?;
        Ok(Self {
            base,
            client,
            min_version: Arc::default(),
        })
    }

    /// 清单里的 `MinVersion`，读过清单之后才有。低于它的版本必须更新。
    pub fn min_version(&self) -> Arc<OnceLock<Version>> {
        self.min_version.clone()
    }
}

fn network(error: reqwest::Error) -> Error {
    Error::Other(error.without_url().to_string())
}

impl UpdateSource for ReleaseSource {
    fn get_release_feed(
        &self,
        channel: &str,
        _: &Manifest,
        _: &str,
    ) -> Result<VelopackAssetFeed, Error> {
        let url = format!("{}/feed/releases.{channel}.json", self.base);
        let response = self.client.get(url).send().map_err(network)?;
        // 这个通道还没有发布过版本。
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(VelopackAssetFeed::default());
        }
        let feed = response
            .error_for_status()
            .and_then(|r| r.bytes())
            .map_err(network)?;
        let feed: Value = serde_json::from_slice(&feed)?;
        if let Some(min) = feed["MinVersion"].as_str() {
            let _ = self.min_version.set(Version::parse(min)?);
        }
        Ok(serde_json::from_value(feed)?)
    }

    /// 大小和校验值由 Velopack 在下载后检查。
    fn download_release_entry(
        &self,
        asset: &VelopackAsset,
        local_file: &Path,
        progress: Option<Sender<i16>>,
    ) -> Result<(), Error> {
        let url = format!("{}/v{}/{}", self.base, asset.Version, asset.FileName);
        let mut response = self
            .client
            .get(url)
            .send()
            .and_then(|r| r.error_for_status())
            .map_err(network)?;
        let mut file = File::create(local_file)?;
        let mut buffer = vec![0; 256 * 1024];
        let (mut done, mut last) = (0, 0);
        loop {
            let size = response.read(&mut buffer)?;
            if size == 0 {
                return Ok(());
            }
            file.write_all(&buffer[..size])?;
            done += size as u64;
            let percent = (done * 100 / asset.Size.max(1)).min(100) as i16;
            if percent > last
                && let Some(progress) = &progress
            {
                last = percent;
                let _ = progress.send(percent);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::mpsc::channel,
        thread,
    };

    use velopack::{VelopackAsset, sources::UpdateSource};

    use super::ReleaseSource;

    /// 按顺序回答请求，返回收到的路径。
    fn serve(answers: Vec<(&'static str, Vec<u8>)>) -> (String, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            answers
                .into_iter()
                .map(|(status, body)| {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut request = [0; 4096];
                    let size = stream.read(&mut request).unwrap();
                    write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .unwrap();
                    stream.write_all(&body).unwrap();
                    let request = String::from_utf8_lossy(&request[..size]).into_owned();
                    request.split(' ').nth(1).unwrap().to_string()
                })
                .collect()
        });
        (base, server)
    }

    #[test]
    fn reads_the_feed_and_downloads_from_the_version_release() {
        let feed = br#"{"Assets":[{"PackageId":"NovaAI","Version":"0.3.0-beta.1","Type":"Full",
            "FileName":"NovaAI-0.3.0-beta.1-beta-full.nupkg","SHA1":"","Size":600000}],
            "MinVersion":"0.2.0"}"#;
        let (base, server) = serve(vec![
            ("200 OK", feed.to_vec()),
            ("200 OK", vec![7; 600_000]),
        ]);
        let source = ReleaseSource::with_base(base).unwrap();
        let feed = source
            .get_release_feed("beta", &Default::default(), "")
            .unwrap();
        assert_eq!(source.min_version().get().unwrap().to_string(), "0.2.0");
        let asset: &VelopackAsset = &feed.Assets[0];
        let file = std::env::temp_dir().join(format!("nova-update-{}", std::process::id()));
        let (sender, receiver) = channel();
        source
            .download_release_entry(asset, &file, Some(sender))
            .unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), vec![7; 600_000]);
        std::fs::remove_file(&file).unwrap();
        assert_eq!(receiver.iter().last(), Some(100));
        assert_eq!(
            server.join().unwrap(),
            [
                "/feed/releases.beta.json",
                "/v0.3.0-beta.1/NovaAI-0.3.0-beta.1-beta-full.nupkg"
            ]
        );
    }

    #[test]
    fn a_channel_without_releases_is_empty_but_errors_are_reported() {
        let (base, server) = serve(vec![("404 Not Found", vec![]), ("502 Bad Gateway", vec![])]);
        let source = ReleaseSource::with_base(base).unwrap();
        let feed = source.get_release_feed("stable", &Default::default(), "");
        assert!(feed.unwrap().Assets.is_empty());
        let feed = source.get_release_feed("stable", &Default::default(), "");
        assert!(feed.is_err());
        server.join().unwrap();
    }
}
