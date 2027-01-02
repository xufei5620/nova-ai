//! 按描述画图和改图：OpenAI 兼容的 Images 接口。

use std::{io::Cursor, time::Duration};

use base64::{Engine as _, prelude::BASE64_STANDARD};
use futures_util::future::join_all;
use image::{ImageFormat, ImageReader};
use nova_core::{
    Area, Attachment, Backdrop, Drawing, EventSender, EventStream, ImageKind, MAX_GENERATED_BYTES,
    Picture, Quality, Ratio, Scale, SessionEvent, Shape, tr,
};
use reqwest::{
    RequestBuilder, Response, Url,
    header::CONTENT_TYPE,
    multipart::{Form, Part},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    http::{ApiError, ProviderConfig, describe_status, stream, unreadable},
    route::{RequestError, Route},
    sse::SseDecoder,
};

/// 两段数据之间的最长等待。复杂的图要画好几分钟，中间没有任何数据。
const DRAW_TIMEOUT: Duration = Duration::from_secs(600);
/// 图片没取下来时，隔多久再试一次。
const DOWNLOAD_PAUSE: Duration = Duration::from_secs(2);
/// 回复正文的上限：图片用 base64 编码后大三分之一，流式时还带着别的事件。
const MAX_BODY: usize = MAX_GENERATED_BYTES * 2;
/// 能圈出一块的图最大的像素数，防止异常的图片占满内存。
const MAX_MARKED_PIXELS: u64 = 64_000_000;
/// 画了红框的图最长的一边。
const MARKED_SIDE: u32 = 1024;

/// 方形、横图和竖图。
const SIMPLE: &[Ratio] = &[
    Ratio::Auto,
    Ratio::Sides(1, 1),
    Ratio::Sides(2, 3),
    Ratio::Sides(3, 2),
];
/// 除了 21:9 以外的比例。
const COMMON: &[Ratio] = Ratio::ALL.split_at(Ratio::ALL.len() - 1).0;

/// 一个画图模型能用哪些设置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrawingOptions {
    /// 能选的比例。只有自动时，比例由模型按描述决定。
    pub ratios: &'static [Ratio],
    /// 能选 2K 和 4K。
    pub scales: bool,
    /// 输出正好是 [`nova_core::Scale::pixels`] 说的像素。
    pub exact: bool,
    /// 一次最多画几张。
    pub count: u32,
    pub quality: bool,
    pub backdrop: bool,
    /// 能选文件格式和压缩质量。
    pub format: bool,
    /// 最多放几张参考图。为 0 时不能改图。
    pub pictures: usize,
    /// 能圈出一块只改那里。
    pub area: bool,
}

impl DrawingOptions {
    /// 接口不说明模型支持什么，只能按名称判断。
    pub fn of(model: &str) -> Self {
        let model = model.to_lowercase();
        let basic = Self {
            ratios: SIMPLE,
            scales: false,
            exact: true,
            count: 1,
            quality: false,
            backdrop: false,
            format: false,
            pictures: 0,
            area: false,
        };
        let all = Self {
            ratios: &Ratio::ALL,
            scales: true,
            exact: true,
            count: 10,
            quality: true,
            backdrop: true,
            format: true,
            pictures: 16,
            area: true,
        };
        match Family::of(&model) {
            // 第一代只有三种尺寸，其余设置都有。
            Family::Gpt if model.contains("gpt-image-1") => Self {
                ratios: SIMPLE,
                scales: false,
                ..all
            },
            Family::Gpt => {
                // 不带后缀的型号忽略质量和格式，总是返回 PNG。
                let full = ["sunburst", "flare"]
                    .iter()
                    .any(|kind| model.contains(kind));
                Self {
                    quality: full,
                    format: full,
                    ..all
                }
            }
            Family::Gemini => {
                let old = model.contains("2.5") || model == "nano-banana";
                Self {
                    ratios: &Ratio::ALL,
                    scales: !old && !model.contains("lite"),
                    exact: false,
                    count: MAX_TOGETHER,
                    pictures: if old { 3 } else { 14 },
                    ..basic
                }
            }
            // 兼容接口常常不转发 Grok 的比例，改图时还会丢掉原图，所以都不提供。
            Family::Grok => Self {
                ratios: &[Ratio::Auto],
                exact: false,
                count: 10,
                ..basic
            },
            Family::Jimeng => Self {
                ratios: COMMON,
                exact: false,
                count: MAX_TOGETHER,
                ..basic
            },
            Family::Other => basic,
        }
    }
}

