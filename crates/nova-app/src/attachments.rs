//! 附件的读取和显示。

use std::{
    collections::HashMap,
    fs::File,
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, Read as _},
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui_kit::{component::ActiveTheme as _, prelude::*, *};
use nova_core::{
    Attachment, AttachmentContent, AttachmentError, ImageKind, MAX_IMAGE_BYTES, Picture,
    decode_text, tr,
};
use nova_documents::{Control, HEAD_BYTES, ReadError, from_text, is_document};

/// 更长的文本按文档处理，模型需要哪部分再查。
const SHORT_TEXT: usize = 100 * 1024;

/// 还没读取的附件。
pub enum Source {
    File(PathBuf),
    Pasted(Image),
}

impl Source {
    pub fn name(&self) -> String {
        match self {
            Self::File(path) => file_name(path),
            Self::Pasted(_) => tr("粘贴的图片", "Pasted image").into(),
        }
    }

    /// 在后台线程上调用：转换截图较慢，扫描件一页要几秒。
    pub fn load(self, control: Control) -> Result<Attachment, String> {
        let name = self.name();
        let result = match self {
            Self::File(path) => read_file(&path, &name, control),
            Self::Pasted(image) => {
                // Windows 截图在剪贴板里是 BMP，各家接口都不接受。
                let bytes = if image.format == ImageFormat::Bmp {
                    bmp_to_png(&image.bytes).ok_or(AttachmentError::Unsupported)
                } else {
                    Ok(image.bytes)
                };
                bytes
                    .and_then(|bytes| Attachment::from_bytes(name.as_str(), bytes))
                    .map_err(|error| error.to_string())
            }
        };
        result.map_err(|error| format!("{name}: {error}"))
    }

    /// 读成参考图。在后台线程上调用。
    pub fn into_picture(self) -> Result<Picture, String> {
        match self {
            Self::File(path) => to_picture(&path),
            Self::Pasted(image) => {
                let bytes = match image.format {
                    ImageFormat::Bmp => bmp_to_png(&image.bytes),
                    _ => Some(image.bytes),
                };
                let failed = tr("粘贴的图片打不开", "The pasted picture cannot be opened");
                bytes.and_then(picture).ok_or_else(|| failed.into())
            }
        }
    }
}

/// 参考图的上限，画图接口最多收这么大。
const MAX_PICTURE_BYTES: u64 = 50 * 1024 * 1024;

/// 读一张图给画图或视频模型用。接口不收的格式转成 PNG。
pub fn to_picture(path: &Path) -> Result<Picture, String> {
    let name = file_name(path);
    let fail = |reason: &str| format!("{name}: {reason}");
    let size = path.metadata().map_err(|e| fail(&e.to_string()))?.len();
    if size > MAX_PICTURE_BYTES {
        return Err(fail(tr(
            "图片超过 50 MB",
            "The picture is larger than 50 MB",
        )));
    }
    let bytes = std::fs::read(path).map_err(|e| fail(&e.to_string()))?;
    picture(bytes).ok_or_else(|| {
        fail(tr(
            "打不开，请换成 PNG、JPEG 或 WebP 图片",
            "Cannot be opened. Use a PNG, JPEG or WebP picture",
        ))
    })
}

fn picture(bytes: Vec<u8>) -> Option<Picture> {
    let (kind, data) = match ImageKind::detect(&bytes) {
        Some(kind) if kind != ImageKind::Gif => (kind, bytes),
        _ => {
            let image = image::load_from_memory(&bytes).ok()?;
            let mut png = std::io::Cursor::new(Vec::new());
            image.write_to(&mut png, image::ImageFormat::Png).ok()?;
            (ImageKind::Png, png.into_inner())
        }
    };
    let data = data.into();
    Some(Picture { kind, data })
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into(),
    )
}

