//! 把稿子分成正文和参考文献表。

use std::sync::LazyLock;

use regex::Regex;

/// 稿子里的位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Where {
    /// 从 1 开始。只有 PDF 这类分页的文件才有。
    pub page: Option<usize>,
    /// 整篇里的第几行，从 1 开始。
    pub line: usize,
}

/// 参考文献表里的一条。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    /// 条目前面写的编号。
    pub number: Option<u32>,
    /// 去掉编号后的文字，折行已接上。
    pub text: String,
    pub at: Where,
}

#[derive(Debug, Clone)]
pub struct Manuscript {
    /// 参考文献表之外的文字。表后面的附录也算，行号保持不变，表所在的行留空。
    pub(crate) body: String,
    /// `body` 里每一行从第几个字节开始，以及在哪一页。
    lines: Vec<(usize, Option<usize>)>,
    pub references: Vec<Reference>,
    /// 参考文献表的标题在哪。没找到就没有。
    pub reference_heading: Option<Where>,
}

static HEADING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)^\s*
        (?:第?[0-9一二三四五六七八九十]+[章节]?[.、\s]\s*)?
        (?:参\s*考\s*文\s*献|主要参考文献|引用文献|参照文献|参考資料|references?(?:\s+list)?|bibliography|works\s+cited|literature\s+cited)
        \s*[:：]?\s*$",
    )
    .expect("valid")
});

static AFTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)^\s*(?:附\s*录|致\s*谢|谢\s*辞|作者简介|个人简历|攻读.{0,12}期间|在学期间|appendix|appendices|acknowledge?ments?|supplementary|謝辞|付録)",
    )
    .expect("valid")
});

static NUMBERED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:[\[［【(（]\s*(\d{1,3})\s*[\]］】)）]|(\d{1,3})\s*[.．、]\s)\s*(.*)$")
        .expect("valid")
});

/// 一行的开头像“姓, 名”：`Smith, J.`、`van der Berg, H.`、`张三, 李四.`
static AUTHOR_FIRST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:(?:[a-z]{2,4}\s){0,2}[A-Z][\p{L}'’\-]+,\s*[A-Z](?:\.|[a-z]+)|\p{Han}{2,4}\s*[,，.．])")
        .expect("valid")
});

impl Manuscript {
    pub fn from_text(text: &str) -> Self {
        Self::new(text.lines().map(|line| (line.to_owned(), None)).collect())
    }

    /// 每页的文字，按文件里的顺序。
    pub fn from_pages<S: AsRef<str>>(pages: &[S]) -> Self {
        let lines = pages
            .iter()
            .enumerate()
            .flat_map(|(index, page)| {
                page.as_ref()
                    .lines()
                    .map(move |line| (line.to_owned(), Some(index + 1)))
                    .collect::<Vec<_>>()
            })
            .collect();
        Self::new(lines)
    }

    fn new(lines: Vec<(String, Option<usize>)>) -> Self {
        // 目录里也会有“参考文献”，所以取最后一个。
        let heading = lines.iter().rposition(|(line, _)| HEADING.is_match(line));
        let end = heading.map_or(lines.len(), |heading| {
            lines[heading + 1..]
                .iter()
                .position(|(line, _)| AFTER.is_match(line))
                .map_or(lines.len(), |offset| heading + 1 + offset)
        });
        let listed = heading.map_or(0..0, |heading| heading + 1..end);

        let mut body = String::new();
        let mut starts = Vec::with_capacity(lines.len());
        for (index, (line, page)) in lines.iter().enumerate() {
            starts.push((body.len(), *page));
            if !listed.contains(&index) && Some(index) != heading {
                body.push_str(line);
            }
            body.push('\n');
        }
        let at = |index: usize| Where {
            page: lines[index].1,
            line: index + 1,
        };
        let references = entries(&lines[listed.clone()])
            .into_iter()
            .map(|(offset, number, text)| Reference {
                number,
                text,
                at: at(listed.start + offset),
            })
            .collect();
        Self {
            body,
            lines: starts,
            references,
            reference_heading: heading.map(at),
        }
    }

