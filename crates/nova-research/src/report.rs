use std::fmt::Write as _;

use nova_core::tr;

use crate::{Pack, Style, Where};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// 正文引了，参考文献表里没有。
    MissingReference,
    /// 参考文献表里有，正文没引。
    Uncited,
    /// 同一篇文献列了两次。
    Duplicate,
    /// 编号跳号、重复或不从 1 开始。
    Numbering,
    /// 编号没有按正文里第一次引用的先后排。
    CitationOrder,
    /// 这一条缺年份。
    NoYear,
    /// 这一条缺文献类型标识。
    NoTypeMark,
    /// 年份没有按规范写在括号里。
    YearPlacement,
    /// 图表编号跳号或重复。
    FigureNumbering,
    /// 有这张图表，正文没有提到。
    FigureNotMentioned,
    /// 正文提到了，找不到这张图表。
    FigureMissing,
}

impl Kind {
    pub fn describe(self) -> &'static str {
        match self {
            Self::MissingReference => tr(
                "正文引用了，参考文献表里没找到",
                "Cited in the text but not in the reference list",
            ),
            Self::Uncited => tr(
                "参考文献表里有，正文里没找到引用",
                "In the reference list but not cited in the text",
            ),
            Self::Duplicate => tr(
                "和另一条像是同一篇文献",
                "Looks like the same work as another entry",
            ),
            Self::Numbering => tr(
                "参考文献编号不连续",
                "Reference numbers are out of sequence",
            ),
            Self::CitationOrder => tr(
                "编号没有按正文里第一次引用的先后排",
                "Numbers do not follow the order of first citation",
            ),
            Self::NoYear => tr("这一条没找到年份", "No year found in this entry"),
            Self::NoTypeMark => tr(
                "这一条没有文献类型标识，例如 [J]、[M]",
                "No document type mark such as [J] or [M]",
            ),
            Self::YearPlacement => tr(
                "年份没有写在作者后面的括号里",
                "The year is not in parentheses after the authors",
            ),
            Self::FigureNumbering => tr(
                "图表编号不连续",
                "Figure or table numbers are out of sequence",
            ),
            Self::FigureNotMentioned => tr("正文里没有提到这张图表", "Never mentioned in the text"),
            Self::FigureMissing => tr(
                "正文提到了，但没找到这张图表",
                "Mentioned in the text but not found",
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub kind: Kind,
    pub at: Where,
    /// 稿子里的原文，让用户认得出是哪一处。
    pub excerpt: String,
    /// 这一处所在的那句话。原文本身太短、认不出在哪时才有。
    pub around: String,
    /// 补充说明，可以为空。
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub pack: Pack,
    pub style: Style,
    pub references: usize,
    /// 正文里找到多少处引用。
    pub citations: usize,
    pub has_reference_list: bool,
    pub issues: Vec<Issue>,
}

impl Report {
    pub fn count(&self, kind: Kind) -> usize {
        self.issues
            .iter()
            .filter(|issue| issue.kind == kind)
            .count()
    }

    /// 给用户看的清单。
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "# {}\n", tr("论文检查结果", "Manuscript check"));
        if !self.has_reference_list {
            let _ = writeln!(
                out,
                "{}\n",
                tr(
                    "没有找到“参考文献”这个标题，所以没有核对引用。",
                    "No \"References\" heading was found, so citations were not checked.",
                )
            );
        }
        if self.has_reference_list && self.references == 0 {
            let _ = writeln!(
                out,
                "{}\n",
                tr(
                    "找到了“参考文献”这个标题，但没认出下面的条目，所以没有核对引用。请看看每条是不是单独一段。",
                    "A \"References\" heading was found, but no entries were recognised below it, so citations were not checked. Check that each entry is its own paragraph.",
                )
            );
        }
        let style = match self.style {
            Style::Numeric => tr("按编号引用", "numbered citations"),
            Style::Label => tr("按代号引用", "label citations"),
            Style::AuthorYear => tr("按作者和年份引用", "author–date citations"),
            Style::Unknown => tr("没认出引用方式", "citation style not recognised"),
        };
        let _ = writeln!(
            out,
            "{}\n",
            match nova_core::tr("zh", "en") {
                "zh" => format!(
                    "参考文献 {} 条，正文引用 {} 处，{style}，按“{}”检查。发现 {} 处需要核对。",
                    self.references,
                    self.citations,
                    self.pack.name(),
                    self.issues.len()
                ),
                _ => format!(
                    "{} references, {} citations in the text, {style}, checked against {}. {} items to review.",
                    self.references,
                    self.citations,
                    self.pack.name(),
                    self.issues.len()
                ),
            }
        );
        let mut kinds: Vec<Kind> = self.issues.iter().map(|issue| issue.kind).collect();
        kinds.sort();
        kinds.dedup();
        for kind in kinds {
            let _ = writeln!(out, "## {}（{}）\n", kind.describe(), self.count(kind));
            for issue in self.issues.iter().filter(|issue| issue.kind == kind) {
                let place = match issue.at.page {
                    Some(page) => format!("{} {page}", tr("第", "p.")) + tr(" 页", ""),
                    None => format!("{} {}", tr("第", "line"), issue.at.line) + tr(" 行", ""),
                };
                // 第几行在 Word 里看不到，有整句话时就不用它。
                let _ = match (issue.around.as_str(), issue.at.page) {
                    ("", _) => write!(out, "- {place}：{}", issue.excerpt),
                    (around, Some(_)) => write!(out, "- {place}：“{around}”"),
                    (around, None) => write!(out, "- “{around}”"),
                };
                if !issue.detail.is_empty() {
                    let _ = write!(out, "（{}）", issue.detail);
                }
                out.push('\n');
            }
            out.push('\n');
        }
        let _ = writeln!(
            out,
            "{}",
            tr(
                "这些检查由程序完成，没有用 AI，也没有联网。它不判断文献是否真实存在、内容引得对不对；写成上标的引用和图片里的文字也看不到。",
                "These checks were done by a program, without AI or network access. They do not tell whether a work exists or is cited accurately, and cannot see superscript citations or text inside images.",
            )
        );
        out
    }
}
