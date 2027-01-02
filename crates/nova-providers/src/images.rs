//! 按描述画图和改图：OpenAI 兼容的 Images 接口。

use std::{io::Cursor, time::Duration};

use base64::{Engine as _, prelude::BASE64_STANDARD};
use image::{ImageFormat, ImageReader};
use nova_core::{
    Area, Attachment, Backdrop, Drawing, EventSender, EventStream, ImageKind, MAX_GENERATED_BYTES,
    Picture, Quality, Ratio, SessionEvent, Shape, tr,
};
use reqwest::{
    RequestBuilder, Response, Url,
    header::CONTENT_TYPE,
    multipart::{Form, Part},
};
use serde::Deserialize;
use serde_json::Value;

use crate::{
    http::{ApiError, ProviderConfig, describe_status, stream, unreadable},
    route::{RequestError, Route},
    sse::SseDecoder,
};

/// 两段数据之间的最长等待。复杂的图要画好几分钟，中间没有任何数据。
const DRAW_TIMEOUT: Duration = Duration::from_secs(600);
/// 回复正文的上限：图片用 base64 编码后大三分之一，流式时还带着别的事件。
const MAX_BODY: usize = MAX_GENERATED_BYTES * 2;
/// 遮罩最大的像素数，防止异常的图片占满内存。
const MAX_MASK_PIXELS: u64 = 64_000_000;

/// 一个画图模型能用哪些设置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrawingOptions {
    /// 能用全部比例和尺寸。不能时只有方形、3:2 和 2:3。
    pub sizes: bool,
    /// 一次最多画几张。
    pub count: u32,
    pub quality: bool,
    pub backdrop: bool,
    /// 能选文件格式和压缩质量。
    pub format: bool,
    /// 最多放几张参考图。为 0 时不能改图。
    pub pictures: usize,
}

impl DrawingOptions {
    /// 接口不说明模型支持什么，只能按名称判断。
    pub fn of(model: &str) -> Self {
        let model = model.to_lowercase();
        let basic = Self {
            sizes: false,
            count: 1,
            quality: false,
            backdrop: false,
            format: false,
            pictures: 0,
        };
        if !is_gpt_image(&model) {
            return basic;
        }
        // 第一代只有三种尺寸，其余设置都有。
        if model.contains("gpt-image-1") {
            return Self {
                sizes: false,
                ..Self::all()
            };
        }
        // 不带后缀的型号忽略质量和格式，总是返回 PNG。
        let full = ["sunburst", "flare"]
            .iter()
            .any(|kind| model.contains(kind));
        Self {
            quality: full,
            format: full,
            ..Self::all()
        }
    }

    fn all() -> Self {
        Self {
            sizes: true,
            count: 10,
            quality: true,
            backdrop: true,
            format: true,
            pictures: 16,
        }
    }

    /// 这个模型可以选的比例。
    pub fn ratios(&self) -> Vec<Ratio> {
        let simple = [(1, 1), (2, 3), (3, 2)].map(|(w, h)| Ratio::Sides(w, h));
        Ratio::ALL
            .into_iter()
            .filter(|ratio| self.sizes || *ratio == Ratio::Auto || simple.contains(ratio))
            .collect()
    }
}

/// 用 `config` 里的模型画一张图。
pub fn draw(config: ProviderConfig, prompt: &str, shape: Shape) -> EventStream {
    let mut drawing = Drawing::new(prompt);
    drawing.ratio = match shape {
        Shape::Auto => Ratio::Auto,
        Shape::Square => Ratio::Sides(1, 1),
        Shape::Landscape => Ratio::Sides(3, 2),
        Shape::Portrait => Ratio::Sides(2, 3),
    };
    draw_with(config, drawing)
}

/// 按全部要求画图或改图。每画好一张就发出一张。
pub fn draw_with(config: ProviderConfig, drawing: Drawing) -> EventStream {
    stream(|tx| async move { run(&config, &drawing, &tx).await })
}

/// GPT Image 系列。它支持流式：接口先应答再画，不容易被中间的网关当成超时断开。
fn is_gpt_image(model: &str) -> bool {
    model.to_lowercase().contains("gpt-image")
}

