use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use crate::links::SafeLinks as _;
use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{InputEvent, Textarea, TextareaState},
        resizable::{h_resizable, resizable_panel},
        spinner::Spinner,
        text::TextView,
    },
    prelude::*,
    *,
};
use nova_agents::{AgentKind, Prompt, SnapshotError, TurnEnd};
use nova_core::{Attachment, tr};
use nova_documents::Control;
use nova_store::{AgentRecord, SessionSummary, Store};
use nova_team::{
    Action, Applied, CheckedBy, Disk, Duty, EditRule, Keep, MergeOutcome, Status, Team, vendor,
};
use serde::{Deserialize, Serialize};

use super::{KEY, MemberHost, disk, form::Form};
use crate::{
    agent::{
        AgentEventKind, AgentHost, AgentView, ChangesEvent, ChangesView, Downloaded, Downloads,
        Restored, Services, brand_icon,
    },
    attachments::Source,
    composer::{Worker, composer, send_button, stop_button, worker_picker},
    handoff,
    model::SharedModels,
    reply_text::shown,
};

/// 窗口比这窄时，结果和进度不并排。
const SIDE_BY_SIDE: Pixels = px(1000.);
const TITLE_CHARS: usize = 30;

fn placeholder(started: bool) -> &'static str {
    if started {
        tr(
            "看过结果后，还想改什么就写在这里",
            "After looking at the result, say what else to change",
        )
    } else {
        tr(
            "说说要做什么，几个 AI 分头做好再合起来",
            "Say what you need. Several AIs do the parts and combine them",
        )
    }
}

pub enum TeamEvent {
    /// 用户发出了一条消息，第一条决定标题。
    Sent(SessionSummary),
    Record(AgentRecord),
    /// 还没开始时，用户改选了别的。
    Switch {
        worker: Worker,
        text: String,
        attachments: Vec<Attachment>,
    },
    SaveFailed(String),
}

impl EventEmitter<TeamEvent> for TeamView {}

/// 存下来的内容。
#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    team: Team,
    /// 对比结果用的起点。还没准备好时为空。
    base: String,
    /// 放进用户文件夹的最近一次，可以撤回。
    applied: Option<Applied>,
    /// 太大，没能带过来的文件。
    skipped: Vec<String>,
}

/// 读写硬盘的事，一件一件做。
#[derive(Clone)]
enum Job {
    Begin,
    Prepare(usize),
    Merge(usize),
    Apply(Option<Keep>),
    Undo,
    /// 再改之前，先带上用户自己这段时间的修改。
    More(String),
}

enum Done {
    Begun(String),
    Prepared(usize, String),
    Merged(usize, MergeOutcome),
    Applied(Applied),
    Conflicts(Vec<String>),
    Undone(Vec<String>),
    Synced(String, String),
}

/// 打开成员的会话之后要做的。
enum Then {
    Show,
    Retry,
    Ask(String),
}

pub struct TeamView {
    id: String,
    store: Store,
    host: Arc<dyn AgentHost>,
    models: SharedModels,
    pub(super) form: Form,
    saved: Option<Saved>,
    disk: Option<Disk>,
    /// 打开着的成员会话，用 `runs` 里的位置表示。
    members: HashMap<usize, Entity<AgentView>>,
    subscriptions: Vec<Subscription>,
    /// 正在看哪个成员。
    showing: Option<usize>,
    jobs: VecDeque<Job>,
    working: Option<Job>,
    /// 合并时出错（不是冲突），再试时直接重新合。
    merge_again: HashSet<usize>,
    /// 用户也改过的文件，等他决定用哪一份。
    conflicts: Vec<String>,
    error: Option<SharedString>,
    note: Option<SharedString>,
    changes: Entity<ChangesView>,
    show_changes: bool,
    input: Entity<TextareaState>,
    hinted: bool,
    attachments: Vec<Attachment>,
    /// 正在后台读取的文件数量，读完才能发。
    reading: usize,
    scroll: ScrollHandle,
    seen: Seen,
}

/// 上次画的时候有哪些，多出来的要让用户看得到。
#[derive(Default, PartialEq)]
struct Seen {
    runs: usize,
    /// 等用户处理的成员，以及等的是哪一件事。
    asking: Vec<(usize, Option<u64>)>,
    /// 结果和它的说明一共有几样，还没有结果时是 0。
    result: usize,
}