    /// `body` 里的一个位置在稿子的哪一行。
    pub(crate) fn locate(&self, offset: usize) -> Where {
        let index = self
            .lines
            .partition_point(|(start, _)| *start <= offset)
            .saturating_sub(1);
        Where {
            page: self.lines.get(index).and_then(|line| line.1),
            line: index + 1,
        }
    }

    /// 正文的每一行和它的位置。
    pub(crate) fn body_lines(&self) -> impl Iterator<Item = (Where, &str)> {
        self.body.split('\n').enumerate().map(|(index, line)| {
            let page = self.lines.get(index).and_then(|line| line.1);
            (
                Where {
                    page,
                    line: index + 1,
                },
                line,
            )
        })
    }
}

/// 把参考文献表的行合成条目：第几行开始、编号、文字。
fn entries(lines: &[(String, Option<usize>)]) -> Vec<(usize, Option<u32>, String)> {
    let filled = lines.iter().filter(|(line, _)| !line.trim().is_empty());
    let numbered = filled
        .clone()
        .filter(|(line, _)| NUMBERED.is_match(line))
        .count();
    // 折行会让带编号的行不到一半，所以门槛放低。
    let by_number = numbered >= 2 && numbered * 4 >= filled.clone().count();
    let has_gaps = lines.windows(3).any(|w| {
        !w[0].0.trim().is_empty() && w[1].0.trim().is_empty() && !w[2].0.trim().is_empty()
    });

    // 悬挂缩进：每条的第一行顶格，折行缩进。
    let indented =
        |line: &str| line.starts_with([' ', '\t', '\u{3000}']) && !line.trim().is_empty();
    let hanging = lines.iter().any(|(line, _)| indented(line))
        && lines
            .iter()
            .any(|(line, _)| !indented(line) && !line.trim().is_empty());

    let mut out: Vec<(usize, Option<u32>, String)> = Vec::new();
    let mut open = false;
    for (index, (line, _)) in lines.iter().enumerate() {
        let text = line.trim();
        if text.is_empty() {
            open = false;
            continue;
        }
        let start = if by_number {
            NUMBERED.captures(line).map(|found| {
                let number = found
                    .get(1)
                    .or(found.get(2))
                    .and_then(|n| n.as_str().parse().ok());
                (
                    number,
                    found
                        .get(3)
                        .map_or("", |rest| rest.as_str())
                        .trim()
                        .to_owned(),
                )
            })
        } else if has_gaps {
            (!open).then(|| (None, text.to_owned()))
        } else if hanging {
            (!line.starts_with([' ', '\t', '\u{3000}'])).then(|| (None, text.to_owned()))
        } else {
            let complete = out.last().is_none_or(|(_, _, last)| ends_sentence(last));
            let fresh = text
                .chars()
                .next()
                .is_some_and(|c| c.is_uppercase() || !c.is_ascii());
            (AUTHOR_FIRST.is_match(text) || (complete && fresh)).then(|| (None, text.to_owned()))
        };
        match (start, out.last_mut()) {
            (Some((number, text)), _) => out.push((index, number, text)),
            (None, Some((_, _, last))) => join(last, text),
            // 表头下面、第一条之前的说明文字。
            (None, None) => {}
        }
        open = true;
    }
    out
}

fn ends_sentence(text: &str) -> bool {
    text.trim_end()
        .ends_with(['.', '。', '．', ')', '）', ']', '/'])
        || text.chars().rev().take(12).any(|c| c.is_ascii_digit())
            && text.trim_end().ends_with(|c: char| c.is_ascii_digit())
}

/// 接上折行。英文行末的连字符去掉，中日文之间不加空格。
fn join(entry: &mut String, next: &str) {
    let wide = |c: char| !c.is_ascii();
    let last = entry.chars().next_back();
    if entry.ends_with('-') && entry.chars().rev().nth(1).is_some_and(char::is_alphabetic) {
        entry.pop();
    } else if !(last.is_some_and(wide) && next.chars().next().is_some_and(wide)) {
        entry.push(' ');
    }
    entry.push_str(next);
}
