use serde::{Deserialize, Serialize};

use nova_core::tr;

use crate::{parse, prompt};

/// 同时最多几个在做。每个都是一组外部进程，太多电脑会慢，额度也用得快。
const AT_ONCE: usize = 3;
/// 检查出问题后，最多自动改几轮。
const MAX_FIXES: usize = 2;
/// 格式不对或合不到一起时，最多自动再试几次。
const MAX_TRIES: usize = 2;

/// 用户怎么安排人。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Roster {
    /// 主 AI 的编号。
    pub lead: String,
    /// 用户自己选的人。为空时由主 AI 从 `available` 里挑。
    pub members: Vec<Member>,
    pub available: Vec<String>,
    pub checker: Checker,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub agent: String,
    /// 负责什么，没写时由主 AI 安排。
    pub role: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Checker {
    /// 尽量选没动过手的那一家。
    #[default]
    Auto,
    Agent(String),
    Nobody,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Duty {
    /// 主 AI 分活。
    Plan,
    Work,
    Check,
    /// 按检查意见或用户的补充要求修改。
    Fix,
}

impl Duty {
    /// 会改文件，做完要合起来。
    pub fn edits(self) -> bool {
        matches!(self, Self::Work | Self::Fix)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Waiting,
    Running,
    /// 做完了，正在合起来。
    Merging,
    Done,
    /// `ask` 是再试时要对它说的话，没有时让它接着做。
    Failed {
        reason: String,
        ask: Option<String>,
    },
    /// 用户决定不要这一件。
    Skipped,
}

/// 一个 AI 的一次工作，对应一个会话和一份副本。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    /// 会话编号，由调用方在开始时填。空的表示还没开始。
    pub session: String,
    pub agent: String,
    pub duty: Duty,
    pub title: String,
    pub task: String,
    /// 要先做完的几个，是 `runs` 里的位置。
    pub after: Vec<usize>,
    pub status: Status,
    /// 它的副本是从哪个内容开始的。
    pub base: Option<String>,
    /// 最后的回复。
    pub reply: String,
    /// 实际用的是哪一家的模型。不能确定时为空。
    pub vendor: Option<String>,
    tries: usize,
    /// 和别人改了同一处，正在重新合。
    #[serde(default)]
    pub clash: bool,
}

/// 检查的人和动手的人是不是同一家。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckedBy {
    Other,
    /// 至少有一部分是它同一家做的。
    Same,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    /// `None` 表示检查了，但没有给出能用的结论。
    pub ok: Option<bool>,
    pub summary: String,
    pub problems: Vec<String>,
    pub by: CheckedBy,
}

/// 调用方要做的事。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// 准备一份副本，开一个新会话，把 [`Team::prompt`] 发给它。
    Start(usize),
    /// 在原来的会话里接着说。
    Say(usize, String),
    /// 把它的改动合进结果。
    Merge(usize),
}

/// 一次分工协作的全部状态。每次调用后的变化都要保存，重新打开时用 [`Team::reopen`]。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Team {
    pub goal: String,
    pub roster: Roster,
    pub runs: Vec<Run>,
    /// 最近一次检查的结果。之后又有改动时清空。
    pub verdict: Option<Verdict>,
    fixes: usize,
    /// 用户点了停止，做完手上的就不再开始新的。
    #[serde(default)]
    pub paused: bool,
}

impl Team {
    pub fn new(goal: String, roster: Roster) -> Self {
        let mut team = Self {
            goal,
            roster,
            runs: Vec::new(),
            verdict: None,
            fixes: 0,
            paused: false,
        };
        let members = team.roster.members.clone();
        // 每个人负责什么都写清楚了，就不用再请主 AI 分。
        if !members.is_empty() && members.iter().all(|m| !m.role.trim().is_empty()) {
            for member in members {
                let title = title(&member.role);
                team.add(Duty::Work, member.agent, title, member.role);
            }
        } else {
            let lead = team.roster.lead.clone();
            let title = tr("安排分工", "Plan the work");
            team.add(Duty::Plan, lead, title.into(), String::new());
        }
        team
    }