/// 一次只能画一张的模型，同时发几个请求来画多张。
const MAX_TOGETHER: u32 = 4;

/// 写法不一样的几类画图模型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Family {
    /// GPT Image 系列。它支持流式：接口先应答再画，不容易被中间的网关当成超时断开。
    Gpt,
    /// Gemini 自己画图的模型，也叫 Nano Banana。它们走聊天接口。
    Gemini,
    /// Grok Imagine 的图片模型。
    Grok,
    /// 即梦的图片模型。
    Jimeng,
    Other,
}

impl Family {
    pub(crate) fn of(model: &str) -> Self {
        let model = model.to_lowercase();
        let has = |words: &[&str]| words.iter().any(|word| model.contains(word));
        if has(&["gpt-image"]) {
            Self::Gpt
        } else if has(&["nano-banana"]) || (has(&["gemini"]) && has(&["image"])) {
            Self::Gemini
        } else if has(&["grok-imagine"]) && !has(&["video"]) {
            Self::Grok
        } else if has(&["jimeng"]) && !has(&["video", "vgfm", "t2v", "i2v"]) {
            Self::Jimeng
        } else {
            Self::Other
        }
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

/// 再取一次画好了但没取下来的图。`config` 是画它的接口。
pub fn fetch_drawn(config: ProviderConfig, link: String) -> EventStream {
    stream(|tx| async move { deliver(link, config.chat_endpoint(), config.is_direct(), &tx).await })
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
        let scale = if options.scales {
            drawing.scale
        } else {
            Default::default()
        };
        scale
            .pixels(drawing.ratio)
            .filter(|_| options.ratios.contains(&drawing.ratio))
    };
    if Family::of(model) == Family::Jimeng {
        // 它不认识 size。出图时会自动放大一倍，宽高离 512 太远容易画坏。
        if let Some((width, height)) = size {
            let long = width.max(height);
            let [width, height] = [width, height].map(|side| side * 512 / long);
            let extra = json!({ "width": width, "height": height });
            fields.push(("extra_fields", extra));
        }
        return fields;
    }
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
    if Family::of(model) == Family::Gpt {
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
    Ok(form)
}

fn file(name: String, kind: ImageKind, data: Vec<u8>) -> Result<Part, RequestError> {
    let part = Part::bytes(data).file_name(name);
    Ok(part.mime_str(kind.mime()).map_err(|_| unreadable())?)
}

/// 只改一块时，另外附一张画了红框的图，再用话说清楚位置。
///
/// 不用接口的遮罩：有的服务把它当成普通的图，圈出的地方会变成白块或黑块，改动还落在别处。
fn point_out(drawing: &Drawing, area: Area) -> Option<Drawing> {
    let picture = drawing.pictures.first()?;
    let marked = Picture {
        kind: ImageKind::Png,
        data: mark(picture, area)?.into(),
    };
    let percent = |value: f32| ((value.clamp(0., 1.) * 100.).round() as u32).to_string();
    let prompt = tr(
        "修改第一张图。第二张图是同一张图，用红框标出了要改的区域：从左边 {left}% 到 {right}%，从上边 {top}% 到 {bottom}%。只在这个区域里做下面的修改：\n{prompt}\n改动要和周围自然融合，区域外的画面、构图和比例保持原样。结果里不要出现红框。",
        "Edit the first image. The second image is the same one with a red box around the region to change: {left}% to {right}% from the left and {top}% to {bottom}% from the top. Make this change only inside that region:\n{prompt}\nBlend it in naturally. Keep everything outside the region, the composition and the proportions exactly as they are. Do not draw the red box in the result.",
    )
    .replace("{left}", &percent(area.left))
    .replace("{right}", &percent(area.left + area.width))
    .replace("{top}", &percent(area.top))
    .replace("{bottom}", &percent(area.top + area.height))
    .replace("{prompt}", &drawing.prompt);
    let mut drawing = Drawing {
        prompt,
        area: None,
        ..drawing.clone()
    };
    drawing.pictures.insert(1, marked);
    Some(drawing)
}

/// 在图上画出红框。只用来指位置，太大的图先缩小。
fn mark(picture: &Picture, area: Area) -> Option<Vec<u8>> {
    let reader = || ImageReader::new(Cursor::new(&picture.data)).with_guessed_format();
    let (width, height) = reader().ok()?.into_dimensions().ok()?;
    if u64::from(width) * u64::from(height) > MAX_MARKED_PIXELS {
        return None;
    }
    let image = reader().ok()?.decode().ok()?;
    let image = match width.max(height) > MARKED_SIDE {
        true => image.thumbnail(MARKED_SIDE, MARKED_SIDE),
        false => image,
    };
    let mut image = image.into_rgb8();
    let (width, height) = image.dimensions();
    let line = (width.max(height) / 170).max(2);
    let at = |value: f32, size: u32| (value.clamp(0., 1.) * size as f32).round() as u32;
    let (left, right) = (at(area.left, width), at(area.left + area.width, width));
    let (top, bottom) = (at(area.top, height), at(area.top + area.height, height));
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        let inside = (left..right).contains(&x) && (top..bottom).contains(&y);
        let edge = x < left + line || x + line >= right || y < top + line || y + line >= bottom;
        if inside && edge {
            pixel.0 = [255, 0, 0];
        }
    }
    let mut png = Cursor::new(Vec::new());
    image.write_to(&mut png, ImageFormat::Png).ok()?;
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
        return Err(error.reason());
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
    let options = DrawingOptions::of(config.model());
    if drawing.pictures.len() > options.pictures {
        return Err(match options.pictures {
            0 => tr(
                "这个模型不能改图，请换一个模型",
                "This model cannot edit images. Choose another one",
            )
            .into(),
            most => tr(
                "这个模型最多放 {n} 张图",
                "This model takes at most {n} pictures",
            )
            .replace("{n}", &most.to_string())
            .into(),
        });
    }
    if drawing.area.is_some() && !options.area {
        return Err(tr(
            "这个模型不能只改圈出的地方，请换一个模型",
            "This model cannot edit only the marked area. Choose another one",
        )
        .into());
    }
    let pointed = match drawing.area {
        Some(area) => Some(point_out(drawing, area).ok_or_else(|| {
            tr(
                "这张图打不开，不能只改一块",
                "This image cannot be opened, so a part of it cannot be edited",
            )
        })?),
        None => None,
    };
    let drawing = pointed.as_ref().unwrap_or(drawing);
    if !matches!(Family::of(config.model()), Family::Gemini | Family::Jimeng) {
        return request(config, drawing, tx).await;
    }
    // 一次只画一张，要几张就同时发几个请求。有一张没成也不影响别的。
    let count = drawing.count.clamp(1, options.count);
    let one = Drawing {
        count: 1,
        ..drawing.clone()
    };
    let all = join_all((0..count).map(|_| request(config, &one, tx))).await;
    all.into_iter().collect()
}

/// Gemini 的画图模型走聊天接口，比例和尺寸放在它自己的字段里。
fn chat_body(model: &str, drawing: &Drawing) -> Value {
    let pictures = drawing.pictures.iter().map(|picture| {
        let data = BASE64_STANDARD.encode(&picture.data);
        let url = format!("data:{};base64,{data}", picture.kind.mime());
        json!({ "type": "image_url", "image_url": { "url": url } })
    });
    let text = json!({ "type": "text", "text": drawing.prompt });
    let content: Vec<Value> = pictures.chain([text]).collect();
    let mut image = serde_json::Map::new();
    if let Ratio::Sides(..) = drawing.ratio {
        image.insert("aspect_ratio".into(), drawing.ratio.label().into());
    }
    if DrawingOptions::of(model).scales {
        let size = match drawing.scale {
            Scale::Standard => "1K",
            Scale::Double => "2K",
            Scale::Quad => "4K",
        };
        image.insert("image_size".into(), size.into());
    }
    let mut body = json!({
        "model": model,
        "messages": [{ "role": "user", "content": content }],
        "stream": true,
    });
    if !image.is_empty() {
        body["extra_body"] = json!({ "google": { "image_config": image } });
    }
    body
}

/// 聊天回复里的一段。
#[derive(Deserialize)]
struct Chunk {
    #[serde(default)]
    choices: Vec<Choice>,
    error: Option<ApiError>,
}

#[derive(Deserialize)]
struct Choice {
    /// 流式时是 `delta`，一次性返回时是 `message`。
    #[serde(alias = "message")]
    delta: Option<Said>,
}

#[derive(Deserialize)]
struct Said {
    content: Option<String>,
}

fn said(data: &str) -> Result<String, String> {
    let chunk: Chunk = serde_json::from_str(data).map_err(|_| unreadable())?;
    if let Some(error) = chunk.error {
        return Err(error.reason());
    }
    let said = chunk.choices.into_iter().filter_map(|choice| choice.delta);
    Ok(said.filter_map(|said| said.content).collect())
}

/// 把 Markdown 里的图片和别的文字分开。
fn split_pictures(text: &str) -> (Vec<Found>, String) {
    let (mut found, mut words) = (Vec::new(), String::new());
    let mut rest = text;
    while let Some(start) = rest.find("![") {
        let Some((link, end)) = rest[start..].find("](").and_then(|open| {
            let from = start + open + 2;
            let to = from + rest[from..].find(')')?;
            Some((&rest[from..to], to + 1))
        }) else {
            break;
        };
        words.push_str(&rest[..start]);
        found.push(Found::Link(link.into()));
        rest = &rest[end..];
    }
    words.push_str(rest);
    (found, words.trim().into())
}

async fn request(
    config: &ProviderConfig,
    drawing: &Drawing,
    tx: &EventSender,
) -> Result<(), RequestError> {
    let chat = Family::of(config.model()) == Family::Gemini;
    let edit = !drawing.pictures.is_empty();
    let path = match (chat, edit) {
        (true, _) => "/chat/completions",
        (_, true) => "/images/edits",
        _ => "/images/generations",
    };
    let no_images = || tr("这个接口不能画图", "This service cannot draw");
    let url = config.sibling(path).ok_or_else(no_images)?;
    let route = Route::patient(&url, config.is_direct(), DRAW_TIMEOUT)?;
    let request = route.client.post(url.clone()).bearer_auth(config.api_key());
    let request: RequestBuilder = if chat {
        request.json(&chat_body(config.model(), drawing))
    } else if edit {
        request.multipart(form(fields(config.model(), drawing), drawing)?)
    } else {
        let body = fields(config.model(), drawing).into_iter();
        let body = body.map(|(name, value)| (name.into(), value));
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
    // 有一张没取下来也接着取别的，最后再说原因。
    let mut lost = None;
    // 聊天接口的回复，收完才能认出里面的图片。
    let mut text = String::new();
    let mut show = async |found: Vec<Found>| -> Result<(), RequestError> {
        for found in found {
            let bytes = match found {
                Found::Encoded(text) => decode(&text),
                Found::Link(link) if link.starts_with("data:") => decode(&link),
                Found::Link(link) => {
                    drawn += 1;
                    if let Err(error) = deliver(link, &url, config.is_direct(), tx).await {
                        lost.get_or_insert(error);
                    }
                    continue;
                }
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
                if data == "[DONE]" {
                    continue;
                }
                if chat {
                    text.push_str(&said(&data)?);
                } else {
                    show(parse(&data)?).await?;
                }
            }
        }
    } else {
        let body = read(response, &route, limit).await?;
        let body = String::from_utf8_lossy(&body);
        if chat {
            text = said(&body)?;
        } else {
            show(parse(&body)?).await?;
        }
    }
    let (found, words) = split_pictures(&text);
    show(found).await?;
    if let Some(error) = lost {
        return Err(error);
    }
    if drawn == 0 && !words.is_empty() {
        // 模型不肯画时会说原因。
        return Err(words.chars().take(300).collect::<String>().into());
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

/// 没取下来的原因。
struct Lost {
    error: RequestError,
    /// 链接还有效，可以再取。
    again: bool,
}

impl<T: Into<RequestError>> From<T> for Lost {
    fn from(error: T) -> Self {
        Self {
            error: error.into(),
            again: false,
        }
    }
}

/// 取下图片并发出去。网络一时不通时多试一次。
async fn deliver(
    link: String,
    service: &Url,
    direct: bool,
    tx: &EventSender,
) -> Result<(), RequestError> {
    let mut result = download(&link, service, direct).await;
    if matches!(&result, Err(lost) if lost.again) {
        tokio::time::sleep(DOWNLOAD_PAUSE).await;
        result = download(&link, service, direct).await;
    }
    match result {
        Ok(data) => {
            let image = Attachment::generated(data).ok_or_else(unreadable)?;
            let _ = tx.unbounded_send(SessionEvent::Attachment(image));
            Ok(())
        }
        Err(Lost { error, again }) => {
            if again {
                let reason = error.reason.clone();
                let _ = tx.unbounded_send(SessionEvent::Undelivered { link, reason });
            }
            Err(error)
        }
    }
}

/// 有的模型只给图片的链接，而且很快过期，所以马上下载。不带密钥，链接可能在别的网站。
async fn download(link: &str, service: &Url, direct: bool) -> Result<Vec<u8>, Lost> {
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
    let host = url.host_str().unwrap_or_default().to_string();
    let unreachable = |proxy| {
        Lost {
        error: RequestError {
            reason: tr(
                "图片画好了，但没能从 {host} 取下来。请检查网络或 VPN",
                "The image was drawn but could not be downloaded from {host}. Check your network or VPN",
            )
            .replace("{host}", &host),
            proxy,
        },
        again: true,
    }
    };
    let route = Route::to(&url, direct)?;
    let response = match route.client.get(url).send().await {
        Ok(response) => response,
        Err(error) => return Err(unreachable(route.explain(error).await.proxy)),
    };
    let status = response.status();
    if status.is_client_error() && !matches!(status.as_u16(), 408 | 429) {
        return Err(format!(
            "{} ({})",
            tr(
                "图片画好了，但下载链接已经失效",
                "The image was drawn but its download link no longer works"
            ),
            status.as_u16()
        )
        .into());
    }
    if !status.is_success() {
        return Err(unreachable(false));
    }
    let image = read(response, &route, MAX_GENERATED_BYTES).await;
    image.map_err(|error| unreachable(error.proxy))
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
    use crate::{
        Protocol,
        http::tests::{serve_each, serve_once},
    };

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
        assert!(refused.unwrap_err().error.reason.contains("不安全"));
    }

    #[test]
    fn a_picture_that_did_not_arrive_can_be_fetched_again() {
        let busy = ("503 Service Unavailable", "");
        let (files, downloads) = serve_each(&[busy, busy, ("200 OK", "GIF89a")]);
        let link = format!("{files}a.gif");
        let here = BASE64_STANDARD.encode(PNG);
        let body = format!(r#"{{"data":[{{"url":"{link}"}},{{"b64_json":"{here}"}}]}}"#);
        let (url, _requests) = serve_once("200 OK", &body);
        let lost = events(&url, "gpt-image-2.5");
        let [
            SessionEvent::Undelivered { link: kept, reason },
            SessionEvent::Attachment(_),
            SessionEvent::Failed(why),
        ] = &lost[..]
        else {
            panic!("意外事件 {lost:?}");
        };
        assert_eq!((kept, reason), (&link, why));
        assert!(reason.contains("127.0.0.1"), "{reason}");

        let again = block_on(fetch_drawn(config(&url, "gpt-image-2.5"), link).collect::<Vec<_>>());
        assert_eq!(picture(&again), b"GIF89a");
        assert_eq!(downloads.iter().count(), 3);

        // 链接过期了就没必要再取。
        let (files, downloads) = serve_once("404 Not Found", "");
        let gone = fetch_drawn(config(&url, "m"), format!("{files}a.gif"));
        let gone: Vec<_> = block_on(gone.collect());
        assert!(
            matches!(&gone[..], [SessionEvent::Failed(why)] if why.contains("404")),
            "{gone:?}"
        );
        assert_eq!(downloads.iter().count(), 1);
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
    fn draws_with_gemini_through_chat() {
        let image = BASE64_STANDARD.encode(PNG);
        let chunk = |text: &str| {
            let chunk = json!({ "choices": [{ "delta": { "content": text } }] });
            format!("data: {chunk}\n\n")
        };
        // 图片的文字可能分在两段里。
        let body = [
            chunk("好的"),
            chunk("![image](data:image/png;base"),
            chunk(&format!("64,{image})")),
            "data: [DONE]\n\n".into(),
        ];
        let status = "200 OK\r\ncontent-type: text/event-stream";
        let (url, requests) = serve_once(status, &body.concat());
        let mut drawing = Drawing::new("猫");
        drawing.ratio = Ratio::Sides(16, 9);
        drawing.scale = Scale::Double;
        drawing.pictures = vec![Picture {
            kind: ImageKind::Png,
            data: (*b"abc").into(),
        }];
        let found = draw_with(config(&url, "nano-banana-3"), drawing);
        assert_eq!(picture(&block_on(found.collect::<Vec<_>>())), PNG);
        let request = requests.recv().unwrap();
        assert!(
            request.starts_with("POST /v1/chat/completions "),
            "{request}"
        );
        let (_, body) = request.split_once("\r\n\r\n").unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(body).unwrap(),
            json!({ "model": "nano-banana-3", "stream": true,
                "messages": [{ "role": "user", "content": [
                    { "type": "image_url", "image_url": { "url": "data:image/png;base64,YWJj" } },
                    { "type": "text", "text": "猫" }] }],
                "extra_body": { "google": { "image_config":
                    { "aspect_ratio": "16:9", "image_size": "2K" } } } })
        );

        // 不肯画时，把模型说的原因给用户看。
        let (url, _requests) = serve_once(status, &chunk("这个不能画"));
        assert!(matches!(&events(&url, "gemini-3-pro-image")[..],
                [SessionEvent::Failed(reason)] if reason == "这个不能画"));
    }

    #[test]
    fn asks_several_times_for_models_that_draw_one() {
        let image = BASE64_STANDARD.encode(PNG);
        let good = format!(r#"{{"data":[{{"b64_json":"{image}"}}]}}"#);
        let bad = r#"{"error":{"message":"太忙了"}}"#;
        let (url, _requests) = serve_each(&[("200 OK", &good), ("200 OK", bad), ("200 OK", &good)]);
        let mut drawing = Drawing::new("猫");
        drawing.count = 3;
        let config = config(&url, "jimeng_high_aes_general_v21_L");
        let events: Vec<_> = block_on(draw_with(config, drawing).collect());
        let drawn = |event: &&SessionEvent| matches!(event, SessionEvent::Attachment(_));
        assert_eq!(events.iter().filter(drawn).count(), 2);
        assert!(matches!(&events[2..], [SessionEvent::Failed(reason)] if reason == "太忙了"));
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
            body("grok-imagine-image-2.0"),
            json!({ "model": "grok-imagine-image-2.0", "prompt": "猫", "n": 10 })
        );
        assert_eq!(
            body("jimeng_high_aes_general_v21_L")["extra_fields"],
            json!({ "width": 512, "height": 288 })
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
    fn edits_point_out_the_area() {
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
        let marked = image::load_from_memory(&mark(&picture, area).unwrap()).unwrap();
        let marked = marked.to_rgb8();
        assert_eq!(marked.dimensions(), (20, 10));
        let red = |x, y| marked.get_pixel(x, y).0 == [255, 0, 0];
        assert!(red(10, 0) && red(19, 4) && red(15, 1));
        assert!(!red(9, 0) && !red(10, 5) && !red(13, 2));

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
        assert_eq!(request.matches("name=\"image[]\"").count(), 3);
        assert!(!request.contains("name=\"mask\""));
        assert!(request.contains("戴上帽子") && request.contains("50%"));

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
