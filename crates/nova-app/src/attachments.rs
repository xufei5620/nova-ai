//! 附件的读取和显示。

use std::{
    collections::HashMap,
    fs::File,
    io::{self, Read as _},
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui_kit::{component::ActiveTheme as _, prelude::*, *};
use nova_core::{Attachment, AttachmentContent, AttachmentError, ImageKind, MAX_IMAGE_BYTES, tr};
use nova_documents::{HEAD_BYTES, ReadError, is_document};

/// 还没读取的附件。
pub enum Source {
    File(PathBuf),
    Pasted(Image),
}

/// 读好的附件。
pub struct Loaded {
    pub attachment: Attachment,
    /// 文档没有读全时的说明。
    pub notice: Option<String>,
}

impl From<Attachment> for Loaded {
    fn from(attachment: Attachment) -> Self {
        Self {
            attachment,
            notice: None,
        }
    }
}

impl Source {
    /// 在后台线程上调用：转换截图较慢，很长的文档可能要几十秒。
    pub fn load(self) -> Result<Loaded, String> {
        match self {
            Self::File(path) => {
                let name = file_name(&path);
                read_file(&path, &name).map_err(|error| format!("{name}: {error}"))
            }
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
                    .map(Loaded::from)
                    .map_err(|error| format!("{name}: {error}"))
            }
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into(),
    )
}

/// 先看大小，避免把很大的文件读进内存。
fn read_file(path: &Path, name: &str) -> Result<Loaded, String> {
    let io = |error: io::Error| error.to_string();
    let mut file = File::open(path).map_err(io)?;
    let size = file.metadata().map_err(io)?.len();
    let mut bytes = Vec::new();
    let mut head = file.by_ref().take(HEAD_BYTES as u64);
    head.read_to_end(&mut bytes).map_err(io)?;
    if !is_document(&bytes) {
        if size > MAX_IMAGE_BYTES as u64 {
            return Err(AttachmentError::TooLarge.to_string());
        }
        file.read_to_end(&mut bytes).map_err(io)?;
        let attachment = Attachment::from_bytes(name, bytes).map_err(|e| e.to_string())?;
        return Ok(attachment.into());
    }
    if size > nova_documents::MAX_BYTES as u64 {
        return Err(ReadError::TooLarge.to_string());
    }
    file.read_to_end(&mut bytes).map_err(io)?;
    let document = nova_documents::read(bytes).map_err(|e| e.to_string())?;
    Ok(Loaded {
        attachment: Attachment {
            name: name.into(),
            content: AttachmentContent::Text(document.text.into()),
        },
        notice: document.notice.map(|notice| format!("{name}: {notice}")),
    })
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

/// 已经转换好的图片。以数据地址为键；同时持有数据，地址不会被重用。
#[derive(Default)]
pub struct ImageCache(HashMap<usize, (Arc<[u8]>, Arc<Image>)>);

impl ImageCache {
    fn get(&mut self, kind: ImageKind, data: &Arc<[u8]>) -> Arc<Image> {
        let format = match kind {
            ImageKind::Png => ImageFormat::Png,
            ImageKind::Jpeg => ImageFormat::Jpeg,
            ImageKind::Gif => ImageFormat::Gif,
            ImageKind::Webp => ImageFormat::Webp,
        };
        self.0
            .entry(data.as_ptr() as usize)
            .or_insert_with(|| {
                let image = Image::from_bytes(format, data.to_vec());
                (data.clone(), Arc::new(image))
            })
            .1
            .clone()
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
                    img(self.get(*kind, data)).size_full().object_fit(if small {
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
        let attachment = source.load().unwrap().attachment;
        assert!(matches!(
            attachment.content,
            AttachmentContent::Image(ImageKind::Png, _)
        ));
        let text = ClipboardItem::new_string("文字".into());
        assert!(from_clipboard(&text).is_none());
    }
}
