//! 参考文献表和正文引用对账。

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::LazyLock,
};

use nova_core::tr;
use regex::Regex;

use crate::{
    Issue, Kind, Manuscript, Pack, Reference, Where,
    pack::{APA_YEAR, TYPE_MARK},
};

/// 正文用哪种方式引用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// `[1]`、`[2-4]`。
    Numeric,
    /// `[BHT+20]`、`[Knu84]`。
    Label,
    /// `(Smith, 2020)`、`张三（2020）`。
    AuthorYear,
    Unknown,
}

const YEAR: &str = r"(?:1[5-9]|20)\d{2}";
/// 一个范围最多展开这么多，防止把数学区间当成引用。
const MAX_RANGE: u32 = 60;

static NUMERIC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\[［【]\s*(\d{1,3}(?:\s*[-–—~～,，、]\s*\d{1,3})*)\s*[\]］】]").expect("valid")
});
static IN_PARENTHESES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[(（]([^()（）]{1,300})[)）]").expect("valid"));
static YEAR_IN_TEXT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"\b({YEAR})[a-z]?\b")).expect("valid"));
static NARRATIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\b([A-Z][\p{{L}}'’\-]+)(?:\s+et\s+al\.?,?|\s+(?:and|&)\s+[A-Z][\p{{L}}'’\-]+)?(?:['’]s)?\s*[(（]\s*({YEAR})[a-z]?\s*[,，)）;；]"
    ))
    .expect("valid")
});
static NARRATIVE_CJK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(\p{{Han}}{{2,8}})(?:等人?)?\s*[(（]\s*({YEAR})[a-z]?\s*[)）,，;；]"
    ))
    .expect("valid")
});
static DOI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b10\.\d{4,9}/[^\s，。；]+").expect("valid"));
static NO_DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)n\.\s?d\.|in press|forthcoming|印刷中|待刊|出版年不详").expect("valid")
});
static SEPARATOR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)[,，&、]|\s+and\s+|\s+et\s+al|等|和|与|・").expect("valid"));
static LEAD_IN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*(?:e\.g\.,?|i\.e\.,?|see(?:\s+also)?|cf\.|参见|详见|见|如|例如)\s*")
        .expect("valid")
});

pub(crate) fn check(manuscript: &Manuscript, pack: Pack) -> (Style, usize, Vec<Issue>) {
    let mut issues = Vec::new();
    let references = &manuscript.references;
    if references.is_empty() {
        return (Style::Unknown, 0, issues);
    }
    let numeric = numeric_citations(manuscript);
    let named = named_citations(manuscript);
    let numbered = references
        .iter()
        .any(|reference| reference.number.is_some());
    let labelled = references.iter().any(|reference| reference.label.is_some());
    let labels = label_citations(manuscript);
    let style = if labelled && !labels.is_empty() {
        Style::Label
    } else if numbered && numeric.len() >= named.len() {
        Style::Numeric
    } else if !named.is_empty() {
        Style::AuthorYear
    } else {
        Style::Unknown
    };
    let citations = match style {
        Style::Numeric => {
            by_number(manuscript, &numeric, pack, &mut issues);
            numeric.len()
        }
        Style::Label => {
            by_label(manuscript, &labels, &mut issues);
            labels.len()
        }
        Style::AuthorYear => {
            by_name(manuscript, &named, &mut issues);
            named.len()
        }
        Style::Unknown => 0,
    };
    each_entry(references, pack, &mut issues);
    duplicates(references, &mut issues);
    (style, citations, issues)
}

fn excerpt(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= 90 {
        text
    } else {
        text.chars().take(88).chain("…".chars()).collect()
    }
}

fn entry(reference: &Reference) -> String {
    match (reference.number, &reference.label) {
        (Some(number), _) => excerpt(&format!("[{number}] {}", reference.text)),
        (None, Some(label)) => excerpt(&format!("[{label}] {}", reference.text)),
        (None, None) => excerpt(&reference.text),
    }
}

/// 正文里一处按编号的引用。
struct Numbered {
    at: Where,
    text: String,
    numbers: Vec<u32>,
}

