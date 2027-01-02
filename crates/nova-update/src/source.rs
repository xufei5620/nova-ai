use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
    sync::{Arc, OnceLock, mpsc::Sender},
    time::Duration,
};

use base64::{Engine as _, prelude::BASE64_STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use reqwest::{StatusCode, blocking::Client};
use semver::Version;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use velopack::{Error, VelopackAsset, VelopackAssetFeed, bundle::Manifest, sources::UpdateSource};

const RELEASES: &str = "https://github.com/xufei5620/nova-ai/releases/download";
/// 发布时写进程序的镜像地址，用空格分开，排在前面的先试。
const MIRRORS: Option<&str> = option_env!("NOVA_UPDATE_MIRRORS");
/// 核对镜像清单签名的 Ed25519 公钥，Base64 格式。没有它就不用镜像。
const PUBLIC_KEY: Option<&str> = option_env!("NOVA_UPDATE_PUBLIC_KEY");

struct Site {
    base: String,
    /// 镜像的上传密钥泄露时，别人能同时换掉清单和安装包，所以镜像的清单必须有签名。
    key: Option<VerifyingKey>,
}

/// 依次从镜像和 GitHub Releases 取更新，一处不行就换下一处，文件的放法都一样。
///
/// 版本清单固定放在 `feed` 里，安装包在各自版本的文件夹（GitHub 上是 Release）里。
/// 这样不用调用 GitHub 接口：接口对未登录的请求按 IP 限次，走代理时很容易用完。
pub struct ReleaseSource {
    sites: Vec<Site>,
    client: Client,
    min_version: Arc<OnceLock<Version>>,
}

impl ReleaseSource {
    /// 测试更新时可以用 `NOVA_UPDATE_URL` 换成本地服务器。
    pub fn new() -> reqwest::Result<Self> {
        let sites = match std::env::var("NOVA_UPDATE_URL") {
            Ok(base) => vec![Site { base, key: None }],
            Err(_) => sites(MIRRORS.unwrap_or_default(), PUBLIC_KEY.and_then(public_key)),
        };
        Self::with_sites(sites)
    }

    fn with_sites(sites: Vec<Site>) -> reqwest::Result<Self> {
        // 默认的 30 秒超时按每次读取计算，不限制整个下载的时间。
        let client = Client::builder()
            .user_agent("nova-ai")
            .connect_timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            sites,
            client,
            min_version: Arc::default(),
        })
    }

    /// 清单里的 `MinVersion`，读过清单之后才有。低于它的版本必须更新。
    pub fn min_version(&self) -> Arc<OnceLock<Version>> {
        self.min_version.clone()
    }

    /// 没有这个文件时返回 `None`。
    fn get(&self, url: String) -> Result<Option<Vec<u8>>, Error> {
        let response = self.client.get(url).send().map_err(network)?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let body = response
            .error_for_status()
            .and_then(|r| r.bytes())
            .map_err(network)?;
        Ok(Some(body.into()))
    }

    fn feed(
        &self,
        site: &Site,
        channel: &str,
    ) -> Result<Option<(VelopackAssetFeed, Option<Version>)>, Error> {
        let url = format!("{}/feed/releases.{channel}.json", site.base);
        let Some(feed) = self.get(url.clone())? else {
            return Ok(None);
        };
        if let Some(key) = &site.key {
            let signature = self.get(format!("{url}.sig"))?.unwrap_or_default();
            if !signed(key, channel, &feed, &signature) {
                return Err(Error::Other("update feed signature mismatch".into()));
            }
        }
        let feed: Value = serde_json::from_slice(&feed)?;
        let min = feed["MinVersion"]
            .as_str()
            .map(Version::parse)
            .transpose()?;
        Ok(Some((serde_json::from_value(feed)?, min)))
    }

    fn download(
        &self,
        site: &Site,
        asset: &VelopackAsset,
        local_file: &Path,
        progress: Option<&Sender<i16>>,
    ) -> Result<(), Error> {
        let url = format!("{}/v{}/{}", site.base, asset.Version, asset.FileName);
        let mut response = self
            .client
            .get(url)
            .send()
            .and_then(|r| r.error_for_status())
            .map_err(network)?;
        let mut file = File::create(local_file)?;
        let mut hash = Sha256::new();
        let mut buffer = vec![0; 256 * 1024];
        let (mut done, mut last) = (0, 0);
        loop {
            let size = response.read(&mut buffer)?;
            if size == 0 {
                break;
            }
            file.write_all(&buffer[..size])?;
            hash.update(&buffer[..size]);
            done += size as u64;
            let percent = (done * 100 / asset.Size.max(1)).min(100) as i16;
            if percent > last
                && let Some(progress) = progress
            {
                last = percent;
                let _ = progress.send(percent);
            }
        }
        // Velopack 之后还会检查，但那时已经不能换地方重下了。
        let hash: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if asset.SHA256.is_empty() && site.key.is_none() || asset.SHA256.eq_ignore_ascii_case(&hash)
        {
            Ok(())
        } else {
            Err(Error::Other("update package checksum mismatch".into()))
        }
    }
}

fn sites(mirrors: &str, key: Option<VerifyingKey>) -> Vec<Site> {
    let mirrors = key.into_iter().flat_map(|key| {
        mirrors.split_whitespace().map(move |base| Site {
            base: base.trim_end_matches('/').into(),
            key: Some(key),
        })
    });
    let github = Site {
        base: RELEASES.into(),
        key: None,
    };
    mirrors.chain([github]).collect()
}

fn public_key(text: &str) -> Option<VerifyingKey> {
    let bytes = BASE64_STANDARD.decode(text.trim()).ok()?;
    VerifyingKey::from_bytes(&bytes.try_into().ok()?).ok()
}

