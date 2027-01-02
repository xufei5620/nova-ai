//! 核心：安排步骤、检查、改错、记账，最后判断算不算做完。插件改不了这里的规则。

use std::{
    collections::{BTreeSet, HashMap},
    fmt,
};

use nova_core::tr;

use crate::{
    Checker, Document, Doubt, Finding, Independence, Money, Need, Place, Point, Skill, Tokens,
    Worker,
    budget::Meter,
    locate::Index,
    plugin::{Host, Role},
};

/// 一次任务。`answers` 是技能的每个问题选了第几项。
#[derive(Clone, Copy)]
pub struct Task<'a> {
    pub skill: &'a dyn Skill,
    pub checkers: &'a [&'a dyn Checker],
    pub document: &'a Document,
    pub writer: &'a dyn Worker,
    pub checker: &'a dyn Worker,
    pub answers: &'a [usize],
    /// 直接写进提示，例如 `Simplified Chinese`。
    pub language: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Estimate {
    pub likely: f64,
    /// 建议的上限。
    pub limit: f64,
    /// 其中要留给核对的部分。
    check: f64,
}

impl<'a> Task<'a> {
    fn host(&self, limit: f64) -> Host<'a> {
        Host {
            document: self.document,
            language: self.language,
            writer: self.writer,
            checker: self.checker,
            meter: Meter::new(limit),
            writers: Vec::new(),
            checkers: Vec::new(),
        }
    }

    /// 开始前估算花费。不联网，不花钱：上限是 0，提问发不出去。
    pub fn estimate(&self) -> Result<Estimate, StopReason> {
        let mut host = self.host(0.0);
        let cost = |tokens: Tokens, role: Role| {
            let price = match role {
                Role::Writer => self.writer.price(),
                Role::Checker => self.checker.price(),
            };
            (tokens.input as f64 * price.input + tokens.output as f64 * price.output) / 1e6
        };
        let access = host.access(&self.skill.manifest());
        let (writing, points) = self.skill.expect(&access, self.answers)?;
        let check = self
            .checkers
            .iter()
            .map(|checker| cost(checker.expect(points), Role::Checker))
            .sum();
        let likely = cost(writing, Role::Writer) + check;
        Ok(Estimate {
            likely,
            limit: likely * 2.0,
            check,
        })
    }

    /// 跑完整个流程。会阻塞，`progress` 在每一步开始时调用。
    pub fn run(&self, limit: f64, progress: &mut dyn FnMut(Step, Money)) -> Result<Outcome, Stop> {
        let mut job = Job {
            task: *self,
            host: self.host(limit),
            progress,
        };
        job.run().map_err(|reason| Stop {
            reason,
            money: job.host.meter.money(),
        })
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
    /// 因为出处找不到，而不是因为核对方的意见。
    pub unfounded: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    /// 用户要的是什么。
    pub asked: String,
    /// 检查管不到的地方。
    pub not_checked: &'static str,
    /// 用到的插件，给用户看的名字。
    pub plugins: Vec<&'static str>,
    pub explanation: Explanation,
    pub changes: Vec<Change>,
    /// 核对方给出结论的条数。
    pub checked: usize,
    /// 核对方没有给出结论的条数。
    pub unchecked: usize,
    /// 核对没有做完的原因。
    pub check_problem: Option<String>,
    /// 写和查是不是两家，按实际回答的模型判断。
    pub independence: Independence,
    pub writer: String,
    pub checker: String,
    pub pages: usize,
    pub garbled_pages: Vec<usize>,
    /// 没有字或很少的页。不影响亮灯，但会写在“没查什么”里。
    pub sparse_pages: Vec<usize>,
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

    /// 由代码判断，AI 自己说没问题不算。
    pub fn status(&self) -> Status {
        let located = |state: &ClaimState| state.claim.background || !state.claim.places.is_empty();
        let complete = self.independence == Independence::Different
            && self.checked > 0
            && self.unchecked == 0
            && self.garbled_pages.is_empty()
            && self.claims().all(located);
        if !complete {
            Status::Incomplete
        } else if self.disputes() > 0 {
            Status::Disputed
        } else {
            Status::Clear
        }
    }
}

/// 验收单上的灯。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// 该查的都查了，没发现问题。不等于一定没有问题。
    Clear,
    /// 都查了，但有的地方两家说法不同。
    Disputed,
    /// 有该查的没查成，不能当作查过。
    Incomplete,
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
    /// 插件要用说明书里没写明的东西。
    NotAllowed(Need),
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
            Self::NotAllowed(need) => {
                return write!(
                    f,
                    "{}: {}",
                    tr(
                        "插件想做没写明的事，已经拦下",
                        "A plugin tried something it had not declared, and was stopped",
                    ),
                    need.describe()
                );
            }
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
    point: Point,
    /// 检查出来的问题。
    problem: Option<String>,
    checked: bool,
    removed: bool,
}