fn numeric_citations(manuscript: &Manuscript) -> Vec<Numbered> {
    NUMERIC
        .captures_iter(&manuscript.body)
        .filter_map(|found| {
            let whole = found.get(0)?;
            let mut numbers = Vec::new();
            let mut last: Option<u32> = None;
            let mut ranging = false;
            let inner = found.get(1)?.as_str();
            let mut rest = inner;
            while !rest.is_empty() {
                let digits = rest.chars().take_while(char::is_ascii_digit).count();
                if digits > 0 {
                    let number: u32 = rest[..digits].parse().ok()?;
                    match (ranging, last) {
                        (true, Some(from)) if number > from && number - from <= MAX_RANGE => {
                            numbers.extend(from + 1..=number);
                        }
                        (true, _) => return None,
                        _ => numbers.push(number),
                    }
                    last = Some(number);
                    ranging = false;
                    rest = &rest[digits..];
                } else {
                    let c = rest.chars().next()?;
                    ranging |= matches!(c, '-' | '–' | '—' | '~' | '～');
                    rest = &rest[c.len_utf8()..];
                }
            }
            // [0, 1] 是区间，不是引用。
            (!numbers.contains(&0)).then(|| Numbered {
                at: manuscript.locate(whole.start()),
                text: whole.as_str().to_owned(),
                numbers,
            })
        })
        .collect()
}

fn by_number(manuscript: &Manuscript, cited: &[Numbered], pack: Pack, issues: &mut Vec<Issue>) {
    let references = &manuscript.references;
    let mut expected = 1;
    for reference in references {
        if reference.number != Some(expected) {
            issues.push(Issue {
                around: String::new(),
                kind: Kind::Numbering,
                at: reference.at,
                excerpt: entry(reference),
                detail: format!("{} [{expected}]", tr("这里应该是", "expected")),
            });
        }
        expected = reference.number.map_or(expected + 1, |number| number + 1);
    }
    let listed: BTreeSet<u32> = references.iter().filter_map(|r| r.number).collect();
    let mut first: BTreeMap<u32, &Numbered> = BTreeMap::new();
    let mut order = Vec::new();
    for citation in cited {
        for &number in &citation.numbers {
            if let std::collections::btree_map::Entry::Vacant(slot) = first.entry(number) {
                slot.insert(citation);
                order.push(number);
            }
        }
    }
    // 比表里最大的编号大得多的，是数学区间或尺寸，例如 [256, 480]。
    let far = listed.last().map_or(u32::MAX, |most| most * 2 + 10);
    for (number, citation) in &first {
        if !listed.contains(number) && *number <= far {
            issues.push(Issue {
                around: String::new(),
                kind: Kind::MissingReference,
                at: citation.at,
                excerpt: citation.text.clone(),
                detail: format!("[{number}]"),
            });
        }
    }
    // 一处引用都没找到，多半是写成了上标，这时不能说每一条都没被引用。
    if !cited.is_empty() {
        for reference in references {
            if reference
                .number
                .is_some_and(|number| !first.contains_key(&number))
            {
                issues.push(Issue {
                    around: String::new(),
                    kind: Kind::Uncited,
                    at: reference.at,
                    excerpt: entry(reference),
                    detail: String::new(),
                });
            }
        }
    }
    if pack.wants_citation_order() {
        // 只报第一处，后面的多半是它带出来的。
        let wrong = order
            .iter()
            .enumerate()
            .find(|(index, number)| **number as usize != index + 1 && listed.contains(number));
        if let Some((index, number)) = wrong {
            let citation = first[number];
            issues.push(Issue {
                around: String::new(),
                kind: Kind::CitationOrder,
                at: citation.at,
                excerpt: citation.text.clone(),
                detail: format!(
                    "{} {} {}[{number}]",
                    tr("正文里第", "citation no."),
                    index + 1,
                    tr("个出现的文献编号是 ", "to appear is ")
                ),
            });
        }
    }
}

static LABELS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\[［]\s*([A-Za-z][A-Za-z+\-]{0,9}\d{2,4}[a-z]?(?:\s*[,，;；]\s*[A-Za-z][A-Za-z+\-]{0,9}\d{2,4}[a-z]?)*)\s*[\]］]")
        .expect("valid")
});

