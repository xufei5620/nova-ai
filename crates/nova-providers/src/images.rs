//! 按描述画图：OpenAI 兼容的 Images 接口。

use std::time::Duration;

use base64::{Engine as _, prelude::BASE64_STANDARD};
use nova_core::{Attachment, EventStream, MAX_GENERATED_BYTES, SessionEvent, Shape, tr};
use reqwest::{Response, Url, header::CONTENT_TYPE};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    http::{ApiError, ProviderConfig, describe_status, stream, unreadable},
    route::{RequestError, Route},
    sse::SseDecoder,
};

/// 两段数据之间的最长等待。复杂的图要画好几分钟，中间没有任何数据。
const DRAW_TIMEOUT: Duration = Duration::from_secs(600);
/// 回复正文的上限：图片用 base64 编码后大三分之一，流式时还带着别的事件。
const MAX_BODY: usize = MAX_GENERATED_BYTES * 2;

/// 用 `config` 里的模型画一张图。
pub fn draw(config: ProviderConfig, prompt: &str, shape: Shape) -> EventStream {
    let prompt = prompt.to_string();
    stream(|tx| async move {
        let image = run(&config, &prompt, shape).await?;
        let _ = tx.unbounded_send(SessionEvent::Attachment(image));
        Ok(())
    })
}

/// GPT Image 系列。它支持流式：接口先应答再画，不容易被中间的网关当成超时断开。
fn is_gpt_image(model: &str) -> bool {
    model.to_lowercase().contains("gpt-image")
}

fn request_body(model: &str, prompt: &str, shape: Shape) -> Value {
    let mut body = json!({ "model": model, "prompt": prompt, "n": 1 });
    let dall_e_3 = model.to_lowercase().contains("dall-e-3");
    // 自动时不写尺寸，各家的默认值不同，也不都认识 auto。
    let size = match (shape, dall_e_3) {
        (Shape::Auto, _) => None,
        (Shape::Square, _) => Some("1024x1024"),
        (Shape::Landscape, true) => Some("1792x1024"),
        (Shape::Portrait, true) => Some("1024x1792"),
        (Shape::Landscape, false) => Some("1536x1024"),
        (Shape::Portrait, false) => Some("1024x1536"),
    };
    if let Some(size) = size {
        body["size"] = size.into();
    }
    if is_gpt_image(model) {
        body["stream"] = true.into();
    }
    body
}

/// 一次性返回的正文，或流式返回的一个事件。
#[derive(Deserialize)]
struct Reply {
    #[serde(rename = "type")]
    kind: Option<String>,
    /// 流式时图片直接在事件里。
    b64_json: Option<String>,
    #[serde(default)]
    data: Vec<Drawn>,
    error: Option<ApiError>,
}

#[derive(Deserialize)]
struct Drawn {
    b64_json: Option<String>,
    url: Option<String>,
}

enum Picture {
    Encoded(String),
    Link(String),
}

/// 取出图片。还没画完的草稿和其他事件返回 `None`。
fn parse(data: &str) -> Result<Option<Picture>, String> {
    let reply: Reply = serde_json::from_str(data).map_err(|_| unreadable())?;
    if let Some(error) = reply.error {
        return Err(error.message);
    }
    if reply
        .kind
        .is_some_and(|kind| kind.ends_with("partial_image"))
    {
        return Ok(None);
    }
    let first = reply.data.into_iter().next();
    let (first, link) = first.map_or((None, None), |d| (d.b64_json, d.url));
    let encoded = reply.b64_json.or(first).filter(|text| !text.is_empty());
    let link = link.filter(|link| !link.is_empty());
    Ok(encoded
        .map(Picture::Encoded)
        .or_else(|| link.map(Picture::Link)))
}

async fn run(
    config: &ProviderConfig,
    prompt: &str,
    shape: Shape,
) -> Result<Attachment, RequestError> {
    let no_images = || tr("这个接口不能画图", "This service cannot draw");
    let url = config.images_endpoint().ok_or_else(no_images)?;
    let route = Route::patient(&url, config.is_direct(), DRAW_TIMEOUT)?;
    let request = route
        .client
        .post(url.clone())
        .bearer_auth(config.api_key())
        .json(&request_body(config.model(), prompt, shape));
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => return Err(route.explain(error).await),
    };
    if !response.status().is_success() {
        return Err(describe_status(response).await.into());
    }
    let streamed = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|kind| kind.to_str().ok())
        .is_some_and(|kind| kind.contains("event-stream"));
    let body = read(response, &route, MAX_BODY).await?;
    let picture = if streamed {
        let mut found = None;
        for data in SseDecoder::default().push(&body) {
            if data != "[DONE]" {
                found = parse(&data)?.or(found);
            }
        }
        found
    } else {
        parse(&String::from_utf8_lossy(&body))?
    };
    let bytes = match picture {
        Some(Picture::Encoded(text)) => decode(&text),
        Some(Picture::Link(link)) if link.starts_with("data:") => decode(&link),
        Some(Picture::Link(link)) => Some(download(&link, &url, config.is_direct()).await?),
        None => None,
    };
    let no_picture = || {
        tr(
            "模型没有返回图片，可以换个说法再试",
            "The model returned no image. Try rewording the request",
        )
    };
    let image = bytes.and_then(Attachment::generated);
    Ok(image.ok_or_else(no_picture)?)
}

/// 有的接口会多带一段 `data:image/png;base64,`。
fn decode(text: &str) -> Option<Vec<u8>> {
    let text = match text.split_once("base64,") {
        Some((_, data)) => data,
        None => text,
    };
    BASE64_STANDARD.decode(text.trim()).ok()
}

