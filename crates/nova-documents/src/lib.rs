//! 在本机读出 PDF、Word、Excel、PPT、CSV 和很长的文本，不联网，也不需要安装 Office。
//! 扫描页和图片里的文字在本机识别。

mod control;
mod docx;
mod output;
mod package;
mod pdf;
mod pptx;
mod sheet;
mod walk;

use std::{
    fmt,
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

use nova_core::{Document, DocumentKind, tr};

pub use control::Control;
use output::Output;
use package::Package;
pub use pdf::pages as pdf_pages;

pub const MAX_BYTES: usize = 50 * 1024 * 1024;
/// 读出的文字最多这么长，约合几十万行表格。
const MAX_TEXT: usize = 32 * 1024 * 1024;
/// 这么久没有任何进展，就当作卡住了。
const TIMEOUT: Duration = Duration::from_secs(90);
/// 判断是不是文档只需要开头这些字节。
pub const HEAD_BYTES: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadError {
    TooLarge,
    Unreadable,
    Encrypted,
    TooSlow,
    Empty,
    Cancelled,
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
            Self::Empty => tr("文件里没有文字", "There is no text in this file"),
            Self::Cancelled => tr("已取消", "Cancelled"),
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

/// 读出全部文字。扫描件一页要几秒，在后台线程上调用。
pub fn read(bytes: Vec<u8>, control: Control) -> Result<Document, ReadError> {
    if bytes.len() > MAX_BYTES {
        return Err(ReadError::TooLarge);
    }
    isolated(control, move |control| {
        read_now(bytes, Output::new(MAX_TEXT, control))
    })
}

/// 很长的文本，以及任意长度的 CSV。
pub fn from_text(name: &str, text: &str) -> Result<Document, ReadError> {
    let mut out = Output::new(MAX_TEXT, Control::default().into());
    let extension = name.rsplit('.').next().unwrap_or_default().to_lowercase();
    if matches!(extension.as_str(), "csv" | "tsv") {
        sheet::read_csv(name, text, &mut out);
        return out.finish(DocumentKind::Sheet);
    }
    for line in text.lines() {
        if !out.has_room() {
            out.stopped_at(tr("前 32 MB", "the first 32 MB"));
            break;
        }
        out.line(line);
    }
    out.finish(DocumentKind::Text)
}

/// 文件可能是坏的，所以在单独的线程里读，崩溃和卡住都算读不了。
fn isolated<T: Send + 'static>(
    control: Control,
    read: impl FnOnce(Arc<Control>) -> Result<T, ReadError> + Send + 'static,
) -> Result<T, ReadError> {
    let (tx, rx) = mpsc::channel();
    let (control, alive) = control.watched();
    let control = Arc::new(control);
    let worker = control.clone();
    thread::Builder::new()
        .name("nova-document".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let _ = tx.send(read(worker));
        })
        .map_err(|_| ReadError::Unreadable)?;
    loop {
        let result = match rx.recv_timeout(TIMEOUT) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(ReadError::Unreadable),
            Err(mpsc::RecvTimeoutError::Timeout) if alive.try_iter().count() > 0 => continue,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                control.cancel();
                Err(ReadError::TooSlow)
            }
        };
        return if control.is_cancelled() && !matches!(result, Err(ReadError::TooSlow)) {
            Err(ReadError::Cancelled)
        } else {
            result
        };
    }
}

fn read_now(bytes: Vec<u8>, mut out: Output) -> Result<Document, ReadError> {
    let kind = match Kind::detect(&bytes).ok_or(ReadError::Unsupported)? {
        Kind::Pdf => {
            pdf::read(bytes, &mut out)?;
            DocumentKind::Pdf
        }
        Kind::Ole => {
            sheet::read_old(bytes, &mut out)?;
            DocumentKind::Sheet
        }
        Kind::Zip => {
            let mut package = Package::open(bytes, out.control.clone())?;
            let main = package.main_part().ok_or(ReadError::Unsupported)?;
            // 主文件的名字各家写法不同，文件夹是固定的。
            match main.split('/').next() {
                Some("word") => {
                    docx::read(package, &main, &mut out)?;
                    DocumentKind::Word
                }
                Some("ppt") => {
                    pptx::read(package, &main, &mut out)?;
                    DocumentKind::Slides
                }
                Some("xl") if main.ends_with(".xml") => {
                    sheet::read(package, &mut out)?;
                    DocumentKind::Sheet
                }
                _ => return Err(ReadError::Unsupported),
            }
        }
    };
    out.finish(kind)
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
            assert_eq!(
                read(bytes.to_vec(), Control::default()),
                Err(ReadError::Unreadable)
            );
        }
        assert_eq!(
            isolated::<()>(Control::default(), |_| panic!("坏文件")),
            Err(ReadError::Unreadable)
        );
    }
}
