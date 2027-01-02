//! 在原文里找引文。只有真的找到才算有出处。

use std::{fmt, ops::Range};

use nova_core::tr;
use unicode_normalization::UnicodeNormalization as _;

use crate::Document;

/// 太短的引文到处都能找到，证明不了什么。中日韩一个字顶几个字母。
const MIN_LETTERS: usize = 20;
const MIN_IDEOGRAPHS: usize = 8;
/// 表格里的一行字少数字多，例如“ResNet-34 24.52 7.46”，数字够多时放宽。
const MIN_LETTERS_IN_ROW: usize = 10;
const MIN_DIGITS_IN_ROW: usize = 6;

/// 引文在原文里的位置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub page: usize,
    /// 在这一页文字里的字节范围。
    pub range: Range<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuoteError {
    TooShort,
    NotFound,
}

impl fmt::Display for QuoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooShort => tr("引文太短", "The quote is too short"),
            Self::NotFound => tr("原文里找不到这句话", "The quote is not in the paper"),
        })
    }
}

struct IndexedPage {
    number: usize,
    raw: String,
    text: String,
    /// `text` 里每个字节来自原文的哪个位置。
    origin: Vec<(usize, usize)>,
}

/// 整理过的原文，用来反复查找。
pub struct Index {
    pages: Vec<IndexedPage>,
}

impl Index {
    pub fn new(document: &Document) -> Self {
        Self::of_pages(
            document
                .pages
                .iter()
                .map(|page| (page.number, page.text.as_str())),
        )
    }

    /// 每一项是页码和那一页的文字。
    pub fn of_pages<'a>(pages: impl IntoIterator<Item = (usize, &'a str)>) -> Self {
        let pages = pages.into_iter().map(|(number, text)| {
            let raw = text.to_string();
            let (text, origin) = normalize(text);
            IndexedPage {
                number,
                raw,
                text,
                origin,
            }
        });
        Self {
            pages: pages.collect(),
        }
    }

    /// 指定的那一页里有没有。同一句话可能在摘要和正文里各出现一次。
    pub fn is_on(&self, quote: &str, page: usize) -> bool {
        let (wanted, _) = normalize(quote);
        let mut pages = self.pages.iter().filter(|known| known.number == page);
        !wanted.is_empty() && pages.any(|page| page.text.contains(&wanted))
    }

    /// 返回第一处。引文要在同一页里连续出现。
    pub fn find(&self, quote: &str) -> Result<Place, QuoteError> {
        let (wanted, _) = normalize(quote);
        let letters = wanted.chars().filter(|c| c.is_alphanumeric()).count();
        let ideographs = wanted.chars().filter(|c| is_cjk(*c)).count();
        let digits = wanted.chars().filter(char::is_ascii_digit).count();
        let row = letters >= MIN_LETTERS_IN_ROW && digits >= MIN_DIGITS_IN_ROW;
        if letters < MIN_LETTERS && ideographs < MIN_IDEOGRAPHS && !row {
            return Err(QuoteError::TooShort);
        }
        self.pages
            .iter()
            .find_map(|page| {
                let start = page
                    .text
                    .match_indices(&wanted)
                    .map(|(start, _)| start)
                    .find(|start| !page.cuts_number(*start, *start + wanted.len()))?;
                let end = start + wanted.len();
                Some(Place {
                    page: page.number,
                    range: page.origin[start].0
                        ..page.close(page.origin[start].0, page.origin[end - 1].1),
                })
            })
            .ok_or(QuoteError::NotFound)
    }
}

/// 从数字中间断开的不算，例如用“提高了 1”去配“提高了 15%”，或漏掉百分号、负号。
impl IndexedPage {
    fn cuts_number(&self, start: usize, end: usize) -> bool {
        let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
        let point = |c: Option<char>| c == Some('.');
        let text = &self.text;
        let (before, inside, after) = (&text[..start], &text[start..end], &text[end..]);
        let (last, next) = (before.chars().next_back(), after.chars().next());
        (digit(inside.chars().next())
            && ((digit(last) && self.touches(start)) || point(last) || last == Some('-')))
            || (digit(inside.chars().next_back())
                && ((digit(next) && self.touches(end)) || matches!(next, Some('.' | '%' | '‰'))))
    }

    /// 整理后挨着的两个数字，在原文里也连在一起。
    /// 中间隔着括号或换行的是两个数，例如“p = 0.41）”下一行的“1 引言”。
    fn touches(&self, at: usize) -> bool {
        let gap = &self.raw[self.origin[at - 1].1..self.origin[at].0];
        // 同一行里隔着空格的是表格的下一格，只引半行也不算。
        gap.chars()
            .all(|c| c == ',' || (c.is_whitespace() && c != '\n'))
    }

    /// 结尾的括号在整理时去掉了，补回来，看着才完整。
    fn close(&self, start: usize, end: usize) -> usize {
        let text = &self.raw[start..end];
        let count = |wanted: char| text.chars().filter(|c| *c == wanted).count();
        let next = self.raw[end..].chars().next();
        let pairs = [
            ('(', ')'),
            ('[', ']'),
            ('（', '）'),
            ('“', '”'),
            ('「', '」'),
        ];
        let open = pairs
            .iter()
            .any(|(open, close)| next == Some(*close) && count(*open) > count(*close));
        end + next.filter(|_| open).map_or(0, char::len_utf8)
    }
}

pub fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}' | '\u{20000}'..='\u{3ffff}')
}

