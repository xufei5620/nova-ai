//! 图和表的编号，以及正文有没有提到。

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

use nova_core::tr;
use regex::Regex;

use crate::{Issue, Kind, Manuscript, Where};

static LABEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(图|表|図|figures?\b|figs?\b\.?|tables?\b)\s*(\d{1,3})(?:[-.–．](\d{1,3}))?")
        .expect("valid")
});
/// 行首的图表编号后面跟着这些，是正文里的一句话，不是图题。
static SENTENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^\s*(?:[,，、和与及~～至]|所示|显示|给出|表明|展示|列出|描述|总结|中|是|为|可|说明|对比|比较|(?:shows?|illustrates?|presents?|lists?|depicts?|summari[sz]es?|compares?|gives?|and|is|in|to|was|were|are)\b)",
    )
    .expect("valid")
});
/// 前面是这些字时，“表”“图”是别的词的一部分，例如“代表 3 个”。
const NOT_A_LABEL: &str = "代发外仪报课填制列图年地绘意试企蓝插截附仪";
const MAX_CAPTION: usize = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum What {
    Figure,
    Table,
}

/// 图 2-3 是 (Figure, Some(2), 3)，图 5 是 (Figure, None, 5)。
type Label = (What, Option<u32>, u32);

fn show((what, chapter, number): Label) -> String {
    let name = match what {
        What::Figure => tr("图", "Figure"),
        What::Table => tr("表", "Table"),
    };
    match chapter {
        Some(chapter) => format!("{name} {chapter}-{number}"),
        None => format!("{name} {number}"),
    }
}

pub(crate) fn check(manuscript: &Manuscript) -> Vec<Issue> {
    let mut captions: Vec<(Label, Where, String)> = Vec::new();
    let mut mentions: Vec<(Label, Where, String)> = Vec::new();
    let body = &manuscript.body;
    // 在整篇里找，这样“Table”和编号被折到两行时也认得出。
    for found in LABEL.captures_iter(body) {
        let Some(whole) = found.get(0) else { continue };
        let at = manuscript.locate(whole.start());
        let from = body[..whole.start()].rfind('\n').map_or(0, |i| i + 1);
        let to = body[whole.end()..]
            .find('\n')
            .map_or(body.len(), |i| whole.end() + i);
        let (lead, rest) = (&body[from..whole.start()], &body[whole.end()..to]);
        let word = found[1].to_lowercase();
        let what = if word.starts_with(['表', 't']) {
            What::Table
        } else {
            What::Figure
        };
        let before = lead.chars().next_back();
        if !word.is_ascii() && before.is_some_and(|c| NOT_A_LABEL.contains(c)) {
            continue;
        }
        let (Ok(first), second) = (found[2].parse::<u32>(), found.get(3)) else {
            continue;
        };
        let label = match second.and_then(|n| n.as_str().parse().ok()) {
            Some(second) => (what, Some(first), second),
            None => (what, None, first),
        };
        // “Figure 5: …”“Table 2. Results”这样带冒号或句点的一定是图题，再长也算。
        let mut after = rest.chars();
        let marked = match after.next() {
            Some(':' | '：' | '|') => true,
            Some('.' | '．') => {
                after.next() == Some(' ') && after.next().is_some_and(char::is_uppercase)
            }
            _ => false,
        };
        // 图题不会以小写单词开头，“Fig. 7 reveals …”是正文。
        let lower = rest
            .trim_start()
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase());
        let plain = !lower
            && body[from..to].chars().count() <= MAX_CAPTION
            && !SENTENCE.is_match(rest)
            && !rest.trim_start().starts_with(['-', '–', '.', '．']);
        let is_caption =
            lead.trim().is_empty() && !whole.as_str().contains('\n') && (marked || plain);
        let text: String = body[from..to].trim().chars().take(60).collect();
        if is_caption {
            captions.push((label, at, text));
        } else {
            mentions.push((label, at, text));
        }
    }
    let mut issues = Vec::new();
    if captions.is_empty() {
        return issues;
    }
    // 续表和跨页的图会把图题再写一遍，只看第一次。
    let mut seen = BTreeSet::new();
    let captions: Vec<_> = captions.into_iter().filter(|c| seen.insert(c.0)).collect();
    let mut last: BTreeMap<(What, Option<u32>), u32> = BTreeMap::new();
    for (label, at, text) in &captions {
        let previous = last.insert((label.0, label.1), label.2).unwrap_or(0);
        if label.2 != previous + 1 {
            issues.push(Issue {
                around: String::new(),
                kind: Kind::FigureNumbering,
                at: *at,
                excerpt: text.clone(),
                detail: format!(
                    "{} {}",
                    tr("这里应该是", "expected"),
                    show((label.0, label.1, previous + 1))
                ),
            });
        }
    }
    let mentioned: BTreeSet<Label> = mentions.iter().map(|mention| mention.0).collect();
    for (label, at, text) in &captions {
        if !mentioned.contains(label) {
            issues.push(Issue {
                around: String::new(),
                kind: Kind::FigureNotMentioned,
                at: *at,
                excerpt: text.clone(),
                detail: String::new(),
            });
        }
    }
    let kinds: BTreeSet<What> = captions.iter().map(|caption| caption.0.0).collect();
    let mut reported = BTreeSet::new();
    for (label, at, text) in &mentions {
        if kinds.contains(&label.0) && !seen.contains(label) && reported.insert(*label) {
            issues.push(Issue {
                around: String::new(),
                kind: Kind::FigureMissing,
                at: *at,
                excerpt: text.clone(),
                detail: show(*label),
            });
        }
    }
    issues
}
