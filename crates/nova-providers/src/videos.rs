//! 做视频：OpenAI 的 Videos 接口。先提交，过几分钟再来取，中间可以关掉软件。

use std::{sync::Arc, time::Duration};

use base64::{Engine as _, prelude::BASE64_STANDARD};
use futures_channel::mpsc;
use nova_core::{Film, Picture, Ratio, Resolution, tr};
use reqwest::{Response, StatusCode, Url};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    http::{ApiError, ProviderConfig, describe_status, runtime, unreadable},
    route::{RequestError, Route},
};

/// 隔多久问一次进度。
const POLL: Duration = Duration::from_millis(if cfg!(test) { 10 } else { 5000 });
/// 断网或服务出错时，连续这么多次都不行才放弃。视频还在做，之后可以接着取。
const MAX_MISSES: u32 = 24;
/// 视频文件的上限。
const MAX_VIDEO_BYTES: usize = 500 * 1024 * 1024;

/// 做视频的过程。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilmEvent {
    /// 已经提交。记下编号，以后可以用 [`follow`] 接着取。
    Submitted(String),
    /// 还在排队。
    Queued,
    /// 正在做，完成了百分之多少。
    Progress(u8),
    /// 做好了，MP4 文件。
    Done(Arc<[u8]>),
    /// 没有做成。再取也没有用。
    Failed(RequestError),
    /// 暂时取不到，视频可能还在做。
    Interrupted(RequestError),
}

pub type FilmStream = mpsc::UnboundedReceiver<FilmEvent>;
type Sender = mpsc::UnboundedSender<FilmEvent>;

/// 横屏和竖屏。
const TWO: &[Ratio] = &[Ratio::Auto, Ratio::Sides(9, 16), Ratio::Sides(16, 9)];

/// 一个视频模型能用哪些设置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilmOptions {
    pub ratios: &'static [Ratio],
    /// 从低到高。
    pub resolutions: &'static [Resolution],
    /// 能选多少秒，从短到长。
    pub seconds: &'static [u32],
    /// 能指定最后一帧。
    pub last: bool,
    /// 最多放几张参考图。
    pub references: usize,
    /// 用参考图时最长多少秒。
    pub reference_seconds: u32,
    /// 能选要不要声音。
    pub sound: bool,
    /// 能把做好的视频往后接。
    pub extend: bool,
}

impl FilmOptions {
    /// 接口不说明模型支持什么，只能按名称判断。认不出的只用最基本的设置。
    pub fn of(model: &str) -> Self {
        use Resolution::{P480, P720, P768, P1080};
        let basic = Self {
            ratios: TWO,
            resolutions: &[P720],
            seconds: &[5, 8],
            last: false,
            references: 0,
            reference_seconds: 0,
            sound: false,
            extend: false,
        };
        let model = model.to_lowercase();
        if model.contains("sora") {
            return Self {
                seconds: &[4, 8, 12],
                ..basic
            };
        }
        if is_h3(&model) {
            // 尾帧、参考图和 2K 要看服务怎么转发，没有真的试过，先不提供。
            return Self {
                resolutions: &[P768],
                seconds: &[5, 6, 8, 10, 12, 15],
                ..basic
            };
        }
        if !model.contains("grok-imagine-video") {
            return basic;
        }
        let grok = Self {
            ratios: &Ratio::ALL,
            resolutions: &[P480, P720, P1080],
            seconds: &[3, 5, 6, 8, 10, 12, 15],
            sound: true,
            ..basic
        };
        if model.contains("lite") {
            grok
        } else if model.contains("1.5") {
            Self {
                last: true,
                references: 14,
                reference_seconds: 15,
                ..grok
            }
        } else {
            Self {
                resolutions: &[P480, P720],
                references: 7,
                reference_seconds: 10,
                extend: true,
                ..grok
            }
        }
    }

    /// 这次能选的清晰度。用参考图时最高 720p。
    pub fn resolutions(&self, references: bool) -> Vec<Resolution> {
        let all = self.resolutions.iter().copied();
        all.filter(|resolution| !references || *resolution <= Resolution::P720)
            .collect()
    }

    /// 这次能选的时长。
    pub fn seconds(&self, references: bool) -> Vec<u32> {
        let all = self.seconds.iter().copied();
        all.filter(|seconds| !references || *seconds <= self.reference_seconds)
            .collect()
    }
}

fn is_h3(model: &str) -> bool {
    model.to_lowercase().contains("minimax-h3")
}

/// 提交一个视频，一直等到做好。丢弃返回的流只是不再等，已经提交的不能取消。
pub fn film(config: ProviderConfig, film: Film) -> FilmStream {
    spawn(async move |tx| {
        let body = request_body(config.model(), &film);
        submit(&config, "/videos", body, &tx).await
    })
}

