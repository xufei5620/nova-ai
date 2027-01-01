//! 在本机读出 PDF、Word、Excel 和 PPT 里的文字，不联网，也不需要安装 Office。

mod docx;
mod output;
mod package;
mod pdf;
mod pptx;
mod sheet;
mod walk;

use std::{fmt, sync::mpsc, thread, time::Duration};

use nova_core::{MAX_TEXT_BYTES, tr};

use output::Output;
use package::Package;
pub use pdf::pages as pdf_pages;

pub const MAX_BYTES: usize = 50 * 1024 * 1024;
/// 到这个时间就不再读下一页，已读的部分照常给出。
const SOFT_TIMEOUT: Duration = Duration::from_secs(40);
/// 卡在某一处时，到这个时间放弃。
const TIMEOUT: Duration = Duration::from_secs(60);
/// 判断是不是文档只需要开头这些字节。
pub const HEAD_BYTES: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// 交给模型的文字，标明了页、工作表或幻灯片。没读全时，开头也写明了。
    pub text: String,
    /// 没读全时给用户看的说明。
    pub notice: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadError {
    TooLarge,
    Unreadable,
    Encrypted,
    TooSlow,
    /// PDF 里只有图片。
    Scanned,
    Empty,
    /// 2003 年以前的 .doc 和 .ppt。
    OldFormat,
    /// 不是这四种文件，例如普通的压缩包。
    Unsupported,
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooLarge => tr("文件超过 50 MB", "The file is larger than 50 MB"),
            Self::Unreadable => tr(
                "打不开这个文件，可能已损坏",
                "This file can't be opened. It may be damaged",
            ),
            Self::Encrypted => tr(
                "这个文件有密码，请先去掉密码再添加",
                "This file is password-protected. Remove the password first",
            ),
            Self::TooSlow => tr(
                "读取超时，可以拆成小一点的文件再试",
                "Reading took too long. Try splitting it into smaller files",
            ),
            Self::Scanned => tr(
                "这个 PDF 是扫描件或图片，读不出文字。可以把需要的页截图后粘贴进来",
                "This PDF is a scan with no readable text. Paste screenshots of the pages you need",
            ),
            Self::Empty => tr("文件里没有文字", "There is no text in this file"),
            Self::OldFormat => tr(
                "这是旧版的 .doc 或 .ppt，请用 Word、PowerPoint 或 WPS 另存为 .docx 或 .pptx 再添加",
                "This is an old .doc or .ppt file. Save it as .docx or .pptx first",
            ),
            Self::Unsupported => tr(
                "只支持 PDF、Word、Excel、PPT、图片和文本文件",
                "Only PDF, Word, Excel, PowerPoint, images and text files are supported",
            ),
        })
    }
}

impl std::error::Error for ReadError {}

/// 依次填入 `{}`。中英文语序不同，所以模板整句翻译。
fn fill(template: &str, values: &[&dyn fmt::Display]) -> String {
    let mut text = template.to_string();
    for value in values {
        text = text.replacen("{}", &value.to_string(), 1);
    }
    text
}

enum Kind {
    Pdf,
    Zip,
    /// 旧版 Office，以及有密码的新版 Office。
    Ole,
}

impl Kind {
    fn detect(head: &[u8]) -> Option<Self> {
        let head = &head[..head.len().min(HEAD_BYTES)];
        if head.starts_with(b"PK\x03\x04") {
            Some(Self::Zip)
        } else if head.starts_with(&[0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1]) {
            Some(Self::Ole)
        } else {
            // 有的 PDF 前面带了别的内容。普通文字里也可能提到它，所以那时要求有二进制内容。
            let at = head.windows(5).position(|window| window == b"%PDF-")?;
            (at == 0 || head.contains(&0)).then_some(Self::Pdf)
        }
    }
}

/// 看开头的内容判断要不要当文档读，不看扩展名。
pub fn is_document(head: &[u8]) -> bool {
    Kind::detect(head).is_some()
}

/// 读出文字。可能要几十秒，在后台线程上调用。
pub fn read(bytes: Vec<u8>) -> Result<Document, ReadError> {
    if bytes.len() > MAX_BYTES {
        return Err(ReadError::TooLarge);
    }
    isolated(move || read_now(bytes, Output::new(MAX_TEXT_BYTES, SOFT_TIMEOUT)))
}

/// 文件可能是坏的，所以在单独的线程里读，崩溃和超时都算读不了。
fn isolated<T: Send + 'static>(
    read: impl FnOnce() -> Result<T, ReadError> + Send + 'static,
) -> Result<T, ReadError> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("nova-document".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let _ = tx.send(read());
        })
        .map_err(|_| ReadError::Unreadable)?;
    match rx.recv_timeout(TIMEOUT) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(ReadError::Unreadable),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(ReadError::TooSlow),
    }
}

fn read_now(bytes: Vec<u8>, mut out: Output) -> Result<Document, ReadError> {
    match Kind::detect(&bytes).ok_or(ReadError::Unsupported)? {
        Kind::Pdf => pdf::read(bytes, &mut out)?,
        Kind::Ole => sheet::read_old(bytes, &mut out)?,
        Kind::Zip => {
            let mut package = Package::open(bytes)?;
            let main = package.main_part().ok_or(ReadError::Unsupported)?;
            // 主文件的名字各家写法不同，文件夹是固定的。
            match main.split('/').next() {
                Some("word") => docx::read(package, &main, &mut out)?,
                Some("ppt") => pptx::read(package, &main, &mut out)?,
                Some("xl") if main.ends_with(".xml") => sheet::read(package, &mut out)?,
                _ => return Err(ReadError::Unsupported),
            }
        }
    }
    out.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_documents_by_content() {
        for head in [
            &b"%PDF-1.7"[..],
            b"\0\0%PDF-1.4",
            b"PK\x03\x04",
            b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1",
        ] {
            assert!(is_document(head));
        }
        for head in [&b""[..], "文件开头是 %PDF-".as_bytes(), b"\x89PNG", b"PK"] {
            assert!(!is_document(head));
        }
    }

    #[test]
    fn broken_files_are_errors() {
        for bytes in [&b"%PDF-1.7"[..], b"PK\x03\x04", b"PK\x03\x04 and more"] {
            assert_eq!(read(bytes.to_vec()), Err(ReadError::Unreadable));
        }
        assert_eq!(
            isolated::<()>(|| panic!("坏文件")),
            Err(ReadError::Unreadable)
        );
    }
}