/// 先看大小，避免把很大的文件读进内存。
fn read_file(path: &Path, name: &str, control: Control) -> Result<Attachment, String> {
    let io = |error: io::Error| error.to_string();
    let mut file = File::open(path).map_err(io)?;
    let size = file.metadata().map_err(io)?.len();
    if size == 0 {
        return Err(tr("这是空文件", "This file is empty").into());
    }
    let mut bytes = Vec::new();
    let mut head = file.by_ref().take(HEAD_BYTES as u64);
    head.read_to_end(&mut bytes).map_err(io)?;
    let document = is_document(&bytes);
    if !document && should_be_document(name) {
        return Err(ReadError::Unreadable.to_string());
    }
    let head = Attachment::from_bytes(name, bytes.clone()).map(|head| head.content);
    let image = matches!(head, Ok(AttachmentContent::Image(..)));
    if image && size > MAX_IMAGE_BYTES as u64 {
        return Err(AttachmentError::TooLarge.to_string());
    }
    if size > nova_documents::MAX_BYTES as u64 {
        return Err(ReadError::TooLarge.to_string());
    }
    file.read_to_end(&mut bytes).map_err(io)?;
    let document = if document {
        nova_documents::read(bytes, control)
    } else if !image && (is_table(name) || bytes.len() > SHORT_TEXT) {
        let text = decode_text(&bytes).ok_or(AttachmentError::Unsupported);
        from_text(name, &text.map_err(|error| error.to_string())?)
    } else {
        return Attachment::from_bytes(name, bytes).map_err(|error| error.to_string());
    };
    Ok(Attachment {
        name: name.into(),
        content: AttachmentContent::Document(document.map_err(|e| e.to_string())?.into()),
    })
}

/// 扩展名是文档，内容却不是，说明文件坏了。
/// 旧的 .xls 不算：不少系统导出的其实是网页或文本，照样能读。
pub fn should_be_document(name: &str) -> bool {
    let name = name.to_lowercase();
    [".pdf", ".docx", ".xlsx", ".pptx", ".doc", ".ppt"]
        .iter()
        .any(|extension| name.ends_with(extension))
}

fn is_table(name: &str) -> bool {
    let name = name.to_lowercase();
    name.ends_with(".csv") || name.ends_with(".tsv")
}

/// 交给编程工具时，很长的文档写成临时文件，由它自己去读。
pub fn to_file(attachment: &Attachment) -> Option<PathBuf> {
    let AttachmentContent::Document(document) = &attachment.content else {
        return None;
    };
    if document.text.len() <= SHORT_TEXT {
        return None;
    }
    let folder = std::env::temp_dir().join(format!("nova-{}", uuid::Uuid::new_v4()));
    let path = folder.join(format!("{}.txt", attachment.name));
    std::fs::create_dir(&folder).ok()?;
    std::fs::write(&path, &document.text).ok()?;
    Some(path)
}

/// 能当图片看的文件。其他文件不读内容。
pub fn read_image(path: &Path) -> Option<Attachment> {
    let size = path.metadata().ok()?.len();
    let bytes = (size <= MAX_IMAGE_BYTES as u64).then(|| std::fs::read(path).ok())??;
    let attachment = Attachment::from_bytes(file_name(path), bytes).ok()?;
    matches!(attachment.content, AttachmentContent::Image(..)).then_some(attachment)
}

fn bmp_to_png(bytes: &[u8]) -> Option<Vec<u8>> {
    let image = image::load_from_memory_with_format(bytes, image::ImageFormat::Bmp).ok()?;
    let mut png = std::io::Cursor::new(Vec::new());
    // 截图没有透明度；有的程序把透明通道填成 0，保留它会得到全透明的图。
    image
        .into_rgb8()
        .write_to(&mut png, image::ImageFormat::Png)
        .ok()?;
    Some(png.into_inner())
}

/// 剪贴板里的图片和文件。同时有文字时按普通文字粘贴，例如从表格复制的内容。
pub fn from_clipboard(item: &ClipboardItem) -> Option<Vec<Source>> {
    let mut sources = Vec::new();
    for entry in item.entries() {
        match entry {
            ClipboardEntry::String(_) => return None,
            ClipboardEntry::Image(image) => sources.push(Source::Pasted(image.clone())),
            ClipboardEntry::ExternalPaths(files) => {
                sources.extend(files.paths().iter().cloned().map(Source::File))
            }
        }
    }
    (!sources.is_empty()).then_some(sources)
}