/// 除了图片以外的参数。
fn fields(model: &str, drawing: &Drawing) -> Vec<(&'static str, Value)> {
    let options = DrawingOptions::of(model);
    let count = drawing.count.clamp(1, options.count);
    let mut fields = vec![
        ("model", model.into()),
        ("prompt", drawing.prompt.as_str().into()),
        ("n", count.into()),
    ];
    let size = if model.to_lowercase().contains("dall-e-3") {
        match drawing.ratio {
            Ratio::Auto => None,
            Ratio::Sides(width, height) if width == height => Some((1024, 1024)),
            Ratio::Sides(width, height) if width > height => Some((1792, 1024)),
            Ratio::Sides(..) => Some((1024, 1792)),
        }
    } else {
        let scale = if options.sizes {
            drawing.scale
        } else {
            Default::default()
        };
        scale
            .pixels(drawing.ratio)
            .filter(|_| options.ratios().contains(&drawing.ratio))
    };
    // 自动时不写尺寸，各家的默认值不同，也不都认识 auto。
    if let Some((width, height)) = size {
        fields.push(("size", format!("{width}x{height}").into()));
    }
    let quality = match drawing.quality {
        Quality::Auto => None,
        Quality::Low => Some("low"),
        Quality::Medium => Some("medium"),
        Quality::High => Some("high"),
        Quality::Higher => Some("xhigh"),
        Quality::Highest => Some("max"),
    };
    if let Some(quality) = quality.filter(|_| options.quality) {
        fields.push(("quality", quality.into()));
    }
    let jpeg = options.format && drawing.format == Some(ImageKind::Jpeg);
    let backdrop = match drawing.backdrop {
        Backdrop::Auto => None,
        Backdrop::Opaque => Some("opaque"),
        // JPEG 不能透明。
        Backdrop::Transparent => (!jpeg).then_some("transparent"),
    };
    if let Some(backdrop) = backdrop.filter(|_| options.backdrop) {
        fields.push(("background", backdrop.into()));
    }
    let format = match drawing.format.filter(|_| options.format) {
        Some(ImageKind::Png) => Some("png"),
        Some(ImageKind::Jpeg) => Some("jpeg"),
        Some(ImageKind::Webp) => Some("webp"),
        _ => None,
    };
    if let Some(format) = format {
        fields.push(("output_format", format.into()));
        if let Some(compression) = drawing.compression.filter(|_| format != "png") {
            fields.push(("output_compression", compression.min(100).into()));
        }
    }
    if is_gpt_image(model) {
        fields.push(("stream", true.into()));
    }
    fields
}

