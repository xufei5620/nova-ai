//! “看懂一篇论文”：写讲解、在原文里核对出处、换一家检查、改错、记账。

use std::{
    collections::{BTreeSet, HashMap},
    fmt,
};

use nova_core::tr;
use serde::de::DeserializeOwned;

use crate::{
    Document, Money, Place, QuoteError, Worker,
    budget::{Meter, OverLimit, count_tokens},
    locate::{Index, numbers},
    prompt::{self, CheckItem, CheckReply, Draft, DraftQuote, ReviseItem, ReviseReply, Verdict},
};

/// 引文前后各给核对方看多少字。
const CONTEXT: usize = 400;
/// 一篇论文最多多少 token。再长要分段讲，还没做。
const MAX_PAPER: u64 = 200_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    Quick,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Familiarity {
    New,
    Some,
    Expert,
}

/// 用户要什么。开始前问清楚的两个问题，加上用什么语言讲。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Brief {
    pub depth: Depth,
    pub familiarity: Familiarity,
    /// 直接写进提示，例如 `Simplified Chinese`。
    pub language: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Estimate {
    pub likely: f64,
    /// 建议的上限。
    pub limit: f64,
    /// 其中要留给核对的部分。
    check: f64,
}

/// 开始前估算花费。不联网，不花钱。
pub fn estimate(
    document: &Document,
    brief: &Brief,
    writer: &dyn Worker,
    checker: &dyn Worker,
) -> Estimate {
    // 输出多少要看模型，思考型的更多。这几个数是经验估计，要用真实账单校准。
    let (written, items, checked) = match brief.depth {
        Depth::Quick => (5_000, 12, 3_000),
        Depth::Full => (14_000, 35, 7_000),
    };
    let cost = |worker: &dyn Worker, input: u64, output: u64| {
        let price = worker.price();
        (input as f64 * price.input + output as f64 * price.output) / 1e6
    };
    let writing = cost(
        writer,
        count_tokens(&prompt::explain(document, brief)),
        written,
    );
    let check = cost(checker, 500 + items * 600, checked);
    let fixing = cost(writer, 6_000, 1_500) + cost(checker, 1_500, 800);
    let likely = writing + check + fixing;
    Estimate {
        likely,
        limit: likely * 2.0,
        check,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    pub text: String,
    /// 讲解需要、但论文里没有的常识。没有出处，讲解里会注明。
    pub background: bool,
    pub places: Vec<Place>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub heading: String,
    pub claims: Vec<ClaimState>,
}

/// 一条说法和它核对的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimState {
    pub claim: Claim,
    pub dispute: Option<Dispute>,
}

/// 改过一次之后，核对方还是不同意。两种说法都给用户看。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dispute {
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Explanation {
    /// 在原文里找得到才有。
    pub title: Option<String>,
    pub sections: Vec<Section>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub before: String,
    /// 为空表示去掉了。
    pub after: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub explanation: Explanation,
    pub changes: Vec<Change>,
    /// 核对方给出结论的条数。
    pub checked: usize,
    /// 核对方没有给出结论的条数。
    pub unchecked: usize,
    /// 核对没有做完的原因。
    pub check_problem: Option<String>,
    /// 写和查是不是两家。
    pub independent: bool,
    pub writer: String,
    pub checker: String,
    pub pages: usize,
    pub unreadable_pages: Vec<usize>,
    pub money: Money,
}

impl Outcome {
    pub fn claims(&self) -> impl Iterator<Item = &ClaimState> {
        self.explanation
            .sections
            .iter()
            .flat_map(|section| &section.claims)
    }

    pub fn disputes(&self) -> usize {
        self.claims()
            .filter(|state| state.dispute.is_some())
            .count()
    }