/// 对话里的图片。以数据地址为键；同时持有数据，地址不会被重用。
#[derive(Default)]
pub struct ImageCache(HashMap<usize, Cached>);

struct Cached {
    source: ImageSource,
    data: Arc<[u8]>,
    /// 生成的图片显示多大。
    shown: Option<Size<Pixels>>,
}

/// 生成的图片在对话里最大显示这么大。
const DRAWN: f32 = 480.;

/// 解码后最长的一边留这么多像素，够在两倍缩放的屏幕上清楚显示。
/// 手机照片原样解码一张要近 50 MB，翻完一个照片多的对话会占几 GB。
const DECODED: u32 = 960;

/// 原样的图片，放进剪贴板用。
pub fn to_image(kind: ImageKind, data: &[u8]) -> Image {
    let format = match kind {
        ImageKind::Png => ImageFormat::Png,
        ImageKind::Jpeg => ImageFormat::Jpeg,
        ImageKind::Gif => ImageFormat::Gif,
        ImageKind::Webp => ImageFormat::Webp,
    };
    Image::from_bytes(format, data.to_vec())
}

/// 在后台解码并缩小的图片。整个应用共用，同样的内容只解码一次。
#[derive(Clone)]
struct Shrunk {
    id: u64,
    kind: ImageKind,
    data: Arc<[u8]>,
}

impl Hash for Shrunk {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl Asset for Shrunk {
    type Source = Self;
    type Output = Result<Arc<RenderImage>, ImageCacheError>;

    fn load(source: Self, cx: &mut App) -> impl Future<Output = Self::Output> + Send + 'static {
        let svg = cx.svg_renderer();
        async move {
            let image = to_image(source.kind, &source.data).to_image_data(svg);
            let image = image.map_err(|error| ImageCacheError::Other(Arc::new(error)))?;
            Ok(shrink(&image).map_or(image, Arc::new))
        }
    }
}

/// 缩小到 [`DECODED`]。已经够小的和动图返回 `None`。
fn shrink(image: &RenderImage) -> Option<RenderImage> {
    let size = image.size(0);
    let (width, height) = (size.width.0 as u32, size.height.0 as u32);
    if image.frame_count() != 1 || width.max(height) <= DECODED {
        return None;
    }
    let pixels =
        image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(width, height, image.as_bytes(0)?)?;
    let scale = f64::from(DECODED) / f64::from(width.max(height));
    let scaled = |edge: u32| ((f64::from(edge) * scale).round() as u32).max(1);
    // 红蓝两个通道的先后不影响缩小。
    let small = image::imageops::thumbnail(&pixels, scaled(width), scaled(height));
    Some(RenderImage::new(vec![image::Frame::new(small)]))
}

impl ImageCache {
    fn get(&mut self, kind: ImageKind, data: &Arc<[u8]>) -> &mut Cached {
        self.0.entry(data.as_ptr() as usize).or_insert_with(|| {
            let mut hasher = DefaultHasher::new();
            data.hash(&mut hasher);
            let shrunk = Shrunk {
                id: hasher.finish(),
                kind,
                data: data.clone(),
            };
            let load =
                move |window: &mut Window, cx: &mut App| window.use_asset::<Shrunk>(&shrunk, cx);
            Cached {
                source: ImageSource::Custom(Arc::new(load)),
                data: data.clone(),
                shown: None,
            }
        })
    }

    /// 模型生成的图片，按原来的比例放大显示。先从文件头读出尺寸，解码完不会改变消息高度。
    pub fn drawn(&mut self, kind: ImageKind, data: &Arc<[u8]>, cx: &App) -> Div {
        let cached = self.get(kind, data);
        let shown = *cached.shown.get_or_insert_with(|| {
            let (width, height) = dimensions(&cached.data).unwrap_or((1, 1));
            let (width, height) = (width.max(1) as f32, height.max(1) as f32);
            let scale = DRAWN / width.max(height);
            size(px(width * scale), px(height * scale))
        });
        div()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .overflow_hidden()
            .max_w_full()
            .w(shown.width)
            .h(shown.height)
            .child(
                img(cached.source.clone())
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            )
    }