/// 把做好的视频往后接几秒，返回接好的整段。
pub fn extend(
    config: ProviderConfig,
    video: Arc<[u8]>,
    prompt: String,
    seconds: u32,
) -> FilmStream {
    spawn(async move |tx| {
        let body = json!({
            "model": config.model(),
            "prompt": prompt,
            "duration": seconds.clamp(2, 10),
            "video": { "url": data_url("video/mp4", &video) },
        });
        submit(&config, "/videos/extensions", body, &tx).await
    })
}

/// 接着取以前提交过的视频。
pub fn follow(config: ProviderConfig, id: String) -> FilmStream {
    spawn(async move |tx| wait(&config, &id, &tx).await)
}

fn spawn<F>(work: impl FnOnce(Sender) -> F) -> FilmStream
where
    F: Future<Output = Result<(), RequestError>> + Send + 'static,
{
    let (tx, rx) = mpsc::unbounded();
    let work = work(tx.clone());
    runtime().spawn(async move {
        if let Err(error) = work.await {
            let _ = tx.unbounded_send(FilmEvent::Failed(error));
        }
    });
    rx
}

fn data_url(mime: &str, data: &[u8]) -> String {
    format!("data:{mime};base64,{}", BASE64_STANDARD.encode(data))
}

fn picture_url(picture: &Picture) -> String {
    data_url(picture.kind.mime(), &picture.data)
}

fn request_body(model: &str, film: &Film) -> Value {
    let options = FilmOptions::of(model);
    let references: Vec<Value> = film
        .references
        .iter()
        .take(options.references)
        .map(|picture| json!({ "url": picture_url(picture) }))
        .collect();
    // 参考图不能和首帧、尾帧一起用。模型没有的设置换成最接近的。
    let referring = !references.is_empty();
    let (resolutions, seconds) = (options.resolutions(referring), options.seconds(referring));
    let resolution = resolutions.iter().rfind(|known| **known <= film.resolution);
    let resolution = *resolution.unwrap_or(&resolutions[0]);
    let seconds = film.seconds.clamp(seconds[0], seconds[seconds.len() - 1]);
    let ratio = match options.ratios.contains(&film.ratio) {
        true => film.ratio,
        false => Ratio::Auto,
    };
    let h3 = is_h3(model);
    // 有的兼容接口只认 Sora 的尺寸，H3 真正的清晰度另外写在 metadata 里。
    let (width, height) = match h3 {
        true => Resolution::P720.pixels(ratio),
        false => resolution.pixels(ratio),
    };
    let mut body = json!({
        "model": model,
        "prompt": film.prompt,
        "seconds": seconds.to_string(),
        "size": format!("{width}x{height}"),
    });
    // 各家自己的设置放在 metadata 里。
    let mut extra = serde_json::Map::new();
    if !references.is_empty() {
        extra.insert("reference_images".into(), references.into());
    } else {
        if let Some(first) = &film.first {
            body["input_reference"] = picture_url(first).into();
            // 有首帧时画面跟着它的比例，再指定尺寸会把它拉变形。
            if options.sound || h3 {
                body.as_object_mut().map(|body| body.remove("size"));
                extra.insert("resolution".into(), resolution.label().into());
            }
        }
        if let Some(last) = film.last.as_ref().filter(|_| options.last) {
            extra.insert("last_frame".into(), json!({ "url": picture_url(last) }));
        }
    }
    if h3 {
        extra.insert("resolution".into(), "768P".into());
        if let (None, Ratio::Sides(..)) = (&film.first, ratio) {
            extra.insert("ratio".into(), ratio.label().into());
        }
    }
    if options.sound && !film.sound {
        extra.insert("generate_audio".into(), false.into());
    }
    if !extra.is_empty() {
        body["metadata"] = extra.into();
    }
    body
}

#[derive(Deserialize)]
struct Submitted {
    #[serde(alias = "request_id")]
    id: String,
}

#[derive(Deserialize)]
struct Status {
    status: String,
    #[serde(default)]
    progress: f64,
    error: Option<ApiError>,
}

fn address(config: &ProviderConfig, path: &str) -> Result<(Url, Route), RequestError> {
    let no_videos = || tr("这个接口不能做视频", "This service cannot make videos");
    let url = config.sibling(path).ok_or_else(no_videos)?;
    let route = Route::to(&url, config.is_direct())?;
    Ok((url, route))
}