struct Job<'a, 'p> {
    task: Task<'a>,
    host: Host<'a>,
    progress: &'p mut dyn FnMut(Step, Money),
}

impl Job<'_, '_> {
    fn step(&mut self, step: Step) {
        (self.progress)(step, self.host.meter.money());
    }

    fn run(&mut self) -> Result<Outcome, StopReason> {
        self.step(Step::Explaining);
        // 留出核对的钱，免得写完了没钱查。
        self.host.meter.reserve(self.task.estimate()?.check);
        let skill = self.task.skill;
        let mut access = self.host.access(&skill.manifest());
        let draft = skill.draft(&mut access, self.task.answers)?;
        self.host.meter.reserve(0.0);

        self.step(Step::Locating);
        let title = Index::new(self.task.document)
            .find(&draft.title)
            .is_ok()
            .then(|| draft.title.trim().to_string());
        let (mut headings, mut items) = (Vec::new(), Vec::new());
        for (section, part) in draft.sections.into_iter().enumerate() {
            headings.push(part.heading);
            for point in part.points {
                items.push(Item {
                    section,
                    point: Point {
                        id: items.len(),
                        text: point.text,
                        background: point.background,
                        quotes: point.quotes,
                        places: Vec::new(),
                    },
                    problem: None,
                    checked: false,
                    removed: false,
                });
            }
        }
        let all = (0..items.len()).collect();
        self.check_strictly(&mut items, &all)?;

        let mut changes = Vec::new();
        // 严格检查没通过的，让它对照原文重写一次；还是不行就去掉。
        let unfounded = with_problems(&items);
        if !unfounded.is_empty() {
            self.step(Step::Fixing);
            let before = self.revise(&mut items, &unfounded)?;
            for id in unfounded {
                let item = &mut items[id];
                item.removed = item.point.text.trim().is_empty() || item.problem.is_some();
                changes.push(Change {
                    before: before[&id].point.text.clone(),
                    after: (!item.removed).then(|| item.point.text.clone()),
                    reason: before[&id].problem.clone(),
                    unfounded: true,
                });
            }
        }
        if items
            .iter()
            .all(|item| item.removed || item.point.background)
        {
            return Err(StopReason::NothingLeft);
        }

        self.step(Step::Checking);
        let all = (0..items.len()).filter(|id| !items[*id].removed).collect();
        let mut check_problem = self.ask_opinions(&mut items, &all);
        let doubted = with_problems(&items);
        if !doubted.is_empty() {
            self.step(Step::Fixing);
            let before = self.revise(&mut items, &doubted)?;
            let mut again = BTreeSet::new();
            for &id in &doubted {
                let item = &mut items[id];
                if item.point.text.trim().is_empty() {
                    item.removed = true;
                } else if item.problem.is_some() {
                    // 没改成。留下原来的说法和核对方的意见。
                    item.point = before[&id].point.clone();
                    item.problem = Some(before[&id].problem.clone());
                } else {
                    again.insert(id);
                }
            }
            if !again.is_empty() {
                self.step(Step::Checking);
                check_problem = check_problem.or(self.ask_opinions(&mut items, &again));
            }
            for id in doubted {
                let (item, before) = (&items[id], &before[&id]);
                let changed = item.problem.is_none() && item.point.text != before.point.text;
                if item.removed || changed {
                    changes.push(Change {
                        before: before.point.text.clone(),
                        after: (!item.removed).then(|| item.point.text.clone()),
                        reason: before.problem.clone(),
                        unfounded: false,
                    });
                }
            }
        }
        Ok(self.outcome(title, headings, items, changes, check_problem))
    }

    /// 让技能改。返回改之前的样子。没有回答的保持原样，问题还在。
    fn revise(
        &mut self,
        items: &mut [Item],
        ids: &BTreeSet<usize>,
    ) -> Result<HashMap<usize, Doubt>, StopReason> {
        let doubts: Vec<_> = ids
            .iter()
            .map(|&id| Doubt {
                point: items[id].point.clone(),
                problem: items[id].problem.clone().unwrap_or_default(),
            })
            .collect();
        let skill = self.task.skill;
        let mut access = self.host.access(&skill.manifest());
        // 改不成不算失败：有问题的说法会被去掉，或者标出来。
        let revisions = skill.revise(&mut access, &doubts).unwrap_or_default();
        let mut revised = BTreeSet::new();
        for revision in revisions {
            if ids.contains(&revision.id) {
                let point = &mut items[revision.id].point;
                point.text = revision.text;
                point.quotes = revision.quotes;
                // 常识也可能被改成有出处的说法。
                point.background &= point.quotes.is_empty();
                revised.insert(revision.id);
            }
        }
        self.check_strictly(items, &revised)?;
        Ok(ids.iter().copied().zip(doubts).collect())
    }

