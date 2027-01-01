//! 附件的读取和显示。

use std::{collections::HashMap, path::PathBuf, sync::Arc};

use gpui_kit::{component::ActiveTheme as _, prelude::*, *};
use nova_core::{Attachment, AttachmentContent, AttachmentError, ImageKind, MAX_IMAGE_BYTES, tr};

/// 还没读取的附件。
pub enum Source {
    File(PathBuf),
    Pasted(Image),
}

impl Source {
    /// 在后台线程上调用：读文件和转换截图都可能较慢。
    pub fn load(self) -> Result<Attachment, String> {
        match self {
            Self::File(path) => read_file(path),
            Self::Pasted(image) => {
                let name = tr("粘贴的图片", "Pasted image");
                // Windows 截图在剪贴板里是 BMP，各家接口都不接受。
                let bytes = if image.format == ImageFormat::Bmp {
                    bmp_to_png(&image.bytes).ok_or(AttachmentError::Unsupported)
                } else {
                    Ok(image.bytes)
                };
                bytes
                    .and_then(|bytes| Attachment::from_bytes(name, bytes))
                    .map_err(|error| format!("{name}: {error}"))
            }
        }
    }
}

/// 先看大小，避免把很大的文件读进内存。
fn read_file(path: PathBuf) -> Result<Attachment, String> {
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into(),
    );
    let read = || {
        let size = std::fs::metadata(&path).map_err(|e| e.to_string())?.len();
        if size > MAX_IMAGE_BYTES as u64 {
            return Err(AttachmentError::TooLarge.to_string());
        }
        let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
        Attachment::from_bytes(name.clone(), bytes).map_err(|e| e.to_string())
    };
    read().map_err(|error| format!("{name}: {error}"))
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

/// 已经转换好的图片。以数据地址为键；同时持有数据，地址不会被重用。
#[derive(Default)]
pub struct ImageCache(HashMap<usize, Cached>);

struct Cached {
    data: Arc<[u8]>,
    image: Arc<Image>,
    /// 生成的图片显示多大。
    shown: Option<Size<Pixels>>,
}

/// 生成的图片在对话里最大显示这么大。
const DRAWN: f32 = 480.;

impl ImageCache {
    fn get(&mut self, kind: ImageKind, data: &Arc<[u8]>) -> &mut Cached {
        let format = match kind {
            ImageKind::Png => ImageFormat::Png,
            ImageKind::Jpeg => ImageFormat::Jpeg,
            ImageKind::Gif => ImageFormat::Gif,
            ImageKind::Webp => ImageFormat::Webp,
        };
        self.0.entry(data.as_ptr() as usize).or_insert_with(|| {
            let image = Image::from_bytes(format, data.to_vec());
            Cached {
                data: data.clone(),
                image: Arc::new(image),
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
                img(cached.image.clone())
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            )
    }

    /// 放进剪贴板用的图片。
    pub fn image(&mut self, kind: ImageKind, data: &Arc<[u8]>) -> Arc<Image> {
        self.get(kind, data).image.clone()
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
                    img(self.image(*kind, data))
                        .size_full()
                        .object_fit(if small {
                            ObjectFit::Cover
                        } else {
                            ObjectFit::Contain
                        }),
                )
            }
            AttachmentContent::Text(_) => frame.max_w(px(240.)).px_3().py_2().text_sm().child(
                div()
                    .truncate()
                    .child(SharedString::from(attachment.name.clone())),
            ),
        }
    }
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
    use gpui_kit::{ClipboardItem, Image, ImageFormat};
    use nova_core::{AttachmentContent, ImageKind};

    use super::from_clipboard;

    #[test]
    fn pasted_screenshots_become_png() {
        let mut bmp = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(2, 2)
            .write_to(&mut bmp, image::ImageFormat::Bmp)
            .unwrap();
        let image = Image::from_bytes(ImageFormat::Bmp, bmp.into_inner());
        let item = ClipboardItem::new_image(&image);
        let source = from_clipboard(&item).unwrap().remove(0);
        let attachment = source.load().unwrap();
        assert!(matches!(
            attachment.content,
            AttachmentContent::Image(ImageKind::Png, _)
        ));
        let text = ClipboardItem::new_string("文字".into());
        assert!(from_clipboard(&text).is_none());
    }
}