async fn submit(
    config: &ProviderConfig,
    path: &str,
    body: Value,
    tx: &Sender,
) -> Result<(), RequestError> {
    let (url, route) = address(config, path)?;
    let request = route.client.post(url).bearer_auth(config.api_key());
    let response = match request.json(&body).send().await {
        Ok(response) => response,
        Err(error) => return Err(route.explain(error).await),
    };
    if !response.status().is_success() {
        return Err(describe_status(response).await.into());
    }
    let submitted: Submitted = response.json().await.map_err(|_| unreadable())?;
    let _ = tx.unbounded_send(FilmEvent::Submitted(submitted.id.clone()));
    wait(config, &submitted.id, tx).await
}

/// 一次询问没有成功。
enum Trouble {
    /// 网络或服务暂时有问题，过一会儿再问。
    Later(RequestError),
    /// 视频没有做成，或者已经取不到。
    Final(RequestError),
}

async fn wait(config: &ProviderConfig, id: &str, tx: &Sender) -> Result<(), RequestError> {
    // 编号来自接口，不能让它改变请求的地址。
    let safe = |c: char| c.is_ascii_alphanumeric() || "-_".contains(c);
    if id.is_empty() || !id.chars().all(safe) {
        return Err(unreadable().into());
    }
    let mut misses = 0;
    while !tx.is_closed() {
        let result = match ask(config, id).await {
            // 已经做好，下载整个文件。
            Ok(None) => fetch(config, id).await.map(FilmEvent::Done),
            Ok(Some(event)) => Ok(event),
            Err(trouble) => Err(trouble),
        };
        match result {
            Ok(event) => {
                misses = 0;
                let done = matches!(event, FilmEvent::Done(_));
                let _ = tx.unbounded_send(event);
                if done {
                    break;
                }
            }
            Err(Trouble::Final(error)) => return Err(error),
            Err(Trouble::Later(error)) => {
                misses += 1;
                if misses >= MAX_MISSES {
                    let _ = tx.unbounded_send(FilmEvent::Interrupted(error));
                    break;
                }
            }
        }
        tokio::time::sleep(POLL).await;
    }
    Ok(())
}

/// 问一次进度。做好了返回 `None`。
async fn ask(config: &ProviderConfig, id: &str) -> Result<Option<FilmEvent>, Trouble> {
    let (response, _) = get(config, &format!("/videos/{id}")).await?;
    let status: Status = response
        .json()
        .await
        .map_err(|_| Trouble::Later(unreadable().into()))?;
    let failed = || {
        tr(
            "视频没有做成，可以换个说法再试",
            "The video could not be made. Try rewording the request",
        )
        .to_string()
    };
    if let Some(error) = status.error {
        // 被内容审核拦下时，状态也可能是已完成。
        let reason = Some(error.reason()).filter(|reason| !reason.is_empty());
        return Err(Trouble::Final(reason.unwrap_or_else(failed).into()));
    }
    match status.status.as_str() {
        // 各家的叫法不同，认不出的当作还在做。
        "completed" | "done" | "succeeded" => Ok(None),
        "failed" | "cancelled" | "expired" => Err(Trouble::Final(failed().into())),
        "queued" => Ok(Some(FilmEvent::Queued)),
        _ => Ok(Some(FilmEvent::Progress(
            status.progress.clamp(0., 99.) as u8
        ))),
    }
}

async fn fetch(config: &ProviderConfig, id: &str) -> Result<Arc<[u8]>, Trouble> {
    let (mut response, route) = get(config, &format!("/videos/{id}/content")).await?;
    let mut video = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(bytes)) if video.len() + bytes.len() > MAX_VIDEO_BYTES => {
                let reason = tr("视频文件太大", "The video file is too large");
                return Err(Trouble::Final(reason.into()));
            }
            Ok(Some(bytes)) => video.extend_from_slice(&bytes),
            Ok(None) => break,
            Err(error) => return Err(Trouble::Later(route.explain(error).await)),
        }
    }
    // MP4 文件的第 5 到 8 个字节总是 ftyp。
    if video.get(4..8) != Some(b"ftyp") {
        return Err(Trouble::Later(unreadable().into()));
    }
    Ok(video.into())
}

async fn get(config: &ProviderConfig, path: &str) -> Result<(Response, Route), Trouble> {
    let (url, route) = address(config, path).map_err(Trouble::Final)?;
    let request = route.client.get(url).bearer_auth(config.api_key());
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => return Err(Trouble::Later(route.explain(error).await)),
    };
    let status = response.status();
    if status.is_success() {
        return Ok((response, route));
    }
    let gone = status.is_client_error()
        && !matches!(
            status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
        );
    let error = describe_status(response).await.into();
    Err(if gone {
        Trouble::Final(error)
    } else {
        Trouble::Later(error)
    })
}

#[cfg(test)]
mod tests {
    use futures_executor::block_on;
    use futures_util::StreamExt as _;
    use nova_core::ImageKind;