/// 有的模型只给图片的链接，而且很快过期，所以马上下载。不带密钥，链接可能在别的网站。
async fn download(link: &str, service: &Url, direct: bool) -> Result<Vec<u8>, RequestError> {
    let refused = || {
        tr(
            "接口给的图片链接不安全，没有下载",
            "The image link from the service is not safe, so it was not downloaded",
        )
    };
    // 本机的服务可以给本机的 http 链接，其他的必须是 https。
    let url = Url::parse(link).map_err(|_| unreadable())?;
    let same_host = url.scheme() == "http" && url.host_str() == service.host_str();
    if url.scheme() != "https" && !(same_host && service.scheme() == "http") {
        return Err(refused().into());
    }
    let route = Route::to(&url, direct)?;
    let response = match route.client.get(url).send().await {
        Ok(response) => response,
        Err(error) => return Err(route.explain(error).await),
    };
    if !response.status().is_success() {
        return Err(format!(
            "{} ({})",
            tr(
                "图片画好了，但没能下载",
                "The image was drawn but could not be downloaded"
            ),
            response.status().as_u16()
        )
        .into());
    }
    read(response, &route, MAX_GENERATED_BYTES).await
}

async fn read(
    mut response: Response,
    route: &Route,
    limit: usize,
) -> Result<Vec<u8>, RequestError> {
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(bytes)) if body.len() + bytes.len() > limit => {
                return Err(tr("图片太大", "The image is too large").into());
            }
            Ok(Some(bytes)) => body.extend_from_slice(&bytes),
            Ok(None) => return Ok(body),
            Err(error) => return Err(route.explain(error).await),
        }
    }
}

#[cfg(test)]
mod tests {
    use futures_executor::block_on;
    use futures_util::StreamExt as _;
    use nova_core::AttachmentContent;

    use super::*;
    use crate::{Protocol, http::tests::serve_once};

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nx";

    fn config(url: &str, model: &str) -> ProviderConfig {
        ProviderConfig::new(Protocol::OpenAi, url, model, "test-key").unwrap()
    }

    fn events(url: &str, model: &str) -> Vec<SessionEvent> {
        block_on(draw(config(url, model), "一只猫", Shape::Landscape).collect())
    }

    fn picture(events: &[SessionEvent]) -> &[u8] {
        let [SessionEvent::Attachment(image), SessionEvent::Completed] = events else {
            panic!("意外事件 {events:?}");
        };
        match &image.content {
            AttachmentContent::Image(_, data) => data,
            AttachmentContent::Text(_) => panic!("不是图片"),
        }
    }

    #[test]
    fn reads_an_image_sent_at_once() {
        let body = format!(
            r#"{{"created":1,"data":[{{"b64_json":"{}"}}]}}"#,
            BASE64_STANDARD.encode(PNG)
        );
        let (url, requests) = serve_once("200 OK", &body);
        assert_eq!(picture(&events(&url, "dall-e-3")), PNG);
        let request = requests.recv().unwrap();
        assert!(
            request.starts_with("POST /v1/images/generations "),
            "{request}"
        );
        assert!(
            request
                .to_lowercase()
                .contains("authorization: bearer test-key")
        );
        let (_, body) = request.split_once("\r\n\r\n").unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(body).unwrap(),
            json!({ "model": "dall-e-3", "prompt": "一只猫", "n": 1, "size": "1792x1024" })
        );
    }

    #[test]
    fn keeps_the_finished_image_of_a_stream() {
        let body = format!(
            "event: image_generation.partial_image\n\
             data: {{\"type\":\"image_generation.partial_image\",\"b64_json\":\"AAAA\"}}\n\n\
             event: image_generation.completed\n\
             data: {{\"type\":\"image_generation.completed\",\"b64_json\":\"{}\"}}\n\n",
            BASE64_STANDARD.encode(PNG)
        );
        let status = "200 OK\r\ncontent-type: text/event-stream";
        let (url, requests) = serve_once(status, &body);
        assert_eq!(picture(&events(&url, "gpt-image-2.6-flare")), PNG);
        assert!(requests.recv().unwrap().contains(r#""stream":true"#));
    }

    #[test]
    fn downloads_links_without_the_key() {
        let (files, downloads) = serve_once("200 OK", "GIF89a");
        let body = format!(r#"{{"data":[{{"url":"{files}a.gif"}}]}}"#);
        let (url, _requests) = serve_once("200 OK", &body);
        assert_eq!(picture(&events(&url, "m")), b"GIF89a");
        let request = downloads.recv().unwrap().to_lowercase();
        assert!(request.starts_with("get /v1/a.gif "), "{request}");
        assert!(!request.contains("authorization"), "{request}");

        let remote = Url::parse("https://service.invalid/v1/images/generations").unwrap();
        let refused = block_on(download("http://127.0.0.1:1/a.png", &remote, false));
        assert!(refused.unwrap_err().reason.contains("不安全"));
    }

    #[test]
    fn explains_refusals_and_empty_replies() {
        let body =
            r#"{"error":{"message":"rejected by the safety system","code":"moderation_blocked"}}"#;
        let (url, _requests) = serve_once("400 Bad Request", body);
        let [SessionEvent::Failed(reason)] = &events(&url, "m")[..] else {
            panic!("应当失败");
        };
        assert!(reason.contains("safety system"), "{reason}");

        let (url, _requests) = serve_once("200 OK", r#"{"data":[]}"#);
        let [SessionEvent::Failed(reason)] = &events(&url, "m")[..] else {
            panic!("应当失败");
        };
        assert!(reason.contains("没有返回图片"), "{reason}");
    }
}