impl TeamView {
    pub fn new(
        id: String,
        services: Services,
        recent: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let Services {
            host,
            models,
            store,
        } = services;
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .submit_on_enter(true)
                .placeholder(placeholder(false))
        });
        let changes = cx.new(|cx| ChangesView::new(cx).pending());
        let downloads = Downloads::shared(&host, &store, cx);
        let subscriptions = vec![
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => this.send(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            }),
            cx.subscribe_in(&changes, window, |this, _, event, window, cx| match event {
                ChangesEvent::Comments(text) => {
                    if !this.more(text.clone(), window, cx) {
                        this.set_draft(text.clone(), Vec::new(), window, cx);
                    }
                }
                ChangesEvent::Accepted(_) | ChangesEvent::Undone => {}
            }),
            // 在别处下载好一家，这里马上能选。
            cx.subscribe(&downloads, |this, _, _: &Downloaded, cx| {
                if this.saved.is_none() {
                    this.check(cx);
                }
            }),
        ];
        let this = Self {
            id,
            store,
            host,
            models,
            form: Form::new(recent),
            saved: None,
            disk: None,
            members: HashMap::new(),
            subscriptions,
            showing: None,
            jobs: VecDeque::new(),
            working: None,
            merge_again: HashSet::new(),
            conflicts: Vec::new(),
            error: None,
            note: None,
            changes,
            show_changes: false,
            input,
            hinted: false,
            attachments: Vec::new(),
            reading: 0,
            scroll: ScrollHandle::new(),
            seen: Seen::default(),
        };
        this.check(cx);
        this
    }

    /// 从存下的内容打开。上次没做完的停在那里，等用户点继续。
    pub fn restore(
        &mut self,
        record: &AgentRecord,
        data: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let mut saved: Saved = serde_json::from_str(data).map_err(|error| error.to_string())?;
        let folder = PathBuf::from(&record.cwd);
        self.disk = Some(disk(&*self.host, &self.id, folder.clone()));
        self.form.folder = Some(folder);
        let actions = saved.team.reopen();
        self.saved = Some(saved);
        self.track(cx);
        self.perform(actions, window, cx);
        Ok(())
    }

    /// 看每一家能不能用。
    fn check(&self, cx: &mut Context<Self>) {
        for kind in AgentKind::ALL {
            let host = self.host.clone();
            cx.spawn(async move |this, cx| {
                let setup = cx.background_spawn(async move { host.check(kind) }).await;
                let _ = this.update(cx, |this, cx| {
                    this.form.setups.insert(kind, setup);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    // ---- 给外面用的 ----

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        // 可能刚在别处下载好一家。
        if self.saved.is_none() {
            self.check(cx);
        }
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    pub fn language_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let started = self.saved.is_some();
        self.input.update(cx, |input, cx| {
            input.set_placeholder(placeholder(started), window, cx)
        });
        for member in self.members.values() {
            member.update(cx, |member, cx| member.language_changed(window, cx));
        }
        self.form.language_changed(window, cx);
        cx.notify();
    }

    pub fn set_draft(
        &mut self,
        text: String,
        attachments: Vec<Attachment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.input.update(cx, |input, cx| {
            let end = text.len();
            input.set_value(text, window, cx);
            input.set_selected_range(end..end, cx);
        });
        self.attachments.extend(attachments);
        cx.notify();
    }

    /// 从单个 AI 改过来时带着的文件。副本里没有它们，所以把内容读进来。
    pub fn add_files(&mut self, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        for path in files {
            self.reading += 1;
            cx.spawn(async move |this, cx| {
                let load = async move { Source::File(path).load(Control::default()) };
                let loaded = cx.background_spawn(load).await;
                let _ = this.update(cx, |this, cx| {
                    this.reading -= 1;
                    match loaded {
                        Ok(attachment) => this.attachments.push(attachment),
                        Err(error) => this.error = Some(error.into()),
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub fn has_draft(&self, cx: &App) -> bool {
        !self.input.read(cx).value().trim().is_empty()
            || (self.saved.is_none() && (self.reading > 0 || !self.attachments.is_empty()))
            || self.changes.read(cx).has_comments()
    }

    pub fn is_running(&self) -> bool {
        self.working.is_some()
            || !self.jobs.is_empty()
            || self
                .saved
                .as_ref()
                .is_some_and(|saved| saved.team.is_active())
    }

    /// 有成员在等用户审批、回答、下载或登录。
    pub fn needs_user(&self, cx: &App) -> bool {
        self.members
            .values()
            .any(|member| member.read(cx).needs_user(cx))
    }

    /// 被删除：停下所有人，清掉副本和记录。
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.jobs.clear();
        for (_, member) in self.members.drain() {
            member.update(cx, |member, cx| member.close(cx));
        }
        if let Some(disk) = self.disk.take() {
            cx.background_spawn(async move { disk.remove() }).detach();
        }
    }

    #[cfg(test)]
    pub fn asking(&self, cx: &App) -> Vec<Entity<AgentView>> {
        let members = self.members.values();
        members
            .filter(|member| member.read(cx).needs_approval())
            .cloned()
            .collect()
    }

    /// 结果做好了，而且有改动。
    #[cfg(test)]
    pub fn can_apply(&self, cx: &App) -> bool {
        self.can_change() && self.changes.read(cx).file_count(cx) > 0
    }

    // ---- 开始 ----

    pub(super) fn pick_folder(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    this.form.folder = Some(path);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn can_send(&self, cx: &App) -> bool {
        let empty = self.input.read(cx).value().trim().is_empty();
        let possible = match &self.saved {
            Some(_) => self.can_change(),
            None => self.form.folder.is_some() && self.form.roster(cx).is_some(),
        };
        !empty && self.reading == 0 && possible && !crate::update::blocked(cx)
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_send(cx) {
            return;
        }
        let text = self.input.read(cx).value().trim().to_string();
        let sent = match self.saved {
            Some(_) => self.more(text, window, cx),
            None => self.start(text, window, cx),
        };
        if sent {
            self.input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    fn start(&mut self, goal: String, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let (Some(folder), Some(roster)) = (self.form.folder.clone(), self.form.roster(cx)) else {
            return false;
        };
        let line = handoff::title(&goal);
        let summary = SessionSummary {
            id: self.id.clone(),
            title: line.chars().take(TITLE_CHARS).collect(),
        };
        let record = AgentRecord {
            agent: KEY.into(),
            cwd: folder.to_string_lossy().into_owned(),
            remote: None,
            baseline: None,
        };
        drop(self.store.create_session(summary.clone()));
        drop(self.store.save_agent_record(&self.id, record.clone()));
        self.disk = Some(disk(&*self.host, &self.id, folder));
        self.saved = Some(Saved {
            team: Team::new(goal, roster),
            base: String::new(),
            applied: None,
            skipped: Vec::new(),
        });
        self.save(cx);
        cx.emit(TeamEvent::Record(record));
        cx.emit(TeamEvent::Sent(summary));
        self.queue(Job::Begin, window, cx);
        true
    }

    /// 可以再改、放进文件夹或撤回：没有人在做，也没有要先处理的。
    fn can_change(&self) -> bool {
        let ready = self
            .saved
            .as_ref()
            .is_some_and(|saved| saved.team.is_ready());
        ready && !self.is_running()
    }

    fn more(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.can_change() || crate::update::blocked(cx) {
            return false;
        }
        self.queue(Job::More(text), window, cx);
        true
    }

    fn save(&self, cx: &mut Context<Self>) {
        let Some(saved) = &self.saved else { return };
        let Ok(data) = serde_json::to_string(saved) else {
            return;
        };
        let write = self
            .store
            .save_agent_entry(&self.id, 0, saved.team.goal.clone(), data);
        cx.spawn(async move |this, cx| {
            if let Ok(Err(error)) = write.await {
                let _ = this.update(cx, |_, cx| {
                    cx.emit(TeamEvent::SaveFailed(error.to_string()))
                });
            }
        })
        .detach();
        cx.notify();
    }

    // ---- 硬盘 ----

    fn queue(&mut self, job: Job, window: &mut Window, cx: &mut Context<Self>) {
        self.jobs.push_back(job);
        self.pump(window, cx);
    }

    fn pump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let (Some(saved), Some(disk)) = (&self.saved, &self.disk) else {
            return;
        };
        if self.working.is_some() {
            return;
        }
        let Some(job) = self.jobs.pop_front() else {
            let busy = self.is_running();
            self.changes
                .update(cx, |changes, cx| changes.set_busy(busy, cx));
            return;
        };
        self.working = Some(job.clone());
        self.error = None;
        self.note = None;
        self.conflicts.clear();
        self.changes
            .update(cx, |changes, cx| changes.set_busy(true, cx));
        let (disk, folder) = (disk.clone(), self.form.folder.clone().unwrap_or_default());
        let (base, applied) = (saved.base.clone(), saved.applied.clone());
        let (run_base, checks) = match &job {
            Job::Prepare(index) | Job::Merge(index) => {
                let run = &saved.team.runs[*index];
                (
                    run.base.clone().unwrap_or_default(),
                    run.duty == Duty::Check,
                )
            }
            _ => Default::default(),
        };
        let result = cx.background_spawn(async move {
            Ok::<_, SnapshotError>(match job {
                Job::Begin => Done::Begun(disk.begin(&folder)?),
                Job::Prepare(index) => {
                    let patch_from = checks.then_some(base.as_str());
                    Done::Prepared(index, disk.prepare(index, patch_from)?)
                }
                Job::Merge(index) => Done::Merged(index, disk.merge(index, &run_base, &base)?),
                Job::Apply(keep) => match disk.apply(&base, keep)? {
                    Ok(applied) => Done::Applied(applied),
                    Err(conflicts) => Done::Conflicts(conflicts),
                },
                Job::Undo => match applied {
                    Some(applied) => Done::Undone(disk.undo(&applied)?.kept),
                    None => Done::Undone(Vec::new()),
                },
                Job::More(text) => Done::Synced(disk.sync(&base)?, text),
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = result.await;
            let _ = this.update_in(cx, |this, window, cx| this.job_done(result, window, cx));
        })
        .detach();
    }

    fn job_done(
        &mut self,
        result: Result<Done, SnapshotError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let job = self.working.take();
        let Some(saved) = &mut self.saved else { return };
        let mut actions = Vec::new();
        match result {
            Ok(Done::Begun(base)) => {
                saved.base = base;
                actions = saved.team.start_ready();
                self.track(cx);
            }
            Ok(Done::Prepared(index, base)) => {
                saved.team.runs[index].base = Some(base);
                // 准备的时候用户可能点了停止。
                if saved.team.runs[index].status == Status::Running {
                    self.start_member(index, window, cx);
                }
            }
            Ok(Done::Merged(index, merged)) => {
                saved.team.runs[index].base = Some(merged.base);
                for path in merged.skipped {
                    if !saved.skipped.contains(&path) {
                        saved.skipped.push(path);
                    }
                }
                actions = saved.team.merged(index, &merged.conflicts, merged.changed);
                self.changes.update(cx, |changes, cx| changes.refresh(cx));
            }
            Ok(Done::Applied(applied)) => {
                saved.base = applied.base.clone();
                saved.applied = Some(applied);
                self.note = Some(
                    tr(
                        "已经放进你的文件夹。",
                        "The changes are now in your folder.",
                    )
                    .into(),
                );
                self.discard_copies(cx);
                self.track(cx);
            }
            Ok(Done::Conflicts(conflicts)) => self.conflicts = conflicts,
            Ok(Done::Undone(kept)) => {
                if let Some(applied) = saved.applied.take() {
                    saved.base = applied.old_base;
                }
                let mut note = tr(
                    "已经撤回，结果还留在这里。",
                    "Taken back. The result is still here.",
                )
                .to_string();
                if !kept.is_empty() {
                    note.push_str(&format!(
                        "{}{}",
                        tr(
                            "这些文件之后又改过，没有动：",
                            " These files were edited since and left alone: "
                        ),
                        kept.join(", ")
                    ));
                }
                self.note = Some(note.into());
                self.track(cx);
            }
            Ok(Done::Synced(base, text)) => {
                saved.base = base;
                actions = saved.team.more(text);
                self.track(cx);
            }
            Err(error) => match job {
                Some(Job::Prepare(index)) => saved.team.failed(index, error.to_string()),
                Some(Job::Merge(index)) => {
                    self.merge_again.insert(index);
                    saved.team.failed(index, error.to_string());
                }
                _ => self.error = Some(error.to_string().into()),
            },
        }
        self.save(cx);
        self.perform(actions, window, cx);
        self.pump(window, cx);
    }

    /// 结果和它的起点变了，重新对比。
    fn track(&mut self, cx: &mut Context<Self>) {
        let (Some(saved), Some(disk)) = (&self.saved, &self.disk) else {
            return;
        };
        if !saved.base.is_empty() {
            let (result, base) = (Arc::new(disk.result().clone()), saved.base.clone());
            self.changes
                .update(cx, |changes, cx| changes.track(result, base, cx));
        }
    }

    /// 已经放进文件夹，各人的副本用不着了。对话还留着。
    fn discard_copies(&mut self, cx: &mut Context<Self>) {
        self.showing = None;
        self.members.clear();
        if let (Some(disk), Some(saved)) = (self.disk.clone(), &self.saved) {
            let count = saved.team.runs.len();
            // 等程序退出，否则 Windows 上删不掉。没删掉的和整个会话一起删。
            let timer = cx
                .background_executor()
                .timer(std::time::Duration::from_secs(6));
            cx.background_spawn(async move {
                timer.await;
                disk.remove_copies(count);
            })
            .detach();
        }
    }

    // ---- 成员 ----

    fn perform(&mut self, actions: Vec<Action>, window: &mut Window, cx: &mut Context<Self>) {
        for action in actions {
            match action {
                Action::Start(index) => self.jobs.push_back(Job::Prepare(index)),
                Action::Merge(index) => self.jobs.push_back(Job::Merge(index)),
                Action::Say(index, text) => self.open_member(index, Then::Ask(text), window, cx),
            }
        }
        self.pump(window, cx);
    }

    fn start_member(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(saved) = &mut self.saved else { return };
        let mut text = saved.team.prompt(index);
        if let Some(disk) = &self.disk {
            text = disk.without_copy_paths(&text);
        }
        let run = &mut saved.team.runs[index];
        let Some(kind) = AgentKind::from_key(&run.agent) else {
            let reason = format!("{}: {}", tr("没有这个 AI", "Unknown AI"), run.agent);
            saved.team.failed(index, reason);
            return;
        };
        run.session = uuid::Uuid::new_v4().to_string();
        let session = SessionSummary {
            id: run.session.clone(),
            title: run.title.clone(),
        };
        drop(self.store.create_member(&self.id, session));
        let Some(member) = self.add_member(index, None, window, cx) else {
            return;
        };
        let attachments = self.attachments.clone();
        member.update(cx, |member, cx| {
            member.set_kind(kind, cx);
            let prompt = Prompt {
                attachments,
                ..Prompt::from(text)
            };
            member.submit_when_ready(prompt, cx);
        });
    }

    fn add_member(
        &mut self,
        index: usize,
        restored: Option<Restored>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<AgentView>> {
        let run = &self.saved.as_ref()?.team.runs[index];
        let folder = self.disk.as_ref()?.copy_folder(index);
        let rule = match run.duty.edits() {
            true => EditRule::AllowIn(folder.clone()),
            false => EditRule::Refuse,
        };
        let host = Arc::new(MemberHost {
            folder: self.form.folder.clone()?,
            inner: self.host.clone(),
            store: self.host.snapshots().join(&self.id),
        });
        let services = Services {
            host,
            models: self.models.clone(),
            store: self.store.clone(),
        };
        let session = run.session.clone();
        let member = cx.new(|cx| {
            let mut view = AgentView::new(session, services, vec![folder], restored, window, cx);
            view.join_team(rule);
            view
        });
        self.subscriptions.push(cx.subscribe_in(
            &member,
            window,
            move |this, member, event, window, cx| {
                this.on_member_event(index, member, event, window, cx)
            },
        ));
        self.subscriptions
            .push(cx.observe(&member, |_, _, cx| cx.notify()));
        self.members.insert(index, member.clone());
        Some(member)
    }

    /// 打开成员的会话。重新启动 Nova 之后，对话要先从存储里读出来。
    fn open_member(
        &mut self,
        index: usize,
        then: Then,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.members.contains_key(&index) {
            self.member_opened(index, then, cx);
            return;
        }
        let Some(saved) = &self.saved else { return };
        let run = &saved.team.runs[index];
        let (session, agent) = (run.session.clone(), run.agent.clone());
        let (entries, records) = (
            self.store.agent_entries(&session),
            self.store.agent_records(),
        );
        cx.spawn_in(window, async move |this, cx| {
            let entries = entries.await.ok().and_then(Result::ok).unwrap_or_default();
            let records = records.await.ok().and_then(Result::ok).unwrap_or_default();
            let record = records.into_iter().find(|(id, _)| *id == session);
            let _ = this.update_in(cx, |this, window, cx| {
                let entries = entries.iter().map(|row| serde_json::from_str(row));
                if let (Some((_, record)), Some(kind), Ok(entries)) = (
                    record,
                    AgentKind::from_key(&agent),
                    entries.collect::<Result<Vec<_>, _>>(),
                ) && !this.members.contains_key(&index)
                {
                    let restored = Restored {
                        kind,
                        record,
                        entries,
                    };
                    this.add_member(index, Some(restored), window, cx);
                }
                this.member_opened(index, then, cx);
            });
        })
        .detach();
    }

    fn member_opened(&mut self, index: usize, then: Then, cx: &mut Context<Self>) {
        let Some(member) = self.members.get(&index).cloned() else {
            if let Some(saved) = &mut self.saved {
                let reason = tr("它的对话读不出来了", "Its conversation could not be read");
                saved.team.failed(index, reason.into());
            }
            cx.notify();
            return;
        };
        match then {
            Then::Show => self.showing = Some(index),
            Then::Retry => member.update(cx, |member, cx| member.retry(cx)),
            Then::Ask(text) => {
                member.update(cx, |member, cx| member.submit_when_ready(text.into(), cx))
            }
        }
        cx.notify();
    }

    fn on_member_event(
        &mut self,
        index: usize,
        member: &Entity<AgentView>,
        event: &AgentEventKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(saved) = &mut self.saved else { return };
        let run = &mut saved.team.runs[index];
        let actions = match event {
            AgentEventKind::Started if run.status != Status::Running => {
                saved.team.resumed(index);
                Vec::new()
            }
            AgentEventKind::Finished(TurnEnd::Done) => {
                let (reply, model) = member.read_with(cx, |m, _| (m.last_reply(), m.model()));
                run.vendor = vendor(&run.agent, &model).map(Into::into);
                saved.team.replied(index, &reply)
            }
            AgentEventKind::Finished(TurnEnd::Cancelled)
                if !saved.team.paused && member.read(cx).was_refused() =>
            {
                saved.team.refused(index)
            }
            AgentEventKind::Finished(_) => {
                let reason = member.read(cx).last_error();
                let reason = reason.unwrap_or_else(|| tr("没有做完", "Not finished").into());
                saved.team.failed(index, reason);
                Vec::new()
            }
            AgentEventKind::SaveFailed(error) => {
                cx.emit(TeamEvent::SaveFailed(error.clone()));
                return;
            }
            _ => return cx.notify(),
        };
        self.save(cx);
        self.perform(actions, window, cx);
    }

    /// 停下所有人，已经合好的留着。
    fn stop(&mut self, cx: &mut Context<Self>) {
        let Some(saved) = &mut self.saved else { return };
        saved.team.paused = true;
        // 还在准备副本的不再开始。正在合并的让它合完。
        self.jobs.retain(|job| !matches!(job, Job::Prepare(_)));
        for index in 0..saved.team.runs.len() {
            if saved.team.runs[index].status != Status::Running {
                continue;
            }
            match self.members.get(&index) {
                Some(member) if member.read(cx).is_running() => {
                    member.update(cx, |member, cx| member.stop(cx))
                }
                member => {
                    if let Some(member) = member {
                        member.update(cx, |member, cx| member.stop(cx));
                    }
                    saved.team.failed(index, tr("已停止", "Stopped").into());
                }
            }
        }
        self.save(cx);
    }

    /// 接着做：没做完的再试一次，还没开始的开始。
    fn resume(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(saved) = &mut self.saved else { return };
        saved.team.paused = false;
        if saved.base.is_empty() {
            self.queue(Job::Begin, window, cx);
            return;
        }
        for index in 0..saved.team.runs.len() {
            self.retry(index, window, cx);
        }
        let actions = self.saved.as_mut().map(|saved| saved.team.start_ready());
        self.save(cx);
        self.perform(actions.unwrap_or_default(), window, cx);
    }

    fn retry(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(saved) = &mut self.saved else { return };
        let run = &mut saved.team.runs[index];
        let Status::Failed { ask, .. } = run.status.clone() else {
            return;
        };
        if self.merge_again.remove(&index) {
            run.status = Status::Merging;
            self.queue(Job::Merge(index), window, cx);
        } else if run.session.is_empty() {
            run.status = Status::Running;
            self.queue(Job::Prepare(index), window, cx);
        } else {
            run.status = Status::Running;
            self.open_member(index, ask.map_or(Then::Retry, Then::Ask), window, cx);
        }
    }

    fn skip(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let changed = self.changes.read(cx).file_count(cx) > 0;
        let Some(saved) = &mut self.saved else { return };
        saved.team.paused = false;
        let actions = saved.team.skip(index, changed);
        self.save(cx);
        self.perform(actions, window, cx);
    }

    // ---- 显示 ----

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let back = self.showing.map(|_| {
            Button::new("team-back")
                .ghost()
                .small()
                .icon(IconName::ArrowLeft)
                .label(tr("返回分工", "Back to the team"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.showing = None;
                    cx.notify();
                }))
        });
        let started = self.saved.is_some() && self.showing.is_none();
        let count = self.changes.read(cx).file_count(cx);
        let folder = self.form.folder.clone().filter(|_| started).map(|folder| {
            let name = folder
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
            Button::new("team-open-folder")
                .ghost()
                .small()
                .icon(IconName::FolderOpen)
                .label(name.unwrap_or_default())
                .tooltip(tr("打开工作文件夹", "Open the working folder"))
                .on_click(move |_, _, cx| cx.open_with_system(&folder))
        });
        div()
            .px_3()
            .py_2()
            .flex()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .children(back)
            .when(self.showing.is_none(), |this| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_1()
                        .text_sm()
                        .child(Icon::new(gpui_kit::assets::IconName::Users).small())
                        .child(Worker::Team.label()),
                )
            })
            .children(folder)
            .child(div().flex_1())
            .children(started.then(|| {
                Button::new("team-changes")
                    .ghost()
                    .small()
                    .label(format!("{} ({count})", tr("改动", "Changes")))
                    .selected(self.show_changes)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_changes = !this.show_changes;
                        cx.notify();
                    }))
            }))
    }

    fn card(&self, cx: &App) -> Div {
        div()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
    }

    fn render_run(
        &self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let saved = self.saved.as_ref()?;
        let run = &saved.team.runs[index];
        let (muted, danger) = (cx.theme().muted_foreground, cx.theme().danger);
        let kind = AgentKind::from_key(&run.agent);
        let name = kind
            .map_or(run.agent.as_str(), |kind| kind.label())
            .to_string();
        let member = self.members.get(&index).cloned();
        let queued = self
            .working
            .iter()
            .chain(&self.jobs)
            .any(|job| matches!(job, Job::Prepare(at) if *at == index));
        let (state, color) = match &run.status {
            Status::Waiting => (tr("等前面的做完", "Waiting for others").to_string(), muted),
            Status::Running if queued => {
                (tr("正在准备副本", "Preparing a copy").to_string(), muted)
            }
            Status::Running => (
                member.as_ref().map_or_else(String::new, |member| {
                    let member = member.read(cx);
                    match member.needs_user(cx) {
                        true => tr("等你处理", "Needs you").into(),
                        false => member.activity(),
                    }
                }),
                muted,
            ),
            Status::Merging => (tr("正在合起来", "Combining").into(), muted),
            Status::Done => (tr("做完了", "Done").into(), muted),
            Status::Failed { reason, .. } => (reason.clone(), danger),
            Status::Skipped => (tr("已跳过", "Skipped").into(), muted),
        };
        let active = matches!(run.status, Status::Running | Status::Merging);
        let failed = matches!(run.status, Status::Failed { .. });
        // 检查和分工的回复是固定格式，结论另外显示。
        let reply = (run.status == Status::Done && run.duty.edits() && !run.reply.is_empty())
            .then(|| SharedString::from(shown(&run.reply).into_owned()));
        let can_skip = failed && run.duty != Duty::Plan;
        let requests = member.filter(|member| member.read(cx).needs_user(cx));
        let requests = requests.map(|member| {
            let cards = member.update(cx, |member, cx| member.render_requests(window, cx));
            // 每个成员的按钮编号一样，要用外层区分开。
            div()
                .id(("team-requests", index))
                .flex()
                .flex_col()
                .gap_2()
                .children(cards)
        });
        let head = div()
            .flex()
            .items_center()
            .gap_2()
            .children(kind.map(|kind| brand_icon(kind).small()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(SharedString::from(run.title.clone())),
            )
            .child(div().flex_none().text_sm().text_color(muted).child(name))
            .children(active.then(|| Spinner::new().xsmall()))
            .children((!run.session.is_empty()).then(|| {
                Button::new(("team-open", index))
                    .ghost()
                    .small()
                    .label(tr("看过程", "View work"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_member(index, Then::Show, window, cx)
                    }))
            }));
        Some(
            self.card(cx)
                .child(head)
                .child(div().text_sm().text_color(color).child(state))
                // 不说明的话，第二次批准看起来和第一次一样。
                .children((active && run.clash).then(|| {
                    div().text_sm().text_color(muted).child(tr(
                        "和别人改了同一处，它正在把两边合到一起，可能会再问你一次。",
                        "Another AI changed the same lines. It is combining both and may ask you again.",
                    ))
                }))
                .children(reply.map(|reply| {
                    div()
                        .text_sm()
                        .max_h(px(200.))
                        .overflow_hidden()
                        .child(TextView::markdown(("team-reply", index), reply).safe_links())
                }))
                .children(requests)
                .when(failed, |this| {
                    this.child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                Button::new(("team-retry", index))
                                    .small()
                                    .label(tr("再试一次", "Try again"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if let Some(saved) = &mut this.saved {
                                            saved.team.paused = false;
                                        }
                                        this.retry(index, window, cx);
                                        this.save(cx);
                                    })),
                            )
                            .children(can_skip.then(|| {
                                Button::new(("team-skip", index))
                                    .ghost()
                                    .small()
                                    .label(tr("不要这一件了", "Leave this out"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.skip(index, window, cx)
                                    }))
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_verdict(&self, cx: &App) -> Option<AnyElement> {
        let verdict = self.saved.as_ref()?.team.verdict.as_ref()?;
        let (title, color) = match verdict.ok {
            Some(true) => (
                tr("检查过了，没发现问题", "Checked: no problems found"),
                cx.theme().success,
            ),
            Some(false) => (
                tr("检查发现还有问题", "The check still found problems"),
                cx.theme().warning,
            ),
            None => (
                tr(
                    "检查了，但没有给出明确结论",
                    "Checked, but without a clear conclusion",
                ),
                cx.theme().warning,
            ),
        };
        let by = match verdict.by {
            CheckedBy::Other => tr(
                "由另一家的 AI 检查。",
                "Checked by an AI from another maker.",
            ),
            CheckedBy::Same => tr(
                "检查的和动手的有同一家的 AI，可能会看漏同样的问题。",
                "The checker shares a maker with some of the work, so it may miss the same mistakes.",
            ),
            CheckedBy::Unknown => tr(
                "不能确定检查的是不是另一家的 AI。",
                "It is not certain that another maker did the check.",
            ),
        };
        let problems = verdict
            .problems
            .iter()
            .map(|problem| div().text_sm().child(format!("· {problem}")));
        Some(
            self.card(cx)
                .child(div().text_color(color).child(title))
                .child(
                    div()
                        .text_sm()
                        .child(SharedString::from(verdict.summary.clone())),
                )
                .children(problems)
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(by),
                )
                .into_any_element(),
        )
    }

    /// 做完之后：放进文件夹，或者撤回。
    fn render_result(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let saved = self.saved.as_ref()?;
        let changes = self.changes.read(cx);
        let (count, (added, removed)) = (changes.file_count(cx), changes.line_count(cx));
        let free = self.can_change();
        let text = match count {
            _ if !free => return None,
            0 if saved.applied.is_some() => tr(
                "你的文件夹已经是最新的结果。",
                "Your folder has the latest result.",
            )
            .to_string(),
            0 => tr("没有文件需要改动。", "No files needed to change.").to_string(),
            _ => format!(
                "{}{count} {}  +{added} −{removed}",
                tr("一共改了 ", "Changed "),
                tr(
                    "个文件，还没有动你的文件夹。",
                    "files. Your folder has not been touched yet."
                )
            ),
        };
        let conflicts = (!self.conflicts.is_empty()).then(|| {
            let keep = |id: &'static str, label, keep| {
                Button::new(id).small().label(label).on_click(cx.listener(
                    move |this, _, window, cx| this.queue(Job::Apply(Some(keep)), window, cx),
                ))
            };
            div()
                .flex()
                .flex_col()
                .gap_2()
                .text_sm()
                .child(format!(
                    "{}{}",
                    tr(
                        "这些文件你自己也改过同样的地方，还没有放进去：",
                        "You edited the same places in these files, so nothing was copied yet: "
                    ),
                    self.conflicts.join(", ")
                ))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(keep(
                            "keep-mine",
                            tr("这些用我的", "Keep mine for these"),
                            Keep::Mine,
                        ))
                        .child(keep(
                            "keep-theirs",
                            tr("这些用 AI 的", "Use the AI's for these"),
                            Keep::Theirs,
                        )),
                )
        });
        let button = |id: &'static str, label| Button::new(id).small().label(label);
        let apply = (count > 0 && conflicts.is_none()).then(|| {
            button("team-apply", tr("放进我的文件夹", "Put into my folder"))
                .primary()
                .on_click(
                    cx.listener(|this, _, window, cx| this.queue(Job::Apply(None), window, cx)),
                )
        });
        let review = (count > 0 && !self.show_changes).then(|| {
            button("team-review", tr("看改动", "Review changes")).on_click(cx.listener(
                |this, _, _, cx| {
                    this.show_changes = true;
                    cx.notify();
                },
            ))
        });
        let open = self.disk.as_ref().filter(|_| count > 0).map(|disk| {
            let folder = disk.result_folder();
            button("team-open-result", tr("打开结果看看", "Open the result"))
                .tooltip(tr(
                    "这是一份副本，可以先打开试试",
                    "This is a copy you can open and try first",
                ))
                .on_click(move |_, _, cx| cx.open_with_system(&folder))
        });
        let undo = saved.applied.is_some().then(|| {
            button(
                "team-undo",
                tr("撤回刚才放进去的", "Take back the last one"),
            )
            .on_click(cx.listener(|this, _, window, cx| this.queue(Job::Undo, window, cx)))
        });
        Some(
            self.card(cx)
                .child(text)
                .children(conflicts)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .children(apply)
                        .children(review)
                        .children(open)
                        .children(undo),
                )
                .into_any_element(),
        )
    }

    fn render_progress(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(saved) = &self.saved else {
            let error = self.error.clone();
            return div()
                .size_full()
                .flex()
                .flex_col()
                .child(div().flex_1().min_h_0().child(self.form.render(cx)))
                .children(error.map(|error| {
                    div()
                        .px_4()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(error)
                }))
                .into_any_element();
        };
        let (goal, count) = (saved.team.goal.clone(), saved.team.runs.len());
        let skipped = (!saved.skipped.is_empty()).then(|| {
            format!(
                "{}{}",
                tr("这些文件太大，没有带过来：", "Too large to bring over: "),
                saved.skipped.join(", ")
            )
        });
        let doing = self.working.as_ref().and_then(|job| match job {
            Job::Begin => Some(tr("正在记录你的文件夹", "Recording your folder")),
            Job::Apply(_) => Some(tr("正在放进你的文件夹", "Copying into your folder")),
            Job::Undo => Some(tr("正在撤回", "Taking it back")),
            Job::More(_) => Some(tr("正在准备", "Getting ready")),
            Job::Prepare(_) | Job::Merge(_) => None,
        });
        // 停下来了，而且还有没做完的。
        let stuck = !self.is_running() && !saved.team.is_ready();
        let muted = cx.theme().muted_foreground;
        let runs: Vec<_> = (0..count)
            .filter_map(|index| self.render_run(index, window, cx))
            .collect();
        let result = self.render_result(cx);
        // 结果出来了，或者放进、撤回后多了一行说明。
        let shown = match &result {
            Some(_) => 1 + usize::from(self.note.is_some()) + usize::from(self.error.is_some()),
            None => 0,
        };
        let goal = div()
            .p_3()
            .rounded_lg()
            .bg(cx.theme().muted)
            .child(SharedString::from(goal));
        let doing = doing.map(|text| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .text_color(muted)
                .child(Spinner::new().small())
                .child(text)
        });
        let skipped = skipped.map(|text| div().text_sm().text_color(muted).child(text));
        let error = self.error.clone();
        let error = error.map(|error| div().text_sm().text_color(cx.theme().danger).child(error));
        let note = self.note.clone().map(|note| div().text_sm().child(note));
        let resume = stuck.then(|| {
            div().flex().child(
                Button::new("team-resume")
                    .primary()
                    .small()
                    .label(tr("继续没做完的", "Continue what is left"))
                    .on_click(cx.listener(|this, _, window, cx| this.resume(window, cx))),
            )
        });
        // 每一项直接放在滚动的框里，才能滚到其中一项。
        let mut items = vec![goal.into_any_element()];
        items.extend(runs);
        items.extend(doing.map(IntoElement::into_any_element));
        items.extend(self.render_verdict(cx));
        items.extend(skipped.map(IntoElement::into_any_element));
        items.extend(error.map(IntoElement::into_any_element));
        items.extend(note.map(IntoElement::into_any_element));
        items.extend(resume.map(IntoElement::into_any_element));
        items.extend(result);
        self.reveal(count, shown, items.len() - 1, window, cx);
        div()
            .id("team-progress")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .children(items.into_iter().map(|item| {
                div()
                    .w_full()
                    .max_w(px(760.))
                    .mx_auto()
                    .px_4()
                    .py(px(6.))
                    .child(item)
            }))
            .into_any_element()
    }

    /// 有人等着批准、多了一步或出了结果时，滚到那里。用户往上翻着看时，只为等他处理的事和结果打断。
    fn reveal(
        &mut self,
        runs: usize,
        result: usize,
        last: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let asking = self.members.iter();
        let asking = asking.filter(|(_, member)| member.read(cx).needs_user(cx));
        let mut asking: Vec<_> = asking
            .map(|(index, member)| (*index, member.read(cx).waiting_for()))
            .collect();
        asking.sort_unstable();
        let now = Seen {
            runs,
            asking,
            result,
        };
        if now == self.seen {
            return;
        }
        let at_bottom = self.scroll.max_offset().y + self.scroll.offset().y < px(80.);
        let new = now.asking.iter().find(|i| !self.seen.asking.contains(i));
        // 处理完一个，接着带到还在等的那一个。
        let fewer = now.asking.len() < self.seen.asking.len();
        let new = new.or(now.asking.first().filter(|_| fewer));
        let target = match new {
            Some((index, _)) => Some(index + 1),
            None if now.result > self.seen.result => Some(last),
            None => (now.runs > self.seen.runs && at_bottom).then_some(now.runs),
        };
        self.seen = now;
        if let Some(target) = target {
            let scroll = self.scroll.clone();
            // 要等新的内容画出来，才知道它有多高。有的内容晚一点才排好，过一会儿再对一次。
            cx.spawn_in(window, async move |this, cx| {
                for wait in [0, 60, 300] {
                    cx.background_executor()
                        .timer(Duration::from_millis(wait))
                        .await;
                    let _ = this.update_in(cx, |_, window, cx| {
                        let scroll = scroll.clone();
                        cx.on_next_frame(window, move |_, _, cx| {
                            scroll.scroll_to_item(target);
                            cx.notify();
                        });
                        cx.notify();
                    });
                }
            })
            .detach();
        }
    }

    fn render_composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        // 开始之后换人没有意义，要换就新建一个。
        let left = self.saved.is_none().then(|| {
            worker_picker(Worker::Team, move |worker, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    if worker == Worker::Team {
                        return;
                    }
                    let text = this.input.read(cx).value().to_string();
                    this.input
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    cx.emit(TeamEvent::Switch {
                        worker,
                        text,
                        attachments: std::mem::take(&mut this.attachments),
                    });
                });
            })
            .into_any_element()
        });
        let action = if self.is_running() {
            stop_button("stop-team", cx.listener(|this, _, _, cx| this.stop(cx)))
        } else {
            send_button("send-team")
                .disabled(!self.can_send(cx))
                .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
        };
        let attached = (self.saved.is_none() && (self.reading > 0 || !self.attachments.is_empty()))
            .then(|| {
                let chips = self.attachments.iter().enumerate().map(|(index, item)| {
                    Button::new(("team-attachment", index))
                        .small()
                        .label(item.name.clone())
                        .icon(IconName::Close)
                        .tooltip(tr("去掉", "Remove"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.attachments.remove(index);
                            cx.notify();
                        }))
                });
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(chips.collect::<Vec<_>>())
                    .children((self.reading > 0).then(|| {
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr("正在读取文件…", "Reading files…"))
                    }))
                    .into_any_element()
            });
        let input = Textarea::new(&self.input)
            .appearance(false)
            .aria_label(tr("任务", "Task"));
        div()
            .w_full()
            .max_w(px(760.))
            .mx_auto()
            .p_4()
            .child(composer(
                None,
                attached,
                input,
                left.into_iter().collect(),
                vec![action.into_any_element()],
                cx,
            ))
    }
}

impl Render for TeamView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let started = self.saved.is_some();
        if self.hinted != started {
            self.hinted = started;
            self.input.update(cx, |input, cx| {
                input.set_placeholder(placeholder(started), window, cx)
            });
        }
        let member = self.showing.and_then(|index| self.members.get(&index));
        let content = if let Some(member) = member {
            member.clone().into_any_element()
        } else {
            let main = div()
                .size_full()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(self.render_progress(window, cx)),
                )
                .child(self.render_composer(cx));
            match (
                started && self.show_changes,
                window.viewport_size().width >= SIDE_BY_SIDE,
            ) {
                (false, _) => main.into_any_element(),
                (true, false) => self.changes.clone().into_any_element(),
                (true, true) => h_resizable("team-panels")
                    .child(resizable_panel().child(main))
                    .child(resizable_panel().size(px(480.)).child(self.changes.clone()))
                    .into_any_element(),
            }
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_toolbar(cx))
            .child(div().flex_1().min_h_0().child(content))
    }
}