/// 去掉排版造成的差别：空白、换行、行末连字符、全角、合字、大小写和标点。
/// 会改变意思的符号留下：小数点、负号、百分号、比较和加减。
fn normalize(text: &str) -> (String, Vec<(usize, usize)>) {
    let chars: Vec<(char, usize, usize)> = text
        .char_indices()
        .flat_map(|(at, c)| {
            let end = at + c.len_utf8();
            std::iter::once(c)
                .nfkc()
                .flat_map(char::to_lowercase)
                .map(move |c| (c, at, end))
        })
        .collect();
    let mut out = String::new();
    let mut origin = Vec::new();
    for (index, &(c, start, end)) in chars.iter().enumerate() {
        let previous = index.checked_sub(1).map(|i| chars[i].0);
        let next = chars.get(index + 1).map(|c| c.0);
        let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
        let kept = match c {
            '.' if digit(previous) && digit(next) => '.',
            // 前面连着字母或数字的是连字符或范围，不是负号。
            '-' | '−' | '–' if digit(next) && !previous.is_some_and(char::is_alphanumeric) => {
                '-'
            }
            '%' | '‰' | '<' | '>' | '=' | '≤' | '≥' | '≠' | '≈' | '±' | '+' | '×' => c,
            c if c.is_alphanumeric() => c,
            _ => continue,
        };
        out.push(kept);
        origin.extend(std::iter::repeat_n((start, end), kept.len_utf8()));
    }
    (out, origin)
}

/// 文字里的数字，例如 `87.6`。千分位逗号去掉。
pub fn numbers(text: &str) -> Vec<String> {
    let text: Vec<char> = text.nfkc().collect();
    let mut found = Vec::new();
    let mut current = String::new();
    // R1、V3 里的数字是名字的一部分。
    let mut in_name = false;
    for (index, &c) in text.iter().enumerate() {
        let next_is_digit = text.get(index + 1).is_some_and(char::is_ascii_digit);
        in_name = c.is_ascii_alphabetic() || (in_name && c.is_ascii_digit());
        match c {
            _ if in_name && c.is_ascii_digit() => {}
            _ if c.is_ascii_digit() => current.push(c),
            '.' if !current.is_empty() && next_is_digit => current.push(c),
            ',' if !current.is_empty() && next_is_digit => {}
            _ if !current.is_empty() => found.push(std::mem::take(&mut current)),
            _ => {}
        }
    }
    if !current.is_empty() {
        found.push(current);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(page: &str, quote: &str) -> Result<String, QuoteError> {
        let filler = "另一页的内容。".repeat(20);
        let document =
            Document::from_pages(vec![filler.clone(), page.into(), filler.clone()]).unwrap();
        let place = Index::new(&document).find(quote)?;
        assert_eq!(place.page, 2);
        Ok(page[place.range].into())
    }

    #[test]
    fn ignores_differences_that_come_from_typesetting() {
        let page = "Since no con-\ncrete type information is avail-\nable, we ﬁnd “traces”  quickly in well-known loops. And some more text to fill the page.";
        assert_eq!(
            find(
                page,
                "Since no concrete type information is available, we find \"traces\" quickly in well-known loops."
            )
            .unwrap(),
            "Since no con-\ncrete type information is avail-\nable, we ﬁnd “traces”  quickly in well-known loops"
        );
        let page = format!(
            "本文提出了一种新的方\n法，准确率提高了１５％。{}",
            "补充".repeat(30)
        );
        assert!(find(&page, "一种新的方法,准确率提高了15%").is_ok());
    }

    #[test]
    fn rejects_quotes_that_change_the_meaning() {
        let page = "The model achieves an impressive win-rate of 87.6% on the benchmark, and a change of -3.5 points elsewhere.";
        for quote in [
            "The model achieves an impressive win-rate of 876% on the benchmark",
            "The model achieves an impressive win-rate of 87.6 on the benchmark",
            "The model achieves an impressive win-rate of 8",
            "The model achieves an impressive win-rate of 87",
            "7.6% on the benchmark, and a change",
            "on the benchmark, and a change of 3.5 points",
            "The model achieves ... a change of -3.5 points",
            "The model achieves a disappointing win-rate of 87.6%",
        ] {
            assert_eq!(find(page, quote), Err(QuoteError::NotFound), "{quote}");
        }
        assert!(find(page, "on the benchmark, and a change of −3.5 points").is_ok());
        assert_eq!(find(page, "the benchmark"), Err(QuoteError::TooShort));
        assert_eq!(find(page, "…"), Err(QuoteError::TooShort));
        // 表格里的一行可以短一些，但数字仍然一个都不能错。
        let table = format!(
            "method top-1 err. top-5 err.\nResNet-34 B 24.52 7.46\nResNet-50 22.85 6.71\n{}",
            "text ".repeat(20)
        );
        assert_eq!(
            find(&table, "ResNet-50 22.85 6.71").unwrap(),
            "ResNet-50 22.85 6.71"
        );
        assert_eq!(
            find(&table, "ResNet-50 22.85 6.17"),
            Err(QuoteError::NotFound)
        );
        assert!(find(&table, "ResNet-50 22.85").is_err());
    }

    /// 去掉标点以后，引文末尾的数字会和下一行的章节编号挨在一起。
    #[test]
    fn a_number_on_the_next_line_is_not_part_of_the_quote() {
        let page = format!(
            "两组差异不显著而且很小（p = 0.41）。\n\n1引言\n\n{}",
            "补充".repeat(30)
        );
        assert_eq!(
            find(&page, "两组差异不显著而且很小(p = 0.41)").unwrap(),
            "两组差异不显著而且很小（p = 0.41）"
        );
        let page = format!("这种方法一共处理了很多样本 1,234 个。{}", "补充".repeat(30));
        assert!(find(&page, "这种方法一共处理了很多样本 1").is_err());
    }

    #[test]
    fn lists_numbers() {
        assert_eq!(numbers("从 1,234 到 87.6%，第3."), ["1234", "87.6", "3"]);
    }
}
