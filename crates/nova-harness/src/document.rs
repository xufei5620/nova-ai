use std::{fmt, sync::mpsc, thread, time::Duration};

use nova_core::tr;
use pdf_oxide::PdfDocument;

use crate::Place;

const MAX_BYTES: usize = 50 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(60);
/// 一页少于这么多字，就当作没有读出文字。
const MIN_CHARS: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// 从 1 开始，按文件里的顺序，不一定等于印在纸上的页码。
    pub number: usize,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Content {
    Text,
    /// 没有字或很少：封面、空白页，或者整页是图。
    Sparse,
    /// 大量乱码。
    Garbled,
}

impl Page {
    /// 有足够的、能用的文字。
    pub fn is_readable(&self) -> bool {
        self.content() == Content::Text
    }

    fn content(&self) -> Content {
        let (mut all, mut bad) = (0, 0);
        for c in self.text.chars().filter(|c| !c.is_whitespace()) {
            all += 1;
            let private = matches!(c, '\u{e000}'..='\u{f8ff}');
            bad += usize::from(c == char::REPLACEMENT_CHARACTER || c.is_control() || private);
        }
        if bad * 20 > all {
            Content::Garbled
        } else if all < MIN_CHARS {
            Content::Sparse
        } else {
            Content::Text
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    TooLarge,
    /// 打不开：损坏、加密，或不是 PDF。
    Unreadable,
    TooSlow,
    /// 大部分页读不出文字，多半是扫描件。
    Scanned {
        pages: usize,
        unreadable: usize,
    },
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooLarge => tr("文件超过 50 MB", "The file is larger than 50 MB"),
            Self::Unreadable => tr(
                "打不开这个文件，可能已损坏或有密码",
                "This file can't be opened. It may be damaged or password-protected",
            ),
            Self::TooSlow => tr("读取超时", "Reading the file took too long"),
            Self::Scanned { pages, unreadable } => {
                return write!(
                    f,
                    "{} ({unreadable}/{pages})",
                    tr(
                        "大部分页读不出文字，可能是扫描件",
                        "Most pages have no readable text. This may be a scan",
                    )
                );
            }
        })
    }
}

impl std::error::Error for ReadError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    pub pages: Vec<Page>,
}

impl Document {
    /// 在本机读出文字，不联网。文件来自用户，可能是坏的，所以在单独的线程里读，崩溃和超时都算读不了。
    pub fn read(bytes: Vec<u8>) -> Result<Self, ReadError> {
        if bytes.len() > MAX_BYTES {
            return Err(ReadError::TooLarge);
        }
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("nova-pdf".into())
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                let _ = tx.send(read_pages(bytes));
            })
            .map_err(|_| ReadError::Unreadable)?;
        let pages = match rx.recv_timeout(TIMEOUT) {
            Ok(Some(pages)) => pages,
            Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(ReadError::Unreadable);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => return Err(ReadError::TooSlow),
        };
        Self::from_pages(pages)
    }

    pub fn from_pages(pages: Vec<String>) -> Result<Self, ReadError> {
        let pages: Vec<_> = pages
            .into_iter()
            .enumerate()
            .map(|(index, text)| Page {
                number: index + 1,
                text,
            })
            .collect();
        let unreadable = pages.iter().filter(|page| !page.is_readable()).count();
        if unreadable * 2 >= pages.len() {
            return Err(ReadError::Scanned {
                pages: pages.len(),
                unreadable,
            });
        }
        Ok(Self { pages })
    }

    /// 出处的位置是否有效。
    pub(crate) fn has(&self, place: &Place) -> bool {
        place
            .page
            .checked_sub(1)
            .and_then(|index| self.pages.get(index))
            .is_some_and(|page| page.text.get(place.range.clone()).is_some())
    }

    /// 一处出处对应的原文。
    pub(crate) fn quoted(&self, place: &Place) -> &str {
        &self.pages[place.page - 1].text[place.range.clone()]
    }

    /// 乱码的页。上面有字，但读错了。
    pub fn garbled_pages(&self) -> Vec<usize> {
        self.pages_with(Content::Garbled)
    }

    /// 没有字或很少的页：封面、空白页，或者整页是图。
    pub fn sparse_pages(&self) -> Vec<usize> {
        self.pages_with(Content::Sparse)
    }

    fn pages_with(&self, content: Content) -> Vec<usize> {
        self.pages
            .iter()
            .filter(|page| page.content() == content)
            .map(|page| page.number)
            .collect()
    }
}

fn read_pages(bytes: Vec<u8>) -> Option<Vec<String>> {
    let pdf = PdfDocument::from_bytes(bytes).ok()?;
    let count = pdf.page_count().ok()?;
    Some(
        (0..count)
            .map(|index| pdf.extract_text(index).unwrap_or_default())
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_when_most_pages_have_no_text() {
        let text = "这一页有足够多的文字。".repeat(10);
        let read = |pages: [&str; 3]| Document::from_pages(pages.map(String::from).to_vec());
        assert_eq!(
            read([&text, "", "3"]),
            Err(ReadError::Scanned {
                pages: 3,
                unreadable: 2
            })
        );
        assert_eq!(read([&text, "", &text]).unwrap().sparse_pages(), [2]);
        let garbled = "\u{fffd}x".repeat(60);
        assert_eq!(read([&text, &garbled, &text]).unwrap().garbled_pages(), [2]);
    }

    #[test]
    fn rejects_files_that_are_not_pdf() {
        assert_eq!(
            Document::read(b"hello".to_vec()),
            Err(ReadError::Unreadable)
        );
    }
}
