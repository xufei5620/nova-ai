use std::{fmt, sync::Arc};

use crate::tr;

/// 各家接口都能接受的单张图片上限。
pub const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
/// 模型画出来的图片的上限。它不会再发给接口，只防止异常数据占满内存。
pub const MAX_GENERATED_BYTES: usize = 40 * 1024 * 1024;
pub const MAX_TEXT_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl ImageKind {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Gif => "gif",
            Self::Webp => "webp",
        }
    }

    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }

    pub fn from_mime(mime: &str) -> Option<Self> {
        [Self::Png, Self::Jpeg, Self::Gif, Self::Webp]
            .into_iter()
            .find(|kind| kind.mime() == mime)
    }

    /// 看文件内容，不看扩展名。
    /// 按文件开头的几个字节判断，不看文件名。
    pub fn detect(bytes: &[u8]) -> Option<Self> {
        match bytes {
            [0x89, b'P', b'N', b'G', ..] => Some(Self::Png),
            [0xff, 0xd8, 0xff, ..] => Some(Self::Jpeg),
            [b'G', b'I', b'F', b'8', ..] => Some(Self::Gif),
            [
                b'R',
                b'I',
                b'F',
                b'F',
                _,
                _,
                _,
                _,
                b'W',
                b'E',
                b'B',
                b'P',
                ..,
            ] => Some(Self::Webp),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachmentContent {
    Text(Arc<str>),
    Image(ImageKind, Arc<[u8]>),
    Document(Arc<Document>),
    /// 可以编辑的矢量图，标准的 SVG 文字。
    Figure(Arc<str>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentKind {
    Pdf,
    Word,
    Sheet,
    Slides,
    /// 很长的文本文件。
    Text,
}

/// 已经在本机读完的文档。很长时不会整份发给模型，由模型按需要查。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    pub kind: DocumentKind,
    /// 全部文字，标明了页、工作表或幻灯片。
    pub text: String,
    /// 页数、幻灯片数或表格的行数。
    pub count: u32,
    /// 其中有多少页是从图片里认出来的。
    pub recognized: u32,
    /// 扫描页的样子，给能看图的模型。
    pub images: Vec<PageImage>,
    /// 极大的文件没有读完时的说明。
    pub notice: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageImage {
    /// 从 1 开始。
    pub page: u32,
    /// JPEG。
    pub data: Arc<[u8]>,
}

impl Document {
    /// 显示在文件名下面的一行。
    pub fn summary(&self) -> String {
        let count = self.count;
        let size = match self.kind {
            DocumentKind::Pdf => format!("{count} {}", tr("页", "pages")),
            DocumentKind::Sheet => format!("{count} {}", tr("行", "rows")),
            DocumentKind::Slides => format!("{count} {}", tr("张幻灯片", "slides")),
            DocumentKind::Word | DocumentKind::Text => {
                format!("{} {}", self.text.chars().count(), tr("字", "characters"))
            }
        };
        let kind = match self.kind {
            DocumentKind::Pdf if self.recognized * 2 > count => tr("扫描件", "Scan"),
            DocumentKind::Pdf => "PDF",
            DocumentKind::Word => "Word",
            DocumentKind::Sheet => tr("表格", "Spreadsheet"),
            DocumentKind::Slides => "PPT",
            DocumentKind::Text => tr("文本", "Text"),
        };
        let mut summary = format!("{kind} · {size}");
        if self.kind == DocumentKind::Pdf && self.recognized > 0 && self.recognized * 2 <= count {
            let scanned = tr("页为扫描", "scanned");
            summary.push_str(&format!(" · {} {scanned}", self.recognized));
        }
        if let Some(notice) = &self.notice {
            summary.push_str(&format!(" · {notice}"));
        }
        summary
    }

    /// 存进数据库的样子：几个数字和长度在前，内容依次排在后面。
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = vec![self.kind as u8];
        let number = |bytes: &mut Vec<u8>, value: u32| bytes.extend(value.to_le_bytes());
        let block = |bytes: &mut Vec<u8>, data: &[u8]| {
            number(bytes, data.len() as u32);
            bytes.extend(data);
        };
        number(&mut bytes, self.count);
        number(&mut bytes, self.recognized);
        block(&mut bytes, self.text.as_bytes());
        block(
            &mut bytes,
            self.notice.as_deref().unwrap_or_default().as_bytes(),
        );
        for image in &self.images {
            number(&mut bytes, image.page);
            block(&mut bytes, &image.data);
        }
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (kind, mut rest) = bytes.split_first()?;
        let kind = match kind {
            0 => DocumentKind::Pdf,
            1 => DocumentKind::Word,
            2 => DocumentKind::Sheet,
            3 => DocumentKind::Slides,
            4 => DocumentKind::Text,
            _ => return None,
        };
        let (count, recognized) = (take_number(&mut rest)?, take_number(&mut rest)?);
        let text = String::from_utf8(take_block(&mut rest)?.into()).ok()?;
        let notice = String::from_utf8(take_block(&mut rest)?.into()).ok()?;
        let mut images = Vec::new();
        while !rest.is_empty() {
            images.push(PageImage {
                page: take_number(&mut rest)?,
                data: take_block(&mut rest)?.into(),
            });
        }
        Some(Self {
            kind,
            text,
            count,
            recognized,
            images,
            notice: (!notice.is_empty()).then_some(notice),
        })
    }
}

fn take_number(bytes: &mut &[u8]) -> Option<u32> {
    let (number, rest) = bytes.split_first_chunk()?;
    *bytes = rest;
    Some(u32::from_le_bytes(*number))
}

fn take_block<'a>(bytes: &mut &'a [u8]) -> Option<&'a [u8]> {
    let length = take_number(bytes)? as usize;
    let (block, rest) = bytes.split_at_checked(length)?;
    *bytes = rest;
    Some(block)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    pub name: String,
    pub content: AttachmentContent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentError {
    TooLarge,
    Unsupported,
}

impl fmt::Display for AttachmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooLarge => tr(
                "文件太大：图片最多 5 MB，其他文件最多 50 MB",
                "File too large: images up to 5 MB, other files up to 50 MB",
            ),
            Self::Unsupported => tr(
                "只支持 PDF、Word、Excel、PPT、PNG、JPEG、GIF、WebP 图片和文本文件",
                "Only PDF, Word, Excel, PowerPoint, PNG, JPEG, GIF, WebP and text files are supported",
            ),
        })
    }
}