    fn add(&mut self, duty: Duty, agent: String, title: String, task: String) {
        self.runs.push(Run {
            session: String::new(),
            agent,
            duty,
            title,
            task,
            after: Vec::new(),
            status: Status::Waiting,
            base: None,
            reply: String::new(),
            vendor: None,
            tries: 0,
            clash: false,
        });
    }

    /// 开始时要发的话。
    pub fn prompt(&self, index: usize) -> String {
        let run = &self.runs[index];
        match run.duty {
            Duty::Plan => prompt::plan(self),
            Duty::Work => prompt::work(self, run),
            Duty::Check => prompt::check(self),
            Duty::Fix => prompt::fix(self, run),
        }
    }

    fn finished(&self, index: usize) -> bool {
        matches!(self.runs[index].status, Status::Done | Status::Skipped)
    }

    /// 还有人在做。
    pub fn is_active(&self) -> bool {
        self.runs
            .iter()
            .any(|run| matches!(run.status, Status::Running | Status::Merging))
    }

    /// 全部做完了，等用户看结果。
    pub fn is_ready(&self) -> bool {
        (0..self.runs.len()).all(|index| self.finished(index))
            && self.runs.iter().any(|run| run.duty.edits())
    }

    /// 现在可以开始的几件。返回后它们就算在做了。
    pub fn start_ready(&mut self) -> Vec<Action> {
        if self.paused {
            return Vec::new();
        }
        let active = self.runs.iter();
        let mut free = AT_ONCE.saturating_sub(
            active
                .filter(|run| matches!(run.status, Status::Running | Status::Merging))
                .count(),
        );
        let mut actions = Vec::new();
        for index in 0..self.runs.len() {
            let run = &self.runs[index];
            let ready = run.status == Status::Waiting
                && run.after.iter().all(|before| self.finished(*before));
            if free > 0 && ready {
                free -= 1;
                self.runs[index].status = Status::Running;
                actions.push(Action::Start(index));
            }
        }
        actions
    }

    /// 它又开始干活了：用户点了继续，或者补充了要求。
    pub fn resumed(&mut self, index: usize) {
        self.runs[index].status = Status::Running;
    }

    /// 一轮做完，`reply` 是最后说的那段话。`changed` 表示到现在为止结果里有没有改动。
    pub fn replied(&mut self, index: usize, reply: &str) -> Vec<Action> {
        if self.runs[index].status != Status::Running {
            return Vec::new();
        }
        self.runs[index].reply = prompt::clip(reply);
        match self.runs[index].duty {
            Duty::Work | Duty::Fix => {
                self.runs[index].status = Status::Merging;
                return vec![Action::Merge(index)];
            }
            Duty::Plan => match parse::jobs(reply) {
                Some(jobs) => {
                    self.runs[index].status = Status::Done;
                    self.assign(jobs);
                }
                None => {
                    let reason = tr("没能读出它的分工", "Its plan could not be read");
                    return self.ask_again(index, prompt::again(Duty::Plan), reason);
                }
            },
            Duty::Check => {
                let by = self.checked_by(index);
                let found = parse::findings(reply);
                if found.is_none() && self.runs[index].tries + 1 < MAX_TRIES {
                    return self.ask_again(index, prompt::again(Duty::Check), "");
                }
                self.runs[index].status = Status::Done;
                self.verdict = Some(match found {
                    Some(found) => Verdict {
                        ok: Some(found.ok),
                        summary: found.summary,
                        problems: found.problems,
                        by,
                    },
                    None => Verdict {
                        ok: None,
                        summary: parse::unclear(reply)
                            .unwrap_or_else(|| self.runs[index].reply.clone()),
                        problems: Vec::new(),
                        by,
                    },
                });
                self.fix_problems();
            }
        }
        self.start_ready()
    }

    /// 有操作被拒绝后，它停下了整轮：说明一下，让它换个办法接着做。
    pub fn refused(&mut self, index: usize) -> Vec<Action> {
        let reason = tr(
            "有操作没得到同意，它没能接着做完",
            "Something was not allowed, and it could not carry on",
        );
        let ask = prompt::refused(self.runs[index].duty);
        self.ask_again(index, &ask, reason)
    }