/// 签的是通道名、换行和清单原文。带上通道名，测试版的清单就不能冒充正式版的。
fn signed(key: &VerifyingKey, channel: &str, feed: &[u8], signature: &[u8]) -> bool {
    BASE64_STANDARD
        .decode(signature.trim_ascii())
        .ok()
        .and_then(|bytes| Signature::from_slice(&bytes).ok())
        .is_some_and(|signature| {
            let message = [channel.as_bytes(), b"\n", feed].concat();
            key.verify_strict(&message, &signature).is_ok()
        })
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
        let mut result = Ok(VelopackAssetFeed::default());
        for site in &self.sites {
            match self.feed(site, channel) {
                Ok(Some((feed, min))) => {
                    if let Some(min) = min {
                        let _ = self.min_version.set(min);
                    }
                    return Ok(feed);
                }
                // 这个通道还没有发布过版本，或者还没传到这个镜像。
                Ok(None) => result = Ok(VelopackAssetFeed::default()),
                Err(error) => result = Err(error),
            }
        }
        result
    }

    fn download_release_entry(
        &self,
        asset: &VelopackAsset,
        local_file: &Path,
        progress: Option<Sender<i16>>,
    ) -> Result<(), Error> {
        let mut result = Err(Error::Other("no update source".into()));
        for site in &self.sites {
            result = self.download(site, asset, local_file, progress.as_ref());
            if result.is_ok() {
                break;
            }
        }
        result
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

    use base64::{Engine as _, prelude::BASE64_STANDARD};
    use ed25519_dalek::{Signer as _, SigningKey};
    use velopack::{VelopackAsset, sources::UpdateSource};

    use super::{RELEASES, ReleaseSource, Site, public_key, signed, sites};

    fn github(base: String) -> Site {
        Site { base, key: None }
    }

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
        let source = ReleaseSource::with_sites(vec![github(base)]).unwrap();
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
        let source = ReleaseSource::with_sites(vec![github(base)]).unwrap();
        let feed = source.get_release_feed("stable", &Default::default(), "");
        assert!(feed.unwrap().Assets.is_empty());
        let feed = source.get_release_feed("stable", &Default::default(), "");
        assert!(feed.is_err());
        server.join().unwrap();
    }

    #[test]
    fn a_mirror_with_a_bad_signature_or_package_is_skipped() {
        let key = SigningKey::from_bytes(&[3; 32]);
        let feed = br#"{"Assets":[{"PackageId":"NovaAI","Version":"0.4.0","Type":"Full",
            "FileName":"full.nupkg","SHA1":"","Size":3,
            "SHA256":"039058C6F2C0CB492C533B0A4D14EF77CC0F78ABCCCED5287D84A1A2011CFB81"}]}"#;
        let sign = |channel: &str| {
            let message = [channel.as_bytes(), b"\n", feed].concat();
            BASE64_STANDARD
                .encode(key.sign(&message).to_bytes())
                .into_bytes()
        };
        // 第一个镜像拿测试版的签名冒充正式版，安装包也被换过。
        let (bad, bad_server) = serve(vec![
            ("200 OK", feed.to_vec()),
            ("200 OK", sign("beta")),
            ("200 OK", vec![9; 3]),
        ]);
        let (good, good_server) = serve(vec![
            ("200 OK", feed.to_vec()),
            ("200 OK", sign("stable")),
            ("200 OK", vec![1, 2, 3]),
        ]);
        let mirror = |base| Site {
            base,
            key: Some(key.verifying_key()),
        };
        let source = ReleaseSource::with_sites(vec![mirror(bad), mirror(good)]).unwrap();
        let feed = source
            .get_release_feed("stable", &Default::default(), "")
            .unwrap();
        let file = std::env::temp_dir().join(format!("nova-mirror-{}", std::process::id()));
        source
            .download_release_entry(&feed.Assets[0], &file, None)
            .unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), [1, 2, 3]);
        std::fs::remove_file(&file).unwrap();
        bad_server.join().unwrap();
        assert_eq!(
            good_server.join().unwrap(),
            [
                "/feed/releases.stable.json",
                "/feed/releases.stable.json.sig",
                "/v0.4.0/full.nupkg"
            ]
        );
    }

    #[test]
    fn mirrors_need_a_public_key_and_github_comes_last() {
        let bases = |key| -> Vec<String> {
            sites("https://a.example/ https://b.example", key)
                .into_iter()
                .map(|site| site.base)
                .collect()
        };
        assert_eq!(bases(None), [RELEASES]);
        let key = public_key(OPENSSL_KEY);
        assert!(key.is_some());
        assert_eq!(
            bases(key),
            ["https://a.example", "https://b.example", RELEASES]
        );
        assert!(public_key("").is_none());
    }

    /// 发布时用 OpenSSL 签名，这一组是 `.github/mirror.sh` 真实生成的。
    #[test]
    fn accepts_signatures_made_by_the_release_script() {
        let key = public_key(OPENSSL_KEY).unwrap();
        assert!(signed(
            &key,
            "stable",
            b"{}\n",
            OPENSSL_SIGNATURE.as_bytes()
        ));
        assert!(!signed(&key, "beta", b"{}\n", OPENSSL_SIGNATURE.as_bytes()));
    }

    const OPENSSL_KEY: &str = "6OcG1PfQXu6W/RP5/k3TZlkXYDfD5MS0hg0RQeFknqc=";
    const OPENSSL_SIGNATURE: &str =
        "y4o5HRC0UrS5EQtRrM8bBZGIDuBZWxt4ya0TDIZvWKiwm05r7JnwiAEDF6xLtrQZgHvtrjMQ8P62/RtGYIsoAA==";
}