/// 改图要用表单，把图片作为文件传上去。
fn form(fields: Vec<(&'static str, Value)>, drawing: &Drawing) -> Result<Form, RequestError> {
    let mut form = Form::new();
    for (name, value) in fields {
        let text = match value {
            Value::String(text) => text,
            other => other.to_string(),
        };
        form = form.text(name, text);
    }
    for (index, picture) in drawing.pictures.iter().enumerate() {
        let name = format!("{index}.{}", picture.kind.extension());
        form = form.part("image[]", file(name, picture.kind, picture.data.to_vec())?);
    }
    if let (Some(area), Some(picture)) = (drawing.area, drawing.pictures.first()) {
        let mask = mask(picture, area).ok_or_else(|| {
            tr(
                "这张图打不开，不能只改一块",
                "This image cannot be opened, so a part of it cannot be edited",
            )
        })?;
        form = form.part("mask", file("mask.png".into(), ImageKind::Png, mask)?);
    }
    Ok(form)
}

fn file(name: String, kind: ImageKind, data: Vec<u8>) -> Result<Part, RequestError> {
    let part = Part::bytes(data).file_name(name);
    Ok(part.mime_str(kind.mime()).map_err(|_| unreadable())?)
}

/// 和图片一样大的遮罩，透明的地方让模型重画。
///
/// 颜色沿用原图：用全黑的遮罩时，出现过重画的地方发黑。
fn mask(picture: &Picture, area: Area) -> Option<Vec<u8>> {
    let reader = || ImageReader::new(Cursor::new(&picture.data)).with_guessed_format();
    let (width, height) = reader().ok()?.into_dimensions().ok()?;
    if u64::from(width) * u64::from(height) > MAX_MASK_PIXELS {
        return None;
    }
    let at = |value: f32, size: u32| (value.clamp(0., 1.) * size as f32).round() as u32;
    let (left, right) = (at(area.left, width), at(area.left + area.width, width));
    let (top, bottom) = (at(area.top, height), at(area.top + area.height, height));
    let mut mask = reader().ok()?.decode().ok()?.into_rgba8();
    for (x, y, pixel) in mask.enumerate_pixels_mut() {
        let inside = (left..right).contains(&x) && (top..bottom).contains(&y);
        pixel.0[3] = if inside { 0 } else { 255 };
    }
    let mut png = Cursor::new(Vec::new());
    mask.write_to(&mut png, ImageFormat::Png).ok()?;
    Some(png.into_inner())
}

/// 一次性返回的正文，或流式返回的一个事件。
#[derive(Deserialize)]
struct Reply {
    #[serde(rename = "type")]
    kind: Option<String>,
    /// 流式时图片或它的链接直接在事件里。
    b64_json: Option<String>,
    url: Option<String>,
    #[serde(default)]
    data: Vec<Drawn>,
    error: Option<ApiError>,
}

#[derive(Deserialize)]
struct Drawn {
    b64_json: Option<String>,
    url: Option<String>,
}

enum Found {
    Encoded(String),
    Link(String),
}

/// 取出图片。还没画完的草稿和其他事件里没有。
fn parse(data: &str) -> Result<Vec<Found>, String> {
    let reply: Reply = serde_json::from_str(data).map_err(|_| unreadable())?;
    if let Some(error) = reply.error {
        return Err(error.message);
    }
    if reply
        .kind
        .is_some_and(|kind| kind.ends_with("partial_image"))
    {
        return Ok(Vec::new());
    }
    let streamed = Drawn {
        b64_json: reply.b64_json,
        url: reply.url,
    };
    let found = reply.data.into_iter().chain([streamed]);
    let found = found.filter_map(|image| {
        let encoded = image.b64_json.filter(|text| !text.is_empty());
        let link = image.url.filter(|link| !link.is_empty());
        encoded.map(Found::Encoded).or(link.map(Found::Link))
    });
    Ok(found.collect())
}

async fn run(
    config: &ProviderConfig,
    drawing: &Drawing,
    tx: &EventSender,
) -> Result<(), RequestError> {
    let edit = !drawing.pictures.is_empty();
    if edit && DrawingOptions::of(config.model()).pictures == 0 {
        return Err(tr(
            "这个模型不能改图，请换一个模型",
            "This model cannot edit images. Choose another one",
        )
        .into());
    }
    let path = if edit {
        "/images/edits"
    } else {
        "/images/generations"
    };
    let no_images = || tr("这个接口不能画图", "This service cannot draw");
    let url = config.sibling(path).ok_or_else(no_images)?;
    let route = Route::patient(&url, config.is_direct(), DRAW_TIMEOUT)?;
    let request = route.client.post(url.clone()).bearer_auth(config.api_key());
    let fields = fields(config.model(), drawing);
    let request: RequestBuilder = if edit {
        request.multipart(form(fields, drawing)?)
    } else {
        let body = fields.into_iter().map(|(name, value)| (name.into(), value));
        request.json(&Value::Object(body.collect()))
    };
    let mut response = match request.send().await {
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
    let limit = MAX_BODY * drawing.count.max(1) as usize;
    let mut drawn = 0;
    let mut show = async |found: Vec<Found>| -> Result<(), RequestError> {
        for found in found {
            let bytes = match found {
                Found::Encoded(text) => decode(&text),
                Found::Link(link) if link.starts_with("data:") => decode(&link),
                Found::Link(link) => Some(download(&link, &url, config.is_direct()).await?),
            };
            if let Some(image) = bytes.and_then(Attachment::generated) {
                drawn += 1;
                let _ = tx.unbounded_send(SessionEvent::Attachment(image));
            }
        }
        Ok(())
    };
    if streamed {
        let mut decoder = SseDecoder::default();
        let mut received = 0;
        loop {
            let bytes = match response.chunk().await {
                Ok(Some(bytes)) => bytes,
                Ok(None) => break,
                Err(error) => return Err(route.explain(error).await),
            };
            received += bytes.len();
            if received > limit {
                return Err(too_large());
            }
            for data in decoder.push(&bytes) {
                if data != "[DONE]" {
                    show(parse(&data)?).await?;
                }
            }
        }
    } else {
        let body = read(response, &route, limit).await?;
        show(parse(&String::from_utf8_lossy(&body))?).await?;
    }
    if drawn == 0 {
        return Err(tr(
            "模型没有返回图片，可以换个说法再试",
            "The model returned no image. Try rewording the request",
        )
        .into());
    }
    Ok(())
}

fn too_large() -> RequestError {
    tr("图片太大", "The image is too large").into()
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
                return Err(too_large());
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
    use image::{Rgba, RgbaImage};
    use nova_core::AttachmentContent;
    use serde_json::json;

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
            _ => panic!("不是图片"),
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

        // 流式的事件里也可能只有链接。
        let (files, _downloads) = serve_once("200 OK", "GIF89a");
        let body = format!(
            "data: {{\"type\":\"image_generation.completed\",\"url\":\"{files}a.gif\"}}\n\ndata: [DONE]\n\n"
        );
        let status = "200 OK\r\ncontent-type: text/event-stream";
        let (url, _requests) = serve_once(status, &body);
        assert_eq!(picture(&events(&url, "gpt-image-2.6")), b"GIF89a");

        let remote = Url::parse("https://service.invalid/v1/images/generations").unwrap();
        let refused = block_on(download("http://127.0.0.1:1/a.png", &remote, false));
        assert!(refused.unwrap_err().reason.contains("不安全"));
    }

    #[test]
    fn keeps_every_image_of_a_request() {
        let image = BASE64_STANDARD.encode(PNG);
        let event =
            format!("data: {{\"type\":\"image_edit.completed\",\"b64_json\":\"{image}\"}}\n\n");
        let status = "200 OK\r\ncontent-type: text/event-stream";
        let (url, _requests) = serve_once(status, &event.repeat(3));
        assert_eq!(events(&url, "gpt-image-2.6-flare").len(), 4);

        let body = format!(r#"{{"data":[{{"b64_json":"{image}"}},{{"b64_json":"{image}"}}]}}"#);
        let (url, _requests) = serve_once("200 OK", &body);
        assert_eq!(events(&url, "gpt-image-2").len(), 3);
    }

    #[test]
    fn sends_only_what_the_model_supports() {
        let mut drawing = Drawing::new("猫");
        drawing.ratio = Ratio::Sides(16, 9);
        drawing.scale = nova_core::Scale::Quad;
        drawing.count = 20;
        drawing.quality = Quality::Highest;
        drawing.backdrop = Backdrop::Transparent;
        drawing.format = Some(ImageKind::Jpeg);
        drawing.compression = Some(60);
        let body = |model: &str| {
            let fields = fields(model, &drawing).into_iter();
            Value::Object(fields.map(|(name, value)| (name.into(), value)).collect())
        };
        assert_eq!(
            body("gpt-image-2.6-flare"),
            json!({ "model": "gpt-image-2.6-flare", "prompt": "猫", "n": 10, "size": "3840x2160",
                "quality": "max", "output_format": "jpeg", "output_compression": 60, "stream": true })
        );
        assert_eq!(
            body("gpt-image-2.6"),
            json!({ "model": "gpt-image-2.6", "prompt": "猫", "n": 10, "size": "3840x2160",
                "background": "transparent", "stream": true })
        );
        assert_eq!(
            body("some-painter"),
            json!({ "model": "some-painter", "prompt": "猫", "n": 1 })
        );
    }

    #[test]
    fn edits_send_the_pictures_and_a_mask() {
        let mut png = Cursor::new(Vec::new());
        let blank = RgbaImage::from_pixel(20, 10, Rgba([9, 9, 9, 255]));
        blank.write_to(&mut png, ImageFormat::Png).unwrap();
        let picture = Picture {
            kind: ImageKind::Png,
            data: png.into_inner().into(),
        };
        let area = Area {
            left: 0.5,
            top: 0.,
            width: 0.5,
            height: 0.5,
        };
        let mask = image::load_from_memory(&mask(&picture, area).unwrap()).unwrap();
        let mask = mask.to_rgba8();
        assert_eq!(mask.dimensions(), (20, 10));
        let alpha = |x, y| mask.get_pixel(x, y).0[3];
        assert_eq!((alpha(9, 0), alpha(10, 4), alpha(10, 5)), (255, 0, 255));

        let body = format!(
            r#"{{"data":[{{"b64_json":"{}"}}]}}"#,
            BASE64_STANDARD.encode(PNG)
        );
        let (url, requests) = serve_once("200 OK", &body);
        let mut drawing = Drawing::new("戴上帽子");
        drawing.pictures = vec![picture.clone(), picture];
        drawing.area = Some(area);
        let config = config(&url, "gpt-image-2.6-flare");
        let events: Vec<_> = block_on(draw_with(config, drawing.clone()).collect());
        assert_eq!(super::tests::picture(&events), PNG);
        let request = requests.recv().unwrap();
        assert!(request.starts_with("POST /v1/images/edits "), "{request}");
        assert_eq!(request.matches("name=\"image[]\"").count(), 2);
        assert!(request.contains("name=\"mask\"; filename=\"mask.png\""));
        assert!(request.contains("戴上帽子"));

        let refused: Vec<_> =
            block_on(draw_with(super::tests::config(&url, "dall-e-3"), drawing).collect());
        assert!(
            matches!(&refused[..], [SessionEvent::Failed(reason)] if reason.contains("不能改图"))
        );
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
