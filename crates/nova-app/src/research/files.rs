//! 把用户选的文件读成文字。PDF 按页分开，扫描页在本机识别。

use std::{fs, path::Path};

use nova_core::tr;
use nova_documents::{Control, MAX_BYTES, is_document};

use crate::attachments::should_be_document;

/// 读出来的文件。
pub struct Loaded {
    pub name: String,
    /// 每页的文字。Word 和文本文件没有页，整个算一页。
    pub pages: Vec<String>,
    /// 文件本身分不分页。
    pub paged: bool,
    /// 有多少页是从图片里认出来的。
    pub recognized: u32,
    /// 没读全时的说明。
    pub notice: Option<String>,
}

impl Loaded {
    /// 给 nova-harness 用的分页文档，出处会带页码。
    pub fn document(&self) -> Result<nova_harness::Document, String> {
        use nova_harness::ReadError;
        nova_harness::Document::from_pages(self.pages.clone()).map_err(|error| match error {
            // 扫描页已经认过字了，再说“可能是扫描件”没有帮助。
            ReadError::Scanned { pages, unreadable } => tr(
                "{pages} 页里有 {n} 页几乎没有文字，或者字认不清，没法讲解。请换一份更完整、更清楚的文件。",
                "{n} of {pages} pages have almost no text, or text that cannot be recognized. Try a more complete or clearer file.",
            )
            .replace("{pages}", &pages.to_string())
            .replace("{n}", &unreadable.to_string()),
            error => error.to_string(),
        })
    }

    pub fn text(&self) -> String {
        self.pages.join("\n")
    }
}

/// 读出的文字里标页码的那一行，例如“[第 3 页]”。
fn page_mark(line: &str) -> bool {
    let inner = line
        .strip_prefix('[')
        .and_then(|line| line.strip_suffix(']'));
    let number = inner.and_then(|inner| {
        inner
            .strip_prefix("第 ")
            .and_then(|rest| rest.strip_suffix(" 页"))
            .or_else(|| inner.strip_prefix("Page "))
    });
    number.is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
}

pub(super) fn split_pages(text: &str) -> Vec<String> {
    let mut pages: Vec<String> = Vec::new();
    for line in text.lines() {
        if page_mark(line) {
            pages.push(String::new());
        } else if let Some(page) = pages.last_mut() {
            page.push_str(line);
            page.push('\n');
        }
    }
    pages
}

/// 在后台线程上调用：扫描件一页要几秒。
pub fn read(path: &Path) -> Result<Loaded, String> {
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into(),
    );
    let size = fs::metadata(path).map_err(|error| error.to_string())?.len();
    if size > MAX_BYTES as u64 {
        return Err(nova_documents::ReadError::TooLarge.to_string());
    }
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    if !is_document(&bytes) {
        if should_be_document(&name) {
            return Err(nova_documents::ReadError::Unreadable.to_string());
        }
        let text = String::from_utf8(bytes).map_err(|_| {
            tr(
                "只支持 PDF、Word 和文本文件",
                "Only PDF, Word and text files are supported",
            )
            .to_string()
        })?;
        return Ok(Loaded {
            name,
            pages: vec![text],
            paged: false,
            recognized: 0,
            notice: None,
        });
    }
    let document =
        nova_documents::read(bytes, Control::default()).map_err(|error| error.to_string())?;
    let pages = split_pages(&document.text);
    let paged = !pages.is_empty();
    Ok(Loaded {
        name,
        pages: if paged { pages } else { vec![document.text] },
        paged,
        recognized: document.recognized,
        notice: document.notice,
    })
}

#[cfg(test)]
mod tests {
    use super::split_pages;

    #[test]
    fn splits_text_at_page_marks() {
        let pages = split_pages("[第 1 页]\n甲\n\n[Page 2]\n乙\n[见第 3 页]\n");
        assert_eq!(pages, ["甲\n\n", "乙\n[见第 3 页]\n"]);
        assert!(split_pages("没有页码\n").is_empty());
    }
}
