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
    fn detect(bytes: &[u8]) -> Option<Self> {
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
                "文件太大：图片最多 5 MB，文本最多 512 KB",
                "File too large: images up to 5 MB, text up to 512 KB",
            ),
            Self::Unsupported => tr(
                "只支持 PNG、JPEG、GIF、WebP 图片和文本文件",
                "Only PNG, JPEG, GIF and WebP images and text files are supported",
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
fn decode_text(bytes: &[u8]) -> Option<String> {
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
            AttachmentContent::Image(..) => None,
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