impl std::error::Error for AttachmentError {}

impl Attachment {
    pub fn from_bytes(name: impl Into<String>, bytes: Vec<u8>) -> Result<Self, AttachmentError> {
        let content = if let Some(kind) = ImageKind::detect(&bytes) {
            if bytes.len() > MAX_IMAGE_BYTES {
                return Err(AttachmentError::TooLarge);
            }
            AttachmentContent::Image(kind, bytes.into())
        } else {
            let text = decode_text(&bytes).ok_or(AttachmentError::Unsupported)?;
            if bytes.len() > MAX_TEXT_BYTES {
                return Err(AttachmentError::TooLarge);
            }
            AttachmentContent::Text(text.into())
        };
        Ok(Self {
            name: name.into(),
            content,
        })
    }

    /// 模型画出来的图片。认不出格式时返回 `None`。
    pub fn generated(bytes: Vec<u8>) -> Option<Self> {
        let kind = ImageKind::detect(&bytes).filter(|_| bytes.len() <= MAX_GENERATED_BYTES)?;
        Some(Self {
            name: format!("nova.{}", kind.extension()),
            content: AttachmentContent::Image(kind, bytes.into()),
        })
    }
}

/// 识别 UTF-8、带 BOM 的 UTF-16，以及中文 Windows 上常见的 GBK。
pub fn decode_text(bytes: &[u8]) -> Option<String> {
    let (encoding, bytes) = match encoding_rs::Encoding::for_bom(bytes) {
        Some((encoding, len)) => (encoding, &bytes[len..]),
        None if bytes.contains(&0) => return None,
        None if std::str::from_utf8(bytes).is_ok() => (encoding_rs::UTF_8, bytes),
        None => (encoding_rs::GBK, bytes),
    };
    encoding
        .decode_without_bom_handling_and_without_replacement(bytes)
        .map(|text| text.into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(bytes: &[u8]) -> Option<String> {
        match Attachment::from_bytes("a", bytes.to_vec()).ok()?.content {
            AttachmentContent::Text(text) => Some(text.to_string()),
            _ => None,
        }
    }

    #[test]
    fn decodes_common_text_encodings() {
        assert_eq!(text("你好".as_bytes()).unwrap(), "你好");
        assert_eq!(text(&[0xc4, 0xe3, 0xba, 0xc3]).unwrap(), "你好", "GBK");
        assert_eq!(text(&[0xff, 0xfe, 0x60, 0x4f]).unwrap(), "你", "UTF-16");
        assert_eq!(text(b"\xef\xbb\xbfa").unwrap(), "a", "去掉 BOM");
        assert_eq!(text(b"MZ\0\x01"), None, "二进制文件");
    }

    #[test]
    fn documents_survive_saving() {
        let document = Document {
            kind: DocumentKind::Pdf,
            text: "[第 1 页]\n合同".into(),
            count: 2,
            recognized: 1,
            images: vec![PageImage {
                page: 2,
                data: [1, 2, 3].as_slice().into(),
            }],
            notice: None,
        };
        let bytes = document.encode();
        assert_eq!(Document::decode(&bytes), Some(document.clone()));
        assert_eq!(Document::decode(&bytes[..bytes.len() - 1]), None);
        assert_eq!(document.summary(), "PDF · 2 页 · 1 页为扫描");
    }

    #[test]
    fn detects_images_and_limits_size() {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let image = Attachment::from_bytes("x.txt", png.clone()).unwrap();
        assert!(matches!(
            image.content,
            AttachmentContent::Image(ImageKind::Png, _)
        ));
        png.resize(MAX_IMAGE_BYTES + 1, 0);
        assert_eq!(
            Attachment::from_bytes("x", png),
            Err(AttachmentError::TooLarge)
        );
        assert_eq!(
            Attachment::from_bytes("x", vec![b'a'; MAX_TEXT_BYTES + 1]),
            Err(AttachmentError::TooLarge)
        );
    }
}