    /// 图片显示缩略图，文本显示文件名。大小固定，图片解码完不会改变消息高度。
    pub fn preview(&mut self, attachment: &Attachment, small: bool, cx: &App) -> Div {
        let frame = div()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .overflow_hidden();
        match &attachment.content {
            AttachmentContent::Image(kind, data) => {
                let (width, height) = if small { (56., 56.) } else { (240., 180.) };
                frame.w(px(width)).h(px(height)).child(
                    img(self.get(*kind, data).source.clone())
                        .size_full()
                        .object_fit(if small {
                            ObjectFit::Cover
                        } else {
                            ObjectFit::Contain
                        }),
                )
            }
            AttachmentContent::Text(_) | AttachmentContent::Figure(_) => {
                frame.child(card(&attachment.name, None, cx))
            }
            AttachmentContent::Document(document) => {
                frame.child(card(&attachment.name, Some(document.summary()), cx))
            }
        }
    }
}

/// 文件名，下面一行小字是概况或进度。
pub fn card(name: &str, detail: Option<String>, cx: &App) -> Div {
    let detail = detail.map(|detail| {
        let detail = div().truncate().child(SharedString::from(detail));
        detail.text_xs().text_color(cx.theme().muted_foreground)
    });
    div()
        .max_w(px(280.))
        .px_3()
        .py_2()
        .text_sm()
        .child(div().truncate().child(SharedString::from(name.to_string())))
        .children(detail)
}

fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

#[cfg(test)]
mod tests {
    use gpui_kit::{ClipboardItem, Image, ImageFormat, RenderImage};
    use nova_core::{AttachmentContent, ImageKind};

    use super::{Source, from_clipboard, shrink};

    #[test]
    fn broken_and_empty_files_are_refused() {
        let dir = std::env::temp_dir().join(format!("nova-broken-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, content, accepted) in [
            ("a.docx", "not a zip", false),
            ("a.pdf", "", false),
            ("a.txt", "", false),
            ("a.txt", "文字", true),
            ("a.xls", "<table></table>", true),
        ] {
            let path = dir.join(name);
            std::fs::write(&path, content).unwrap();
            let read = Source::File(path).load(Default::default());
            assert_eq!(read.is_ok(), accepted, "{name} {content}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn large_pictures_are_shrunk_for_display() {
        let image = |width, height| {
            let pixels = image::RgbaImage::from_pixel(width, height, image::Rgba([1, 2, 3, 255]));
            RenderImage::new(vec![image::Frame::new(pixels)])
        };
        let small = shrink(&image(4000, 3000)).unwrap();
        let size = small.size(0);
        assert_eq!((size.width.0, size.height.0), (960, 720));
        assert_eq!(small.as_bytes(0).unwrap()[..4], [1, 2, 3, 255]);
        assert!(shrink(&image(960, 10)).is_none());
        let line = shrink(&image(5000, 1)).unwrap().size(0);
        assert_eq!((line.width.0, line.height.0), (960, 1));
    }

    #[test]
    fn pasted_screenshots_become_png() {
        let mut bmp = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(2, 2)
            .write_to(&mut bmp, image::ImageFormat::Bmp)
            .unwrap();
        let image = Image::from_bytes(ImageFormat::Bmp, bmp.into_inner());
        let item = ClipboardItem::new_image(&image);
        let source = from_clipboard(&item).unwrap().remove(0);
        let attachment = source.load(Default::default()).unwrap();
        assert!(matches!(
            attachment.content,
            AttachmentContent::Image(ImageKind::Png, _)
        ));
        let text = ClipboardItem::new_string("文字".into());
        assert!(from_clipboard(&text).is_none());
    }
}