/// 正文里按代号的引用：位置、原文、代号。
fn label_citations(manuscript: &Manuscript) -> Vec<(Where, String, String)> {
    LABELS
        .captures_iter(&manuscript.body)
        .flat_map(|found| {
            let at = manuscript.locate(found.get(0).map_or(0, |whole| whole.start()));
            let whole = found[0].to_owned();
            found[1]
                .split([',', '，', ';', '；'])
                .map(|label| (at, whole.clone(), label.trim().to_owned()))
                .collect::<Vec<_>>()
        })
        .collect()
}

fn by_label(manuscript: &Manuscript, cited: &[(Where, String, String)], issues: &mut Vec<Issue>) {
    let listed: BTreeSet<&str> = manuscript
        .references
        .iter()
        .filter_map(|r| r.label.as_deref())
        .collect();
    let used: BTreeSet<&str> = cited.iter().map(|(_, _, label)| label.as_str()).collect();
    let mut reported = BTreeSet::new();
    for (at, text, label) in cited {
        if !listed.contains(label.as_str()) && reported.insert(label) {
            issues.push(Issue {
                around: String::new(),
                kind: Kind::MissingReference,
                at: *at,
                excerpt: text.clone(),
                detail: format!("[{label}]"),
            });
        }
    }
    for reference in &manuscript.references {
        if reference
            .label
            .as_deref()
            .is_some_and(|label| !used.contains(label))
        {
            issues.push(Issue {
                around: String::new(),
                kind: Kind::Uncited,
                at: reference.at,
                excerpt: entry(reference),
                detail: String::new(),
            });
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Author {
    /// 姓，小写。
    Latin(String),
    /// 括号里写的中日文名字。
    Cjk(String),
    /// 括号前面的一串汉字，名字在它里面。
    CjkBefore(String),
}

/// 正文里一处按作者和年份的引用。
struct Named {
    at: Where,
    text: String,
    author: Author,
    year: String,
}

fn named_citations(manuscript: &Manuscript) -> Vec<Named> {
    let body = &manuscript.body;
    let mut found = Vec::new();
    for group in IN_PARENTHESES.captures_iter(body) {
        let (Some(whole), Some(inner)) = (group.get(0), group.get(1)) else {
            continue;
        };
        for part in inner.as_str().split([';', '；']) {
            let Some(first_year) = YEAR_IN_TEXT.find(part) else {
                continue;
            };
            let Some(author) = author(&part[..first_year.start()]) else {
                continue;
            };
            for year in YEAR_IN_TEXT.captures_iter(part) {
                found.push(Named {
                    at: manuscript.locate(whole.start()),
                    text: excerpt(whole.as_str()),
                    author: author.clone(),
                    year: year[1].to_owned(),
                });
            }
        }
    }
    for hit in NARRATIVE.captures_iter(body) {
        found.push(Named {
            at: manuscript.locate(hit.get(0).map_or(0, |m| m.start())),
            text: excerpt(hit[0].trim_end_matches([',', '，', ';', '；'])),
            author: Author::Latin(hit[1].to_lowercase()),
            year: hit[2].to_owned(),
        });
    }
    for hit in NARRATIVE_CJK.captures_iter(body) {
        found.push(Named {
            at: manuscript.locate(hit.get(0).map_or(0, |m| m.start())),
            text: excerpt(hit[0].trim_end_matches([',', '，', ';', '；'])),
            author: Author::CjkBefore(hit[1].to_owned()),
            year: hit[2].to_owned(),
        });
    }
    found.sort_by_key(|citation| citation.at);
    found
}

/// 括号里年份前面的文字里，第一位作者是谁。不像名字就不算引用。
fn author(text: &str) -> Option<Author> {
    let text = LEAD_IN.replace(text, "");
    let first = SEPARATOR.split(&text).next()?.trim();
    if first.chars().any(|c| matches!(c, '\u{4e00}'..='\u{9fff}')) {
        let name: String = first.chars().filter(|c| !c.is_whitespace()).collect();
        let all_han = name.chars().all(|c| matches!(c, '\u{4e00}'..='\u{9fff}'));
        return (all_han && (2..=6).contains(&name.chars().count())).then_some(Author::Cjk(name));
    }
    let word = first.split_whitespace().next_back()?;
    let word = word.trim_matches(|c: char| !c.is_alphabetic());
    // 全大写的是缩写，例如“(NIPS 2017)”。
    let proper = word.chars().next().is_some_and(char::is_uppercase)
        && word.chars().any(char::is_lowercase)
        && word.chars().count() >= 2
        && word
            .chars()
            .all(|c| c.is_alphabetic() || matches!(c, '-' | '\'' | '’'));
    proper.then(|| Author::Latin(word.to_lowercase()))
}

fn by_name(manuscript: &Manuscript, cited: &[Named], issues: &mut Vec<Issue>) {
    let references = &manuscript.references;
    let mut used = vec![false; references.len()];
    let mut reported = BTreeSet::new();
    for citation in cited {
        let mut matched = false;
        for (index, reference) in references.iter().enumerate() {
            if is_cited_by(reference, citation) {
                used[index] = true;
                matched = true;
            }
        }
        let key = format!("{:?}{}", citation.author, citation.year);
        if !matched && reported.insert(key) {
            issues.push(Issue {
                around: String::new(),
                kind: Kind::MissingReference,
                at: citation.at,
                excerpt: citation.text.clone(),
                detail: String::new(),
            });
        }
    }
    if cited.is_empty() {
        return;
    }
    for (reference, used) in references.iter().zip(used) {
        if !used {
            issues.push(Issue {
                around: String::new(),
                kind: Kind::Uncited,
                at: reference.at,
                excerpt: entry(reference),
                detail: String::new(),
            });
        }
    }
}

fn is_cited_by(reference: &Reference, citation: &Named) -> bool {
    let text = &reference.text;
    let mut years = YEAR_IN_TEXT.captures_iter(text);
    if !years.any(|year| year[1] == citation.year) {
        return false;
    }
    // 年份靠前时，作者在年份前面；年份在最后时只能整条找。
    let first_year = YEAR_IN_TEXT
        .find(text)
        .map_or(text.len(), |year| year.start());
    let authors = if first_year < 8 {
        text.as_str()
    } else {
        &text[..first_year]
    };
    match &citation.author {
        Author::Latin(name) => {
            let lower = authors.to_lowercase();
            lower.match_indices(name.as_str()).any(|(start, _)| {
                let before = lower[..start].chars().next_back();
                let after = lower[start + name.len()..].chars().next();
                !before.is_some_and(char::is_alphabetic) && !after.is_some_and(char::is_alphabetic)
            })
        }
        Author::Cjk(name) => authors.contains(name.as_str()),
        Author::CjkBefore(before) => {
            let first: String = authors
                .chars()
                .take_while(|c| matches!(c, '\u{4e00}'..='\u{9fff}'))
                .collect();
            first.chars().count() >= 2 && before.contains(&first)
        }
    }
}

fn each_entry(references: &[Reference], pack: Pack, issues: &mut Vec<Issue>) {
    for reference in references {
        let mut push = |kind| {
            issues.push(Issue {
                around: String::new(),
                kind,
                at: reference.at,
                excerpt: entry(reference),
                detail: String::new(),
            });
        };
        let text = &reference.text;
        let has_year = YEAR_IN_TEXT.is_match(text);
        if !has_year && !NO_DATE.is_match(text) {
            push(Kind::NoYear);
        }
        if pack.wants_type_mark() && !TYPE_MARK.is_match(text) {
            push(Kind::NoTypeMark);
        }
        if pack.wants_year_in_parentheses() && has_year && !APA_YEAR.is_match(text) {
            push(Kind::YearPlacement);
        }
    }
}

fn duplicates(references: &[Reference], issues: &mut Vec<Issue>) {
    let mut seen: HashMap<String, &Reference> = HashMap::new();
    for reference in references {
        let text: String = reference
            .text
            .chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect();
        let doi = DOI.find(&reference.text).map(|doi| {
            let doi = doi.as_str().trim_end_matches(['.', ',', ';', ')', ']']);
            format!("doi:{}", doi.to_lowercase())
        });
        let mut earlier = None;
        for key in [Some(text), doi].into_iter().flatten() {
            if key.chars().count() < 12 {
                continue;
            }
            match seen.get(&key) {
                Some(other) => earlier = earlier.or(Some(*other)),
                None => {
                    seen.insert(key, reference);
                }
            }
        }
        if let Some(other) = earlier {
            issues.push(Issue {
                around: String::new(),
                kind: Kind::Duplicate,
                at: reference.at,
                excerpt: entry(reference),
                detail: format!("{} {}", tr("前面已有：", "already listed: "), entry(other)),
            });
        }
    }
}