    fn ask_again(&mut self, index: usize, ask: &str, reason: &str) -> Vec<Action> {
        let ask = ask.to_string();
        let run = &mut self.runs[index];
        run.tries += 1;
        if run.tries < MAX_TRIES {
            return vec![Action::Say(index, ask)];
        }
        run.status = Status::Failed {
            reason: reason.into(),
            ask: Some(ask),
        };
        Vec::new()
    }

    fn assign(&mut self, mut jobs: Vec<parse::Job>) {
        // 多出来的并进最后一件，不能悄悄丢掉。
        let extra = jobs.split_off(jobs.len().min(prompt::MAX_JOBS));
        if let Some(last) = jobs.last_mut() {
            for job in extra {
                last.task.push_str(&format!("\n\n{}", job.task));
                last.after.extend(job.after);
            }
        }
        let allowed: Vec<String> = match self.roster.members.as_slice() {
            [] => self.roster.available.clone(),
            members => members.iter().map(|member| member.agent.clone()).collect(),
        };
        let first = self.runs.len();
        for (number, job) in jobs.into_iter().enumerate() {
            let agent = allowed
                .iter()
                .find(|agent| agent.eq_ignore_ascii_case(job.who.trim()))
                .or(allowed.get(number % allowed.len().max(1)))
                .unwrap_or(&self.roster.lead)
                .clone();
            let name = match job.title.trim() {
                "" => title(&job.task),
                name => title(name),
            };
            self.add(Duty::Work, agent, name, job.task);
            // 只认排在前面的，互相等待就不会卡住。
            let after = job.after.into_iter().filter(|n| (1..=number).contains(n));
            self.runs[first + number].after = after.map(|n| first + n - 1).collect();
        }
    }

    /// 合并的结果。`conflicts` 是两边都改过的文件，这时它的副本里已经放进了别人的改动。
    /// `changed` 是结果和开始时相比有没有差别。
    pub fn merged(&mut self, index: usize, conflicts: &[String], changed: bool) -> Vec<Action> {
        if !conflicts.is_empty() {
            let run = &mut self.runs[index];
            let ask = prompt::conflict(conflicts);
            run.clash = true;
            run.tries += 1;
            if run.tries <= MAX_TRIES {
                run.status = Status::Running;
                return vec![Action::Say(index, ask)];
            }
            run.status = Status::Failed {
                reason: format!(
                    "{}{}",
                    tr(
                        "和别人的改动合不到一起：",
                        "Could not be combined with the others' changes: "
                    ),
                    conflicts.join(", ")
                ),
                ask: Some(ask),
            };
            return Vec::new();
        }
        self.runs[index].status = Status::Done;
        self.runs[index].tries = 0;
        self.runs[index].clash = false;
        self.verdict = None;
        self.check_if_done(changed);
        self.start_ready()
    }

    /// 都做完而且有改动，就请人检查。
    fn check_if_done(&mut self, changed: bool) {
        let done = (0..self.runs.len()).all(|index| self.finished(index));
        if !done || !changed {
            return;
        }
        let Some(agent) = self.pick_checker() else {
            return;
        };
        let title = tr("检查结果", "Check the result");
        self.add(Duty::Check, agent, title.into(), String::new());
    }

    fn pick_checker(&self) -> Option<String> {
        match &self.roster.checker {
            Checker::Nobody => None,
            Checker::Agent(agent) => Some(agent.clone()),
            Checker::Auto => {
                let used = |agent: &String| {
                    let runs = self.runs.iter();
                    runs.filter(|run| {
                        run.duty.edits() && run.status == Status::Done && run.agent == *agent
                    })
                    .count()
                };
                let lead = &self.roster.lead;
                let pool = self.roster.available.iter();
                let best = pool.min_by_key(|agent| (used(agent), *agent == lead));
                Some(best.unwrap_or(lead).clone())
            }
        }
    }