    /// 真的做完才亮绿灯。由代码判断，AI 自己说完成不算。
    pub fn is_done(&self) -> bool {
        self.independent
            && self.checked > 0
            && self.unchecked == 0
            && self.disputes() == 0
            && self.unreadable_pages.is_empty()
            && self
                .claims()
                .all(|state| state.claim.background || !state.claim.places.is_empty())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Explaining,
    Locating,
    Checking,
    Fixing,
}

/// 还没写出讲解就停下的原因。钱可能已经花了一部分。
#[derive(Debug, Clone, PartialEq)]
pub struct Stop {
    pub reason: StopReason,
    pub money: Money,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    TooLong,
    OverLimit,
    /// 模型出错，附原因。
    Worker(String),
    /// 写出来的说法没有一条找得到出处。
    NothingLeft,
}

impl fmt::Display for StopReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooLong => tr(
                "论文太长，现在还不能分段讲",
                "The paper is too long to explain in one go",
            ),
            Self::OverLimit => tr("花费会超过上限", "This would go over the spending limit"),
            Self::Worker(reason) => reason,
            Self::NothingLeft => tr(
                "写出来的内容在原文里找不到出处，没有保留",
                "Nothing that was written could be found in the paper, so nothing was kept",
            ),
        })
    }
}

/// 处理中的一条说法。编号就是它在列表里的位置。
struct Item {
    section: usize,
    text: String,
    background: bool,
    quotes: Vec<DraftQuote>,
    places: Vec<Place>,
    /// 出处或说法的问题。
    problem: Option<String>,
    checked: bool,
    removed: bool,
}

impl Item {
    /// 在原文里找每一条引文。有一条找不到就不算数。
    fn locate(&mut self, index: &Index) {
        self.places.clear();
        self.problem = None;
        if self.background {
            return;
        }
        if self.quotes.is_empty() {
            self.problem = Some(tr("没有给出处", "No quote was given").into());
        }
        for quote in &self.quotes {
            match index.find(&quote.text) {
                Ok(place) => {
                    if !self.places.contains(&place) {
                        self.places.push(place);
                    }
                }
                Err(error) => {
                    self.problem = Some(describe(error, &quote.text));
                    self.places.clear();
                    return;
                }
            }
        }
    }
}

fn describe(error: QuoteError, quote: &str) -> String {
    format!("{error}: {quote}")
}

struct Job<'a> {
    document: &'a Document,
    index: Index,
    brief: &'a Brief,
    writer: &'a dyn Worker,
    checker: &'a dyn Worker,
    meter: Meter,
}

/// 跑完整个流程。会阻塞，`progress` 在每一步开始时调用。
pub fn explain(
    document: &Document,
    brief: &Brief,
    writer: &dyn Worker,
    checker: &dyn Worker,
    limit: f64,
    progress: &mut dyn FnMut(Step, Money),
) -> Result<Outcome, Stop> {
    let mut job = Job {
        document,
        index: Index::new(document),
        brief,
        writer,
        checker,
        meter: Meter::new(limit),
    };
    let reserve = estimate(document, brief, writer, checker).check;
    job.run(reserve, progress).map_err(|reason| Stop {
        reason,
        money: job.meter.money(),
    })
}