    /// 严格的检查者都通过才算通过。做不了检查就停下，不能当作通过。
    fn check_strictly(
        &mut self,
        items: &mut [Item],
        ids: &BTreeSet<usize>,
    ) -> Result<(), StopReason> {
        if ids.is_empty() {
            return Ok(());
        }
        for &id in ids {
            items[id].problem = None;
            items[id].point.places.clear();
        }
        let points: Vec<_> = ids.iter().map(|&id| items[id].point.clone()).collect();
        for checker in self.task.checkers.iter().filter(|c| c.is_strict()) {
            let mut access = self.host.access(&checker.manifest());
            let mut findings = by_id(checker.check(&mut access, &points)?);
            for &id in ids {
                let item = &mut items[id];
                match findings.remove(&id) {
                    Some(finding) => {
                        let places = finding.places.into_iter();
                        item.point
                            .places
                            .extend(places.filter(|place| self.task.document.has(place)));
                        item.problem = item.problem.take().or(finding.problem);
                    }
                    None => {
                        item.problem = Some(tr("没有检查", "It was not checked").into());
                    }
                }
            }
        }
        for &id in ids {
            if items[id].problem.is_some() {
                items[id].point.places.clear();
            }
        }
        Ok(())
    }

    /// 征求意见。每个检查者都给了结论才算核对过。返回没能做完的原因。
    fn ask_opinions(&mut self, items: &mut [Item], ids: &BTreeSet<usize>) -> Option<String> {
        let points: Vec<_> = ids.iter().map(|&id| items[id].point.clone()).collect();
        let mut failed = None;
        let mut answered: HashMap<usize, usize> = HashMap::new();
        let opinions = self.task.checkers.iter().filter(|c| !c.is_strict());
        let count = opinions.clone().count();
        for checker in opinions {
            let mut access = self.host.access(&checker.manifest());
            match checker.check(&mut access, &points) {
                Ok(findings) => {
                    for (id, finding) in by_id(findings) {
                        if ids.contains(&id) {
                            *answered.entry(id).or_default() += 1;
                            items[id].problem = items[id].problem.take().or(finding.problem);
                        }
                    }
                }
                Err(reason) => failed = failed.or(Some(reason.to_string())),
            }
        }
        for id in ids {
            items[*id].checked = count > 0 && answered.get(id) == Some(&count);
        }
        failed
    }

    fn outcome(
        &self,
        title: Option<String>,
        headings: Vec<String>,
        items: Vec<Item>,
        changes: Vec<Change>,
        check_problem: Option<String>,
    ) -> Outcome {
        let Task {
            skill,
            checkers,
            document,
            writer,
            checker,
            answers,
            ..
        } = self.task;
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
                    text: item.point.text,
                    background: item.point.background,
                    places: item.point.places,
                },
                dispute: item.problem.map(|reason| Dispute { reason }),
            });
        }
        sections.retain(|section| !section.claims.is_empty());
        let names = checkers.iter().map(|checker| checker.manifest().name);
        Outcome {
            asked: skill.describe(answers),
            not_checked: skill.not_checked(),
            plugins: std::iter::once(skill.manifest().name)
                .chain(names)
                .collect(),
            explanation: Explanation { title, sections },
            changes,
            checked,
            unchecked,
            check_problem,
            independence: Independence::of(&self.host.writers, &self.host.checkers),
            writer: writer.name().into(),
            checker: checker.name().into(),
            pages: document.pages.len(),
            garbled_pages: document.garbled_pages(),
            sparse_pages: document.sparse_pages(),
            money: self.host.meter.money(),
        }
    }
}

/// 同一条有几个结论时，有问题的优先。
fn by_id(findings: Vec<Finding>) -> HashMap<usize, Finding> {
    let mut map: HashMap<usize, Finding> = HashMap::new();
    for finding in findings {
        if finding.problem.is_some() || !map.contains_key(&finding.id) {
            map.insert(finding.id, finding);
        }
    }
    map
}

fn with_problems(items: &[Item]) -> BTreeSet<usize> {
    (0..items.len())
        .filter(|id| !items[*id].removed && items[*id].problem.is_some())
        .collect()
}