    fn checked_by(&self, index: usize) -> CheckedBy {
        let workers = self
            .runs
            .iter()
            .filter(|run| run.duty.edits() && run.status == Status::Done);
        let vendors: Vec<_> = workers.map(|run| run.vendor.as_deref()).collect();
        match self.runs[index].vendor.as_deref() {
            Some(own) if vendors.contains(&Some(own)) => CheckedBy::Same,
            Some(_) if vendors.iter().all(Option::is_some) => CheckedBy::Other,
            _ => CheckedBy::Unknown,
        }
    }

    fn fix_problems(&mut self) {
        let Some(verdict) = &self.verdict else { return };
        if verdict.problems.is_empty() || self.fixes >= MAX_FIXES {
            return;
        }
        let task = verdict
            .problems
            .iter()
            .map(|problem| format!("- {problem}"))
            .collect::<Vec<_>>()
            .join("\n");
        self.fixes += 1;
        let title = tr("按检查意见修改", "Fix what the check found");
        self.add(Duty::Fix, self.fixer(), title.into(), task);
    }

    /// 谁来改：最后动手的那个，检查的人不改自己检查的东西。
    fn fixer(&self) -> String {
        let last = self
            .runs
            .iter()
            .rev()
            .find(|run| run.duty.edits() && run.status == Status::Done);
        last.map_or(&self.roster.lead, |run| &run.agent).clone()
    }

    /// 用户看过结果，还要再改。
    pub fn more(&mut self, text: String) -> Vec<Action> {
        self.fixes = 0;
        self.verdict = None;
        let title = title(&text);
        self.add(Duty::Fix, self.fixer(), title, text);
        self.start_ready()
    }

    pub fn failed(&mut self, index: usize, reason: String) {
        if !self.finished(index) {
            self.runs[index].status = Status::Failed { reason, ask: None };
        }
    }

    /// 用户不要这一件了，其余的接着做。分活的不能跳过。
    pub fn skip(&mut self, index: usize, changed: bool) -> Vec<Action> {
        if self.runs[index].duty == Duty::Plan {
            return Vec::new();
        }
        self.runs[index].status = Status::Skipped;
        if self.runs[index].duty.edits() {
            self.check_if_done(changed);
        }
        self.start_ready()
    }

    /// 从存下的内容打开。上次正在做的已经停了，没合完的要重新合。
    pub fn reopen(&mut self) -> Vec<Action> {
        let mut actions = Vec::new();
        for (index, run) in self.runs.iter_mut().enumerate() {
            match run.status {
                Status::Running => {
                    run.status = Status::Failed {
                        reason: tr("关掉 Nova 时还没做完", "Not finished when Nova was closed")
                            .into(),
                        ask: None,
                    }
                }
                Status::Merging => actions.push(Action::Merge(index)),
                _ => {}
            }
        }
        actions
    }
}

fn title(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or_default();
    line.chars().take(30).collect()
}