    use super::*;
    use crate::{Protocol, http::tests::serve_each};

    const MP4: &str = "\0\0\0\x18ftypmp42";

    fn config(url: &str) -> ProviderConfig {
        ProviderConfig::new(Protocol::OpenAi, url, "grok-imagine-video-1.5", "test-key").unwrap()
    }

    fn picture() -> Picture {
        Picture {
            kind: ImageKind::Png,
            data: b"abc".as_slice().into(),
        }
    }

    #[test]
    fn submits_then_waits_for_the_file() {
        let (url, requests) = serve_each(&[
            ("200 OK", r#"{"id":"task_1","status":"queued"}"#),
            (
                "200 OK",
                r#"{"id":"task_1","status":"queued","progress":0}"#,
            ),
            ("502 Bad Gateway", "{}"),
            ("202 Accepted", r#"{"status":"pending","progress":30}"#),
            (
                "200 OK",
                r#"{"id":"task_1","status":"completed","progress":100}"#,
            ),
            ("200 OK", MP4),
        ]);
        let events: Vec<_> = block_on(film(config(&url), Film::new("猫")).collect());
        assert_eq!(
            events,
            [
                FilmEvent::Submitted("task_1".into()),
                FilmEvent::Queued,
                FilmEvent::Progress(30),
                FilmEvent::Done(MP4.as_bytes().into()),
            ]
        );
        let request = requests.recv().unwrap();
        assert!(request.starts_with("POST /v1/videos "), "{request}");
        let request = requests.recv().unwrap();
        assert!(request.starts_with("GET /v1/videos/task_1 "), "{request}");
        assert!(request.to_lowercase().contains("bearer test-key"));
        let last = requests.iter().last().unwrap();
        assert!(last.starts_with("GET /v1/videos/task_1/content "), "{last}");
    }

    #[test]
    fn says_why_a_video_failed() {
        let blocked = r#"{"status":"completed","error":{"message":"blocked by moderation"}}"#;
        let (url, _requests) = serve_each(&[("200 OK", blocked)]);
        let events: Vec<_> = block_on(follow(config(&url), "task_1".into()).collect());
        assert_eq!(events, [FilmEvent::Failed("blocked by moderation".into())]);

        let (url, _requests) = serve_each(&[("400 Bad Request", r#"{"code":"task_not_exist"}"#)]);
        let events: Vec<_> = block_on(follow(config(&url), "task_1".into()).collect());
        assert!(matches!(events[..], [FilmEvent::Failed(_)]), "{events:?}");

        let events: Vec<_> = block_on(follow(config(&url), "../models".into()).collect());
        assert!(matches!(events[..], [FilmEvent::Failed(_)]), "{events:?}");
    }

    #[test]
    fn sends_only_what_the_model_supports() {
        let mut film = Film::new("猫");
        film.ratio = Ratio::Sides(9, 16);
        film.resolution = Resolution::P1080;
        film.seconds = 30;
        film.sound = false;
        film.first = Some(picture());
        film.last = Some(picture());
        let body = request_body("grok-imagine-video-1.5", &film);
        let url = "data:image/png;base64,YWJj";
        assert_eq!(
            body,
            json!({ "model": "grok-imagine-video-1.5", "prompt": "猫", "seconds": "15",
                "input_reference": url, "metadata": { "resolution": "1080p",
                "last_frame": { "url": url }, "generate_audio": false } })
        );
        let body = request_body("grok-imagine-video", &film);
        assert_eq!(
            body["metadata"],
            json!({ "resolution": "720p", "generate_audio": false })
        );

        film.references = vec![picture(); 9];
        let body = request_body("grok-imagine-video", &film);
        assert_eq!(body["seconds"], "10");
        assert!(body["input_reference"].is_null());
        assert_eq!(body["size"], "720x1280");
        let references = body["metadata"]["reference_images"].as_array().unwrap();
        assert_eq!(references.len(), 7);

        let body = request_body("some-video", &film);
        assert!(body["metadata"].is_null());
        assert_eq!(
            (&body["size"], &body["seconds"]),
            (&json!("720x1280"), &json!("8"))
        );

        film.seconds = 1;
        film.ratio = Ratio::Sides(1, 1);
        let body = request_body("minimax-h3-base", &film);
        assert!(body["size"].is_null());
        assert_eq!(body["metadata"], json!({ "resolution": "768P" }));
        (film.first, film.ratio) = (None, Ratio::Sides(9, 16));
        let body = request_body("minimax-h3-base", &film);
        assert_eq!(body["size"], "720x1280");
        assert_eq!(body["seconds"], "5");
        assert_eq!(
            body["metadata"],
            json!({ "resolution": "768P", "ratio": "9:16" })
        );
    }
}
