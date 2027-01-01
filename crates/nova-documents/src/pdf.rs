use nova_core::tr;
use pdf_oxide::PdfDocument;

use crate::{ReadError, fill, isolated, output::Output};

/// 一页少于这么多字，多半是图片，剩下的只是页码或水印。
const MIN_CHARS: usize = 10;

/// 按页读出文字，第 1 页在最前。读不出文字的页是空字符串。
pub fn pages(bytes: Vec<u8>) -> Result<Vec<String>, ReadError> {
    isolated(move || {
        let (pdf, count) = open(bytes)?;
        Ok((0..count).map(|index| page(&pdf, index)).collect())
    })
}

pub fn read(bytes: Vec<u8>, out: &mut Output) -> Result<(), ReadError> {
    let (pdf, count) = open(bytes)?;
    write(count, |index| page(&pdf, index), out)
}

fn open(bytes: Vec<u8>) -> Result<(PdfDocument, usize), ReadError> {
    let pdf = PdfDocument::from_bytes(bytes).map_err(|_| ReadError::Unreadable)?;
    // 只限制打印和复制的文件，密码是空的，可以直接读。
    if pdf.is_encrypted() && !pdf.authenticate(b"").unwrap_or(false) {
        return Err(ReadError::Encrypted);
    }
    let count = pdf.page_count().map_err(|_| ReadError::Unreadable)?;
    Ok((pdf, count))
}

fn page(pdf: &PdfDocument, index: usize) -> String {
    pdf.extract_text(index).unwrap_or_default()
}

fn write(count: usize, page: impl Fn(usize) -> String, out: &mut Output) -> Result<(), ReadError> {
    let mut unreadable = Vec::new();
    let mut previous = String::new();
    let mut read = 0;
    for number in 1..=count {
        if !out.has_room() {
            let place = tr("第 {} 页（共 {} 页）", "page {} of {}");
            out.stopped_at(&fill(place, &[&(number - 1), &count]));
            break;
        }
        read = number;
        let text = page(number - 1);
        // 扫描件常常每页只有同一行水印。
        if number > 1 && text == previous && !unreadable.contains(&(number - 1)) {
            unreadable.push(number - 1);
        }
        if !is_readable(&text) || text == previous {
            unreadable.push(number);
        }
        out.heading(&fill(tr("[第 {} 页]", "[Page {}]"), &[&number]));
        out.line(&text);
        previous = text;
    }
    // 只有一页、字很少的可能是标签之类，照常给出。
    if unreadable.len() == read && (read > 1 || previous.trim().is_empty()) {
        return Err(ReadError::Scanned);
    }
    if !unreadable.is_empty() {
        let label = tr(
            "这些页是图片或空白，读不出文字：",
            "No readable text (images or blank) on pages: ",
        );
        out.notice(format!("{label}{}", ranges(&unreadable)));
    }
    Ok(())
}

fn is_readable(text: &str) -> bool {
    let (mut all, mut bad) = (0, 0);
    for c in text.chars().filter(|c| !c.is_whitespace()) {
        all += 1;
        let private = matches!(c, '\u{e000}'..='\u{f8ff}');
        bad += usize::from(c == char::REPLACEMENT_CHARACTER || c.is_control() || private);
    }
    all >= MIN_CHARS && bad * 20 <= all
}

/// `[1, 2, 3, 5]` 写成 `1-3, 5`。
fn ranges(numbers: &[usize]) -> String {
    let groups = numbers.chunk_by(|a, b| a + 1 == *b).map(|group| {
        let (first, last) = (group[0], group[group.len() - 1]);
        if first == last {
            first.to_string()
        } else {
            format!("{first}-{last}")
        }
    });
    groups.collect::<Vec<_>>().join(", ")
}