/// 实际用的是哪一家的模型。工具可以改接别家的模型，所以先看模型的名字。
pub fn vendor(agent: &str, model: &str) -> Option<&'static str> {
    const NAMES: [(&str, &str); 16] = [
        ("claude", "anthropic"),
        ("opus", "anthropic"),
        ("sonnet", "anthropic"),
        ("haiku", "anthropic"),
        ("fable", "anthropic"),
        ("gpt", "openai"),
        ("codex", "openai"),
        ("grok", "xai"),
        ("deepseek", "deepseek"),
        ("gemini", "google"),
        ("qwen", "alibaba"),
        ("glm", "zhipu"),
        ("kimi", "moonshot"),
        ("minimax", "minimax"),
        ("hunyuan", "tencent"),
        ("doubao", "bytedance"),
    ];
    let model = model.to_lowercase();
    let mut named = NAMES.iter().filter(|(name, _)| model.contains(name));
    if let Some((_, vendor)) = named.next() {
        // 名字里有两家的，例如用一家的回答训练另一家的模型，不好说是哪家。
        return named.all(|(_, other)| other == vendor).then_some(vendor);
    }
    // “默认模型”这类名字看不出来，只有工具本身是哪家的时候才能推断。
    (model.is_empty() || model == "default")
        .then_some(match agent {
            "claude" => Some("anthropic"),
            "codex" => Some("openai"),
            "grok" => Some("xai"),
            "deepseek" => Some("deepseek"),
            _ => None,
        })
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn team(members: &[(&str, &str)], checker: Checker) -> Team {
        let members = members.iter().map(|(agent, role)| Member {
            agent: agent.to_string(),
            role: role.to_string(),
        });
        let roster = Roster {
            lead: "claude".into(),
            members: members.collect(),
            available: vec!["claude".into(), "codex".into()],
            checker,
        };
        Team::new("做个网页".into(), roster)
    }

    const PLAN: &str = r#"{"jobs": [
        {"title": "页面", "who": "codex", "task": "写页面", "after": [2]},
        {"title": "文字", "who": "谁", "task": "写文字", "after": [1, 9, 2]}]}"#;
    const GOOD: &str = r#"{"ok": true, "summary": "没问题", "problems": []}"#;
    const BAD: &str = r#"{"ok": false, "summary": "", "problems": ["链接打不开"]}"#;

    fn say(actions: &[Action]) -> bool {
        matches!(actions, [Action::Say(..)])
    }

    #[test]
    fn plans_works_checks_and_fixes() {
        let mut team = team(&[], Checker::Auto);
        assert_eq!(team.start_ready(), [Action::Start(0)]);
        assert!(team.prompt(0).contains("做个网页") && team.prompt(0).contains("- codex: Codex"));
        // 第一次没按格式回答，再问一次。
        assert!(say(&team.replied(0, "好的")));
        assert_eq!(team.replied(0, PLAN), [Action::Start(1)]);
        // 等自己后面的那件不算数，否则两件会互相等。
        assert_eq!(
            (&team.runs[1].after, &team.runs[2].after),
            (&vec![], &vec![1])
        );
        assert_eq!(team.runs[2].agent, "codex", "不认识的人按顺序安排");
        assert!(team.prompt(1).contains("写页面") && !team.prompt(1).contains("写文字"));
        team.runs[1].vendor = Some("openai".into());

        assert_eq!(team.replied(1, "写好了"), [Action::Merge(1)]);
        assert_eq!(team.merged(1, &[], true), [Action::Start(2)]);
        team.runs[2].vendor = Some("openai".into());
        team.replied(2, "也好了");
        assert!(say(&team.merged(2, &["a.html".into()], true)));
        team.replied(2, "处理了冲突");
        assert_eq!(team.merged(2, &[], true), [Action::Start(3)]);
        assert_eq!(
            (team.runs[3].duty, team.runs[3].agent.as_str()),
            (Duty::Check, "claude")
        );
        assert!(team.prompt(3).contains("处理了冲突"));

        // 有问题就改，改完再检查，最多两轮。
        team.runs[3].vendor = Some("anthropic".into());
        assert_eq!(team.replied(3, BAD), [Action::Start(4)]);
        assert!(!team.is_ready());
        assert_eq!(team.runs[4].agent, "codex");
        assert!(team.prompt(4).contains("链接打不开"));
        team.runs[4].vendor = Some("openai".into());
        team.replied(4, "改了");
        assert_eq!(team.merged(4, &[], true), [Action::Start(5)]);
        team.replied(5, BAD);
        team.replied(6, "又改了");
        assert_eq!(team.merged(6, &[], true), [Action::Start(7)]);
        assert!(team.replied(7, BAD).is_empty());
        let verdict = team.verdict.clone().unwrap();
        assert_eq!((verdict.ok, verdict.problems.len()), (Some(false), 1));
        assert!(team.is_ready(), "改不好也要停下来给用户看");

        assert_eq!(team.more("换个颜色".into()), [Action::Start(8)]);
        assert!(team.verdict.is_none() && !team.is_ready());
        team.runs[8].vendor = Some("openai".into());
        team.replied(8, "换了");
        team.merged(8, &[], true);
        team.runs[9].vendor = Some("anthropic".into());
        team.replied(9, GOOD);
        // 第 6 个没有记下是哪一家，不能说是另一家检查的。
        assert_eq!(team.verdict.clone().unwrap().by, CheckedBy::Unknown);
        team.runs[6].vendor = Some("openai".into());
        assert_eq!(team.checked_by(9), CheckedBy::Other);
        assert_eq!(team.checked_by(4), CheckedBy::Same);
    }

    #[test]
    fn a_team_with_clear_roles_needs_no_plan() {
        let roles = [
            ("claude", "一"),
            ("codex", "二"),
            ("codex", "三"),
            ("claude", "四"),
        ];
        let mut team = team(&roles, Checker::Nobody);
        assert_eq!(team.start_ready().len(), AT_ONCE);
        assert!(team.start_ready().is_empty());
        for index in 0..4 {
            team.runs[index].status = Status::Running;
            team.replied(index, "好了");
            team.merged(index, &[], true);
        }
        assert!(team.is_ready() && team.verdict.is_none());
        assert!(team.runs.iter().all(|run| run.duty == Duty::Work));

        let mut unclear = self::team(&[("claude", "一"), ("codex", " ")], Checker::Auto);
        assert_eq!(unclear.start_ready(), [Action::Start(0)]);
        assert_eq!(unclear.runs[0].duty, Duty::Plan);
        assert!(unclear.prompt(0).contains("- claude: Claude Code, 一"));
    }

    #[test]
    fn failures_wait_for_the_user() {
        let mut team = team(&[("claude", "一"), ("codex", "二")], Checker::Auto);
        team.start_ready();
        team.failed(0, "额度用完".into());
        team.replied(1, "好了");
        assert!(team.merged(1, &[], true).is_empty(), "还有没做完的，不检查");
        assert!(!team.is_active() && !team.is_ready());

        // 关掉再打开：在做的算没做完，没合完的重新合。
        let mut reopened: Team =
            serde_json::from_str(&serde_json::to_string(&team).unwrap()).unwrap();
        assert_eq!(reopened, team);
        reopened.runs[0].status = Status::Running;
        reopened.runs[1].status = Status::Merging;
        assert_eq!(reopened.reopen(), [Action::Merge(1)]);
        assert!(matches!(reopened.runs[0].status, Status::Failed { .. }));

        team.resumed(0);
        assert!(team.is_active());
        team.failed(0, "还是不行".into());
        team.paused = true;
        assert!(team.clone().skip(0, true).is_empty(), "停止之后不开始新的");
        team.paused = false;
        assert_eq!(team.skip(0, true), [Action::Start(2)]);
        assert_eq!(team.runs[2].agent, "claude");
        // 有操作被拒绝的，再给一次机会，不能当成通过。
        let mut editing = team.clone();
        assert!(say(&editing.refused(2)));
        assert!(editing.refused(2).is_empty() && editing.verdict.is_none());
        assert!(matches!(editing.runs[2].status, Status::Failed { .. }));
        // 检查的人两次都没按格式回答，不能当成通过。
        assert!(say(&team.replied(2, "看起来不错")));
        team.replied(2, "真的不错");
        assert_eq!(team.verdict.clone().unwrap().ok, None);
        assert!(team.is_ready());
    }

    #[test]
    fn nothing_changed_means_nothing_to_check() {
        let mut team = team(&[("claude", "一")], Checker::Auto);
        team.start_ready();
        team.replied(0, "不用改");
        assert!(team.merged(0, &[], false).is_empty());
        assert!(team.is_ready());
        for _ in 0..=MAX_TRIES {
            team.resumed(0);
            team.replied(0, "x");
            team.merged(0, &["a".into()], true);
        }
        assert!(matches!(
            &team.runs[0].status,
            Status::Failed { ask: Some(_), .. }
        ));
    }

    #[test]
    fn vendor_follows_the_model() {
        assert_eq!(vendor("claude", "default"), Some("anthropic"));
        assert_eq!(vendor("claude", "deepseek-v4"), Some("deepseek"));
        assert_eq!(vendor("codex", "gpt-5.6-sol"), Some("openai"));
        assert_eq!(vendor("codex", "mystery"), None);
        assert_eq!(vendor("deepseek", "deepseek-r1-distill-qwen-32b"), None);
        assert_eq!(vendor("grok", ""), Some("xai"));
        assert_eq!(vendor("nova", ""), None);
    }
}