impl Job<'_> {
    fn run(
        &mut self,
        reserve: f64,
        progress: &mut dyn FnMut(Step, Money),
    ) -> Result<Outcome, StopReason> {
        progress(Step::Explaining, self.meter.money());
        let prompt = prompt::explain(self.document, self.brief);
        if count_tokens(&prompt) > MAX_PAPER {
            return Err(StopReason::TooLong);
        }
        let most = match self.brief.depth {
            Depth::Quick => 16_000,
            Depth::Full => 32_000,
        };
        // 留出核对的钱，免得写完了没钱查。
        self.meter.reserve(reserve);
        let draft: Draft = ask(&mut self.meter, self.writer, &prompt, 1_500, most)?;
        self.meter.reserve(0.0);

        progress(Step::Locating, self.meter.money());
        let title = self
            .index
            .find(&draft.title)
            .is_ok()
            .then(|| draft.title.trim().to_string());
        let (mut headings, mut items) = (Vec::new(), Vec::new());
        for (section, part) in draft.sections.into_iter().enumerate() {
            headings.push(part.heading);
            items.extend(part.points.into_iter().map(|point| Item {
                section,
                text: point.text,
                background: point.background,
                quotes: point.quotes,
                places: Vec::new(),
                problem: None,
                checked: false,
                removed: false,
            }));
        }
        for item in &mut items {
            item.locate(&self.index);
        }

        let mut changes = Vec::new();
        // 出处找不到的，让它对照原文重写一次；还是找不到就去掉。
        let unfounded = with_problems(&items);
        if !unfounded.is_empty() {
            progress(Step::Fixing, self.meter.money());
            let before = self.revise(&mut items, &unfounded);
            for id in unfounded {
                let item = &mut items[id];
                let (text, reason) = before[&id].clone();
                item.removed = item.text.trim().is_empty() || item.problem.is_some();
                let after = (!item.removed).then(|| item.text.clone());
                changes.push(Change {
                    before: text,
                    after,
                    reason,
                });
            }
        }
        if items.iter().all(|item| item.removed || item.background) {
            return Err(StopReason::NothingLeft);
        }

        progress(Step::Checking, self.meter.money());
        let all = (0..items.len()).filter(|id| !items[*id].removed).collect();
        let mut check_problem = self.check(&mut items, &all);
        let doubted = with_problems(&items);
        if !doubted.is_empty() {
            progress(Step::Fixing, self.meter.money());
            let kept: HashMap<usize, Vec<Place>> = doubted
                .iter()
                .map(|id| (*id, items[*id].places.clone()))
                .collect();
            let before = self.revise(&mut items, &doubted);
            let mut again = BTreeSet::new();
            for &id in &doubted {
                let item = &mut items[id];
                let (text, reason) = &before[&id];
                if item.text.trim().is_empty() {
                    item.removed = true;
                } else if item.problem.is_some() {
                    // 没改成。留下原来的说法和核对方的意见。
                    item.text = text.clone();
                    item.places = kept[&id].clone();
                    item.problem = Some(reason.clone());
                } else {
                    again.insert(id);
                }
            }
            if !again.is_empty() {
                progress(Step::Checking, self.meter.money());
                for id in &again {
                    items[*id].checked = false;
                }
                check_problem = check_problem.or(self.check(&mut items, &again));
            }
            for id in doubted {
                let item = &items[id];
                let (text, reason) = before[&id].clone();
                if item.removed || (item.problem.is_none() && item.text != text) {
                    changes.push(Change {
                        before: text,
                        after: (!item.removed).then(|| item.text.clone()),
                        reason,
                    });
                }
            }
        }
        Ok(self.outcome(title, headings, items, changes, check_problem))
    }

    /// 让写的一方对照原文改。返回改之前的文字和问题。没有回答的保持原样，问题还在。
    fn revise(
        &mut self,
        items: &mut [Item],
        ids: &BTreeSet<usize>,
    ) -> HashMap<usize, (String, String)> {
        let before: HashMap<_, _> = ids
            .iter()
            .map(|&id| {
                let item = &items[id];
                let problem = item.problem.clone().unwrap_or_default();
                (id, (item.text.clone(), problem))
            })
            .collect();
        let last = self.document.pages.len();
        let pages = ids
            .iter()
            .flat_map(|&id| {
                let item = &items[id];
                let claimed = item.quotes.iter().map(|quote| quote.page);
                let found = item.places.iter().map(|place| place.page);
                claimed.chain(found).collect::<Vec<_>>()
            })
            .flat_map(|page| page.saturating_sub(1)..=page.saturating_add(1).min(last))
            .collect();
        let asked: Vec<_> = ids
            .iter()
            .map(|id| ReviseItem {
                id: *id,
                text: &before[id].0,
                problem: &before[id].1,
            })
            .collect();
        let prompt = prompt::revise(self.document, &pages, &asked, &self.brief.language);
        let reply: Result<ReviseReply, _> = ask(&mut self.meter, self.writer, &prompt, 500, 8_000);
        for revision in reply.map(|reply| reply.points).unwrap_or_default() {
            if ids.contains(&revision.id) {
                let item = &mut items[revision.id];
                item.text = revision.text;
                item.quotes = revision.quotes;
                // 常识也可能被改成有出处的说法。
                item.background &= item.quotes.is_empty();
                item.locate(&self.index);
            }
        }
        before
    }

    /// 让另一家逐条核对。返回没能做完的原因。
    fn check(&mut self, items: &mut [Item], ids: &BTreeSet<usize>) -> Option<String> {
        let asked: Vec<_> = ids
            .iter()
            .map(|&id| {
                let item = &items[id];
                let quoted: String = item.places.iter().map(|place| self.quoted(place)).collect();
                let known = numbers(&quoted);
                CheckItem {
                    id,
                    text: &item.text,
                    background: item.background,
                    excerpts: item.places.iter().map(|p| self.excerpt(p)).collect(),
                    loose_numbers: numbers(&item.text)
                        .into_iter()
                        .filter(|number| !known.contains(number))
                        .collect(),
                }
            })
            .collect();
        let prompt = prompt::check(&asked, &self.brief.language);
        let reply: CheckReply = match ask(&mut self.meter, self.checker, &prompt, 500, 16_000) {
            Ok(reply) => reply,
            Err(reason) => return Some(reason.to_string()),
        };
        for result in reply.results {
            if ids.contains(&result.id) {
                let item = &mut items[result.id];
                item.checked = true;
                item.problem = match result.verdict {
                    Verdict::Ok => None,
                    _ if result.reason.trim().is_empty() => {
                        Some(tr("没有说明原因", "No reason was given").into())
                    }
                    _ => Some(result.reason),
                };
            }
        }
        None
    }

    fn page(&self, place: &Place) -> &str {
        &self.document.pages[place.page - 1].text
    }

    fn quoted(&self, place: &Place) -> &str {
        &self.page(place)[place.range.clone()]
    }

    /// 引文和它前后的原文，引文用【】标出。
    fn excerpt(&self, place: &Place) -> String {
        let text = self.page(place);
        let (before, after) = (&text[..place.range.start], &text[place.range.end..]);
        let skipped = before.chars().count().saturating_sub(CONTEXT);
        let before: String = before.chars().skip(skipped).collect();
        let after: String = after.chars().take(CONTEXT).collect();
        format!("{before}【{}】{after}", self.quoted(place))
    }

    fn outcome(
        &self,
        title: Option<String>,
        headings: Vec<String>,
        items: Vec<Item>,
        changes: Vec<Change>,
        check_problem: Option<String>,
    ) -> Outcome {
        let mut sections: Vec<_> = headings
            .into_iter()
            .map(|heading| Section {
                heading,
                claims: Vec::new(),
            })
            .collect();
        let (mut checked, mut unchecked) = (0, 0);
        for item in items.into_iter().filter(|item| !item.removed) {
            if item.checked {
                checked += 1;
            } else {
                unchecked += 1;
            }
            sections[item.section].claims.push(ClaimState {
                claim: Claim {
                    text: item.text,
                    background: item.background,
                    places: item.places,
                },
                dispute: item.problem.map(|reason| Dispute { reason }),
            });
        }
        sections.retain(|section| !section.claims.is_empty());
        Outcome {
            explanation: Explanation { title, sections },
            changes,
            checked,
            unchecked,
            check_problem,
            independent: self.writer.vendor() != self.checker.vendor(),
            writer: self.writer.name().into(),
            checker: self.checker.name().into(),
            pages: self.document.pages.len(),
            unreadable_pages: self.document.unreadable_pages(),
            money: self.meter.money(),
        }
    }
}

fn with_problems(items: &[Item]) -> BTreeSet<usize> {
    (0..items.len())
        .filter(|id| !items[*id].removed && items[*id].problem.is_some())
        .collect()
}

/// 提问并解析回答。格式不对时再问一次。
fn ask<T: DeserializeOwned>(
    meter: &mut Meter,
    worker: &dyn Worker,
    prompt: &str,
    least: u32,
    most: u32,
) -> Result<T, StopReason> {
    for _ in 0..2 {
        let reply = meter
            .ask(worker, prompt, least, most)
            .map_err(|OverLimit| StopReason::OverLimit)?;
        if let Some(reason) = reply.error {
            return Err(StopReason::Worker(reason));
        }
        if let Some(parsed) = prompt::parse(&reply.text) {
            return Ok(parsed);
        }
    }
    Err(StopReason::Worker(
        tr(
            "AI 两次都没有按格式回答",
            "The AI did not answer in the expected format, twice",
        )
        .into(),
    ))
}
