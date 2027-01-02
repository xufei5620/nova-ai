use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::links::SafeLinks as _;
use futures_channel::mpsc::UnboundedReceiver;
use futures_util::{FutureExt as _, StreamExt as _};
use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        clipboard::Clipboard,
        diff::{Diff, DiffFile, DiffState},
        input::{InputEvent, Textarea, TextareaState},
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
        message_scroller::{MessageScroller, MessageScrollerState},
        progress::{Progress as ProgressBar, ProgressCircle},
        spinner::Spinner,
        text::{TextView, TextViewState},
    },
    prelude::*,
    *,
};
use nova_agents::{
    AgentCommand, AgentEvent, AgentHandle, AgentKind, Approval, AutoRun, ChoiceKind, ConfigOption,
    Entry, FieldAnswer, Gateway, History, LoginMethod, PermissionRequest, Prompt, QuestionRequest,
    SessionStart, Setup, SlashCommand, Snapshot, SnapshotError, ToolCall, ToolKind, ToolStatus,
    Transcript, Turn, TurnEnd, auto_run, file_patch, open_login, preview_change, relative_path,
};
use nova_core::{Attachment, AttachmentContent, tr};
use nova_store::{AgentRecord, SessionSummary, Store};
use nova_team::EditRule;
use serde::{Deserialize, Serialize};

use crate::model::SharedModels;

mod undo;
pub(super) use undo::exceptions;

use super::{
    AgentHost,
    changes::{ChangesEvent, ChangesView},
    commands,
    downloads::{Download, Downloaded, Downloads},
    labels::{
        brand_icon, choice_label, extra_label, is_unrestricted, mode_hint, plan_choice_label,
        scope_label, tool_icon,
    },
    model_picker::{Chosen, ModelPicker},
    question::{Answered, QuestionCard},
    steps,
};
use crate::{
    attachments::{ImageCache, Source, from_clipboard, read_image, to_file},
    composer::{
        PlaceChoice, Worker, composer, folder_project, place_picker, send_button, stop_button,
        worker_picker,
    },
    draft, handoff,
    reply_text::shown,
    side_panel::{self, Progress, SidePanel, Source as PanelSource, Step, StepState},
};

/// 两次界面刷新的最小间隔。期间到达的事件合并成一次更新。
const FRAME: Duration = Duration::from_millis(16);
/// 工作期间写盘的最小间隔。一轮结束时总会再写一次。
const SAVE_INTERVAL: Duration = Duration::from_secs(1);
/// 闲置这么久就结束进程，下次发消息时再恢复。
const IDLE_LIMIT: Duration = Duration::from_secs(15 * 60);
const TITLE_CHARS: usize = 30;
/// 工具输出在界面里最多显示的行数。
const OUTPUT_LINES: usize = 200;
const NODE_URL: &str = "https://nodejs.org/";
/// 失败后点“继续”时发出的话。
fn resume_text() -> &'static str {
    tr("继续", "Continue")
}

fn placeholder(kind: AgentKind, running: bool, steering: bool) -> SharedString {
    if running && !steering {
        return tr(
            "可以先发下一条，它做完这一轮就看",
            "Send the next message now. It reads it after this turn",
        )
        .into();
    }
    if running {
        return tr(
            "可以随时补充要求，它会边做边看",
            "Add to your request at any time",
        )
        .into();
    }
    format!(
        "{} {} {}",
        tr("和", "Work with"),
        kind.label(),
        tr("一起工作", "")
    )
    .trim_end()
    .to_string()
    .into()
}

pub enum AgentEventKind {
    /// 用户发出了一条消息。第一条消息决定标题。
    Sent(SessionSummary),
    /// 会话的设置有变化。
    Record(AgentRecord),
    /// 开始或不再等用户审批、回答。
    Approval,
    /// 发第一条消息之前换了文件夹。
    FolderChanged,
    /// 发第一条消息之前，用户改选了普通聊天。
    SwitchToChat {
        text: String,
        attachments: Vec<Attachment>,
        /// 还没读取的文件。
        files: Vec<PathBuf>,
    },
    /// 开始之后改由另一个接着做：在同一个文件夹开新会话，说明先放进输入框。
    HandOff {
        kind: AgentKind,
        folder: Option<PathBuf>,
        text: String,
    },
    /// 发第一条消息之前，用户改选了让几个 AI 分工。
    SwitchToTeam {
        text: String,
        attachments: Vec<Attachment>,
        files: Vec<PathBuf>,
    },
    /// 开始工作，包括出错后继续。
    Started,
    /// 一轮结束。等登录时不算结束。
    Finished(TurnEnd),
    SaveFailed(String),
}

/// 一次写盘的结果，写完才有。
type Saving = futures_channel::oneshot::Receiver<Result<(), nova_store::Error>>;

impl EventEmitter<AgentEventKind> for AgentView {}

/// 从本地存储读出的会话。
pub struct Restored {
    pub kind: AgentKind,
    pub record: AgentRecord,
    pub entries: Vec<Entry>,
}

enum SetupState {
    Checking,
    Done(Setup),
    /// 文件夹里有会自动运行的设置，等用户说信不信任。
    Untrusted(AgentCommand, AutoRun),
    /// 还没开始对话就连不上，附原因。
    Failed(String),
}

/// 输入框里等着发送的附件。
#[derive(PartialEq)]
enum Attached {
    /// 图片，直接交给它看。
    Content(Attachment),
    /// 其他文件，由它自己去读。
    File(PathBuf),
}

impl Attached {
    /// 在后台线程上调用。能当图片看的读进来，其余只记位置。
    fn from_path(path: PathBuf) -> Self {
        match read_image(&path) {
            Some(image) => Self::Content(image),
            None => Self::File(path),
        }
    }

    fn name(&self) -> String {
        match self {
            Self::Content(attachment) => attachment.name.clone(),
            Self::File(path) => AgentView::folder_name(path),
        }
    }
}

/// 每个工具上次用的选项，新任务沿用。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct SavedOptions {
    /// 类别和值，按设置的顺序。权限方式不保存，新任务总是从逐项审批开始。
    chosen: Vec<(String, String)>,
    /// 上次见到的全部选项，连上之前先显示它们。
    options: Vec<ConfigOption>,
}

/// 12345 写成 12k。
fn short_count(count: u64) -> String {
    match count {
        0..1000 => count.to_string(),
        1000..1_000_000 => format!("{}k", count / 1000),
        _ => format!("{:.1}M", count as f64 / 1e6),
    }
}

/// 信任记在文件夹和内容上，换了内容要重新问。
fn trust_key(folder: &Path, found: &AutoRun) -> String {
    format!("trusted-folder:{}:{}", found.digest, folder.display())
}

fn options_key(kind: AgentKind, demo: bool) -> String {
    let demo = if demo { "demo-" } else { "" };
    format!("agent-options-{demo}{}", kind.key())
}

struct Preview {
    key: u64,
    diff: Entity<DiffState>,
    /// 差异一共多少行，决定显示多高。
    lines: usize,
}

/// 输入框底部有固定位置的选项类别。其余选项放进“+”菜单。
const PLACED: [&str; 5] = ["model", "thought_level", "speed", "mode", PLAN_SWITCH];
/// Codex 的计划模式是单独的开关，Claude Code 的是一种权限方式。
const PLAN_SWITCH: &str = "collaboration_mode";

/// 选过的选项用类别记，不同工具、不同版本的编号会变。没有固定位置的可能同类别有几个，用编号记。
fn option_key(option: &ConfigOption) -> &str {
    if PLACED.contains(&option.category.as_str()) {
        &option.category
    } else {
        &option.id
    }
}

/// 计划模式怎么开关。
struct PlanSwitch {
    category: &'static str,
    off: String,
    on: bool,
}

pub struct AgentView {
    id: String,
    store: Store,
    host: Arc<dyn AgentHost>,
    /// 设置里和 Nova 账号里可用的模型服务。
    shared_models: SharedModels,
    /// 当前连接用的 Nova 账号。换了以后要重新连接。
    gateway: Option<Gateway>,
    kind: AgentKind,
    cwd: Option<PathBuf>,
    recent: Vec<PathBuf>,
    remote: Option<String>,
    baseline: Option<String>,
    setup: SetupState,
    /// 检查过、可以连接时，文件夹里会自动运行的设置是哪一份。
    vetted: Option<String>,
    downloads: Entity<Downloads>,
    /// 组件还在下载时就点了发送，准备好之后自动发出去。
    send_when_ready: bool,
    models: Entity<ModelPicker>,
    log: Transcript,
    /// 与对话里的文字段落对应，滚动到时才创建。
    rendered: Vec<Option<Entity<TextViewState>>>,
    /// 展开了详情的步骤。
    expanded: HashSet<usize>,
    /// 展开了的步骤组，用第一项的位置表示。
    open_groups: HashSet<usize>,
    unsaved: BTreeSet<usize>,
    last_saved: Instant,
    agent: Option<AgentHandle>,
    events: Option<Task<()>>,
    options: Vec<ConfigOption>,
    /// 用户选过的选项，重新连接时要再设置一遍。
    chosen: Vec<(String, String)>,
    saved: SavedOptions,
    commands: Vec<SlashCommand>,
    /// 上次连接一打开就断了。用户发消息之前不再自动重连，免得反复报错。
    broken: bool,
    usage: Option<(u64, u64)>,
    running: bool,
    /// 这一轮开始的时间，结束后换成用时。
    started_at: Option<Instant>,
    took: Option<Duration>,
    /// 上一轮是用户点停止结束的。
    stopped: bool,
    clock: Option<Task<()>>,
    /// 上一轮出错停下了，可以点“继续”。
    failed: bool,
    /// 这一轮的消息已经交给智能体。之前点停止只需作废本地的准备工作。
    prompted: bool,
    /// 发送前的准备工作，丢弃即取消。
    prepare: Option<Task<()>>,
    idle: Option<Task<()>>,
    /// 准备期间用户补充的话，准备好后一起发。
    waiting: Vec<Prompt>,
    /// 最近一条消息，登录之后自动重发。
    last_prompt: Option<Prompt>,
    login: Option<Vec<LoginMethod>>,
    permissions: VecDeque<PermissionRequest>,
    preview: Option<Preview>,
    questions: VecDeque<QuestionRequest>,
    question: Option<(Entity<QuestionCard>, Subscription)>,
    /// 等批准的计划，显示成排好版的文字。
    plan_text: Option<(u64, Entity<TextViewState>)>,
    plan_open: bool,
    changes: Entity<ChangesView>,
    changes_error: Option<SnapshotError>,
    /// 每一轮的改动，用来撤回。选定文件夹并开始之后才有。
    history: Option<Arc<History>>,
    /// `history` 里的各轮，显示用。
    turns: Vec<Turn>,
    undoing: bool,
    undo_error: Option<SharedString>,
    panel: Entity<SidePanel>,
    input: Entity<TextareaState>,
    /// 输入框里的提示是不是工作期间的那一句。
    hinted: (AgentKind, bool, bool),
    /// 工作途中能不能马上看到补充的话。不能的会等这一轮结束。
    steering: bool,
    attached: Vec<Attached>,
    attach_error: Option<SharedString>,
    images: ImageCache,
    /// 这次打开之后发出的图片，对话里显示缩略图。
    sent_images: HashMap<usize, Vec<Attachment>>,
    window: AnyWindowHandle,
    scroller: Entity<MessageScrollerState>,
    /// 分工协作里的一员：由主 AI 派活，用户只看和审批。
    member: Option<EditRule>,
    /// 这一轮里有操作被用户或 `member` 拒绝。Codex 被拒绝后会停下整轮。
    refused: bool,
    /// 准备好之后要发的话。
    later: Option<Prompt>,
    _subscriptions: [Subscription; 5],
}

/// 每个任务视图共用的服务。
pub struct Services {
    pub host: Arc<dyn AgentHost>,
    pub models: SharedModels,
    pub store: Store,
}

impl AgentView {
    pub fn new(
        id: String,
        services: Services,
        recent: Vec<PathBuf>,
        restored: Option<Restored>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .submit_on_enter(true)
                .placeholder(placeholder(AgentKind::Claude, false, true))
        });
        let Services {
            host,
            models: shared_models,
            store,
        } = services;
        let changes = cx.new(ChangesView::new);
        let downloads = Downloads::shared(&host, &store, cx);
        let models = cx.new(|cx| ModelPicker::new(AgentKind::Claude, cx));
        let subscriptions = [
            cx.observe(&downloads, |_, _, cx| cx.notify()),
            cx.subscribe(&downloads, |this, _, Downloaded(kind), cx| {
                if this.kind == *kind {
                    this.check(true, cx);
                }
            }),
            cx.subscribe(&models, |this, _, chosen: &Chosen, cx| {
                this.set_option(chosen.category, chosen.value.clone(), cx)
            }),
            cx.subscribe_in(&input, window, |this, _, event, window, cx| {
                match event {
                    InputEvent::PressEnter { shift: false, .. } => this.send(window, cx),
                    // 打开旧任务时不急着连，开始写字才连，发送时就不用等。
                    InputEvent::Change => {
                        // 又在改了，等用户重新点发送。
                        this.send_when_ready = false;
                        this.warm_up(cx);
                        cx.notify();
                    }
                    _ => {}
                }
            }),
            cx.subscribe_in(&changes, window, Self::on_changes_event),
        ];
        let fresh = restored.is_none();
        let (kind, cwd, remote, baseline, entries) = match restored {
            Some(Restored {
                kind,
                record,
                entries,
            }) => (
                kind,
                Some(PathBuf::from(record.cwd)),
                record.remote,
                record.baseline,
                entries,
            ),
            None => (
                AgentKind::Claude,
                recent.first().cloned(),
                None,
                None,
                Vec::new(),
            ),
        };
        let count = entries.len();
        let (this, main) = (cx.weak_entity(), cx.weak_entity());
        let source = PanelSource {
            recap: Some(Rc::new(move |cx| {
                let main = main.upgrade();
                main.map(|main| main.read(cx).recap(handoff::recap))
                    .unwrap_or_default()
            })),
            progress: Some(Rc::new(move |cx| {
                let this = this.upgrade();
                this.map(|this| this.read(cx).progress())
                    .unwrap_or_default()
            })),
            changes: Some(changes.clone()),
            folder: cwd.clone(),
            pickable: false,
        };
        let panel = cx.new(|cx| {
            let (id, store) = (id.clone(), store.clone());
            SidePanel::new(id, store, source, !fresh, window, cx)
        });
        let mut this = Self {
            id,
            store,
            host,
            shared_models,
            gateway: None,
            kind,
            cwd,
            recent,
            remote,
            baseline,
            setup: SetupState::Checking,
            vetted: None,
            downloads,
            send_when_ready: false,
            models,
            log: Transcript::with_entries(entries),
            rendered: vec![None; count],
            expanded: HashSet::new(),
            open_groups: HashSet::new(),
            unsaved: BTreeSet::new(),
            last_saved: Instant::now(),
            agent: None,
            events: None,
            options: Vec::new(),
            chosen: Vec::new(),
            saved: SavedOptions::default(),
            commands: Vec::new(),
            broken: false,
            usage: None,
            running: false,
            started_at: None,
            took: None,
            stopped: false,
            clock: None,
            failed: false,
            prompted: false,
            prepare: None,
            idle: None,
            waiting: Vec::new(),
            last_prompt: None,
            login: None,
            permissions: VecDeque::new(),
            preview: None,
            questions: VecDeque::new(),
            question: None,
            plan_text: None,
            plan_open: false,
            changes,
            changes_error: None,
            history: None,
            turns: Vec::new(),
            undoing: false,
            undo_error: None,
            panel,
            input,
            hinted: (AgentKind::Claude, false, true),
            steering: true,
            attached: Vec::new(),
            attach_error: None,
            images: ImageCache::default(),
            sent_images: HashMap::new(),
            window: window.window_handle(),
            scroller: cx.new(|cx| {
                let mut state = MessageScrollerState::new(count, cx);
                state.scroll_to_end(cx);
                state
            }),
            member: None,
            refused: false,
            later: None,
            _subscriptions: subscriptions,
        };
        // 工作期间隔一会儿才写盘，关掉程序时把最后一段也存下。
        cx.on_release(|this, _| drop(this.write())).detach();
        cx.on_app_quit(|this, _| {
            drop(this.write());
            let saved = this.store.flush();
            async move {
                let _ = saved.await;
            }
        })
        .detach();
        this.check(fresh, cx);
        if this.baseline.is_some() {
            this.open_history(cx);
            // 上次可能没做完就退出了。
            this.end_round(cx);
        }
        this
    }

    /// 没发出去的文字留到下次打开。
    pub fn with_saved_draft(self, window: &Window, cx: &mut Context<Self>) -> Self {
        if self.started() {
            let keys = vec![draft::key(&self.id)];
            draft::restore(&self.input, &self.store, keys, window, cx);
        }
        let key_of = |this: &Self| match this.started() {
            true => Some(draft::key(&this.id)),
            false => Some(draft::NEW_TASK.into()),
        };
        draft::remember(&self.input, self.store.clone(), key_of, cx);
        self
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    pub fn language_changed(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            input.set_placeholder(
                placeholder(self.kind, self.running, self.steering),
                window,
                cx,
            )
        });
        self.changes.update(cx, |_, cx| cx.notify());
        self.panel
            .update(cx, |panel, cx| panel.language_changed(window, cx));
        let count = self.log.entries().len();
        self.scroller
            .update(cx, |scroller, cx| scroller.remeasure_items(0..count, cx));
    }

    pub fn needs_approval(&self) -> bool {
        !self.permissions.is_empty() || !self.questions.is_empty()
    }

    /// 正在等的是哪一件事，换了一件就不一样。
    pub fn waiting_for(&self) -> Option<u64> {
        let permission = self.permissions.front().map(|request| request.key);
        permission.or(self.questions.front().map(|request| request.key))
    }

    /// 放进输入框，等用户发送。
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
        let attached = attachments.into_iter().map(|item| match to_file(&item) {
            Some(path) => Attached::File(path),
            None => Attached::Content(item),
        });
        self.attached = attached.collect();
        cx.notify();
    }

    pub fn has_draft(&self, cx: &App) -> bool {
        !self.input.read(cx).value().trim().is_empty()
            || !self.attached.is_empty()
            || self.changes.read(cx).has_comments()
            || self.panel.read(cx).has_unsaved(cx)
    }

    /// 作为分工协作里的一员。`rule` 决定哪些改文件的请求不用问用户。
    pub fn join_team(&mut self, rule: EditRule) {
        self.member = Some(rule);
    }

    /// 准备好就发出去。还要下载或登录时，等用户处理完再发。
    pub fn submit_when_ready(&mut self, prompt: Prompt, cx: &mut Context<Self>) {
        if !self.submit_prompt(prompt.clone(), cx) {
            self.later = Some(prompt);
        }
    }

    /// 等用户下载、登录、审批或回答。
    pub fn needs_user(&self, cx: &App) -> bool {
        let ready = match self.downloads.read(cx).state(self.kind) {
            Some(download) => !matches!(download, Download::Failed(_)),
            None => matches!(
                self.setup,
                SetupState::Checking | SetupState::Done(Setup::Ready(_))
            ),
        };
        self.needs_approval() || self.login.is_some() || !ready
    }

    /// 需要用户处理的事，可以放在别的界面里显示。
    pub fn render_requests(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        self.prepare_question(window, cx);
        let question = self.question.as_ref().map(|(card, _)| card.clone());
        [
            self.render_setup(cx),
            self.render_login(cx),
            self.render_permission(cx),
            question.map(IntoElement::into_any_element),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// 正在做什么，一句话。
    pub fn activity(&self) -> String {
        let cwd = self.cwd.as_deref().unwrap_or(Path::new(""));
        steps::activity(&self.log.entries()[self.log.turn_start()..], cwd)
    }

    /// 最近一轮最后说的那段话。
    pub fn last_reply(&self) -> String {
        let turn = self.log.entries()[self.log.turn_start()..].iter();
        let text = turn.rev().find_map(|entry| match entry {
            Entry::Text { text } => Some(text.clone()),
            _ => None,
        });
        text.unwrap_or_default()
    }

    /// 最近一轮里有操作被拒绝了。
    pub fn was_refused(&self) -> bool {
        self.refused
    }

    /// 最近一轮显示过的错误。
    pub fn last_error(&self) -> Option<String> {
        let turn = self.log.entries()[self.log.turn_start()..].iter();
        turn.rev().find_map(|entry| match entry {
            Entry::Notice { text, .. } => Some(text.clone()),
            _ => None,
        })
    }

    /// 现在用的模型，编号和名字。
    pub fn model(&self) -> String {
        let model = self.options.iter().find(|o| o.category == "model");
        let Some(model) = model else {
            return String::new();
        };
        let chosen = model.choices.iter().find(|c| c.value == model.current);
        let name = chosen.map_or("", |choice| choice.name.as_str());
        if name.to_lowercase().contains("default") {
            return model.current.clone();
        }
        format!("{} {name}", model.current)
    }

    /// 正在执行，或者在等用户审批。
    pub fn is_running(&self) -> bool {
        self.running
    }

    #[cfg(test)]
    pub fn allow_first(&mut self, cx: &mut Context<Self>) {
        if let Some(request) = self.permissions.front() {
            let (key, choice) = (request.key, request.choices[0].id.clone());
            self.answer(key, choice, cx);
        }
    }

    #[cfg(test)]
    pub fn entry_count(&self) -> usize {
        self.log.entries().len()
    }

    /// 会话被删除：结束智能体，并清掉记录的文件内容。
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.disconnect();
        self.prepare = None;
        self.history = None;
        self.running = false;
        self.unsaved.clear();
        let store = self.host.snapshots().join(&self.id);
        cx.background_spawn(async move {
            let _ = Snapshot::remove(&store);
        })
        .detach();
    }

    // ---- 准备：检查、安装、登录 ----

    /// 检查能否启动。`connect` 表示准备好就连上，这样发消息前就能选模型，也能早点发现要登录。
    fn check(&mut self, connect: bool, cx: &mut Context<Self>) {
        self.setup = SetupState::Checking;
        let (host, kind) = (self.host.clone(), self.kind);
        let saved = self.store.setting(&options_key(kind, self.host.is_demo()));
        let (store, cwd) = (self.store.clone(), self.cwd.clone());
        cx.spawn(async move |this, cx| {
            let folder = cwd.clone().filter(|_| !host.is_demo());
            let (setup, found) = cx
                .background_spawn(async move {
                    let found = folder.and_then(|folder| {
                        let found = auto_run(kind, &folder)?;
                        Some((trust_key(host.trusted(&folder), &found), found))
                    });
                    (host.check(kind), found)
                })
                .await;
            let saved = saved.await.ok().and_then(Result::ok).flatten();
            let mut vetted = None;
            let mut asking = None;
            if let Some((key, found)) = found {
                let known = store.setting(&key).await.ok().and_then(Result::ok);
                match known.flatten() {
                    Some(_) => vetted = Some(found.digest),
                    None => asking = Some(found),
                }
            }
            let _ = this.update(cx, |this, cx| {
                // 检查期间用户可能改选了另一个，那次检查的结果另有一份。
                if this.kind != kind || this.cwd != cwd {
                    return;
                }
                this.use_saved(saved.as_deref());
                this.vetted = vetted;
                this.setup = match (setup, asking) {
                    (Setup::Ready(command), Some(found)) => SetupState::Untrusted(command, found),
                    (setup, _) => SetupState::Done(setup),
                };
                if connect {
                    this.connect(cx);
                }
                this.send_all_waiting(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn send_all_waiting(&mut self, cx: &mut Context<Self>) {
        self.send_waiting(cx);
        if let Some(prompt) = self.later.take() {
            self.submit_when_ready(prompt, cx);
        }
    }

    /// 连接之前再看一眼：检查之后文件可能变了，也可能是上一轮里改的。变了就重新检查。
    fn vet(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(cwd) = self.cwd.as_ref().filter(|_| !self.host.is_demo()) else {
            return true;
        };
        let same = auto_run(self.kind, cwd).map(|found| found.digest) == self.vetted;
        if !same {
            self.check(true, cx);
        }
        same
    }

    fn trust_folder(&mut self, cx: &mut Context<Self>) {
        let (SetupState::Untrusted(command, found), Some(cwd)) = (&self.setup, &self.cwd) else {
            return;
        };
        let (command, digest) = (command.clone(), found.digest.clone());
        let key = trust_key(self.host.trusted(cwd), found);
        drop(self.store.set_setting(&key, "1".into()));
        self.vetted = Some(digest);
        self.setup = SetupState::Done(Setup::Ready(command));
        self.connect(cx);
        self.send_all_waiting(cx);
        cx.notify();
    }

    /// 显示上次见到的选项；新任务沿用上次选的模型和思考强度，旧任务保持它自己的。
    fn use_saved(&mut self, saved: Option<&str>) {
        let Some(saved) = saved.and_then(|text| serde_json::from_str(text).ok()) else {
            return;
        };
        self.saved = saved;
        if !self.options.is_empty() {
            return;
        }
        self.options = self.saved.options.clone();
        self.show_start_mode();
        if !self.started() {
            self.chosen = self.saved.chosen.clone();
            for (key, value) in &self.chosen {
                for option in self.options.iter_mut().filter(|o| option_key(o) == key) {
                    option.current = value.clone();
                }
            }
        }
    }

    /// 记下选过的模型和思考强度，以及现在有哪些选项。
    fn save_options(&mut self) {
        let mut chosen = self.saved.chosen.clone();
        // 其他选项可能放宽权限，或者在界面上不显眼，只在这个任务里有效。
        let kept = ["model", "thought_level", "speed"];
        for (key, value) in &self.chosen {
            if kept.contains(&key.as_str()) {
                chosen.retain(|(known, _)| known != key);
                chosen.push((key.clone(), value.clone()));
            }
        }
        let saved = SavedOptions {
            chosen,
            options: self.options.clone(),
        };
        if saved != self.saved
            && let Ok(text) = serde_json::to_string(&saved)
        {
            drop(
                self.store
                    .set_setting(&options_key(self.kind, self.host.is_demo()), text),
            );
            self.saved = saved;
        }
    }

    #[cfg(test)]
    fn is_checking(&self) -> bool {
        matches!(self.setup, SetupState::Checking)
    }

    /// 下载组件期间点的发送，现在可以发了。
    fn send_waiting(&mut self, cx: &mut Context<Self>) {
        if !self.send_when_ready || self.command().is_none() {
            return;
        }
        self.send_when_ready = false;
        let (this, window) = (cx.weak_entity(), self.window);
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| this.send(window, cx));
            });
        });
    }

    fn command(&self) -> Option<&AgentCommand> {
        match &self.setup {
            SetupState::Done(Setup::Ready(command)) => Some(command),
            _ => None,
        }
    }

    fn start_login(&mut self, method: LoginMethod, cx: &mut Context<Self>) {
        match (&method.terminal_args, self.command(), &self.agent) {
            (Some(args), Some(command), _) => {
                if let Err(error) = open_login(command, args) {
                    self.notice(error.to_string(), true, cx);
                }
            }
            (None, _, Some(agent)) => agent.login(method.id),
            _ => {}
        }
    }

    /// 登录之后重新连接，并重发刚才没能处理的消息。
    fn logged_in(&mut self, cx: &mut Context<Self>) {
        self.login = None;
        self.disconnect();
        self.connect(cx);
        if let Some(prompt) = self.last_prompt.clone() {
            self.start_turn(prompt, cx);
        }
        cx.notify();
    }

    // ---- 连接 ----

    /// 发第一条消息之前改由另一个来做，输入框和附件不变。
    pub fn set_kind(&mut self, kind: AgentKind, cx: &mut Context<Self>) {
        if self.kind == kind || self.started() {
            return;
        }
        self.disconnect();
        self.options.clear();
        self.chosen.clear();
        self.saved = SavedOptions::default();
        self.commands.clear();
        self.usage = None;
        self.kind = kind;
        self.check(true, cx);
    }

    fn choose_worker(&mut self, worker: Worker, window: &mut Window, cx: &mut Context<Self>) {
        match worker {
            Worker::Agent(kind) if self.started() => {
                if kind != self.kind {
                    let text = self.hand_off_text(cx);
                    let folder = self.cwd.clone();
                    cx.emit(AgentEventKind::HandOff { kind, folder, text });
                }
            }
            Worker::Chat if self.started() => cx.emit(AgentEventKind::SwitchToChat {
                text: self.hand_off_text(cx),
                attachments: Vec::new(),
                files: Vec::new(),
            }),
            Worker::Team if self.started() => cx.emit(AgentEventKind::SwitchToTeam {
                text: self.hand_off_text(cx),
                attachments: Vec::new(),
                files: Vec::new(),
            }),
            Worker::Agent(kind) => self.set_kind(kind, cx),
            Worker::Chat | Worker::Team => {
                let text = self.input.read(cx).value().to_string();
                let (mut attachments, mut files) = (Vec::new(), Vec::new());
                for item in std::mem::take(&mut self.attached) {
                    match item {
                        Attached::Content(attachment) => attachments.push(attachment),
                        // 聊天看不到电脑上的文件，由聊天重新读取。
                        Attached::File(path) => files.push(path),
                    }
                }
                self.input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                if worker == Worker::Team {
                    cx.emit(AgentEventKind::SwitchToTeam {
                        text,
                        attachments,
                        files,
                    });
                    return;
                }
                cx.emit(AgentEventKind::SwitchToChat {
                    text,
                    attachments,
                    files,
                });
            }
        }
    }

    fn choose_place(&mut self, place: PlaceChoice, cx: &mut Context<Self>) {
        match place {
            PlaceChoice::Project(project) => self.set_folder(project.key.into(), cx),
            PlaceChoice::PickFolder => self.pick_folder(cx),
            PlaceChoice::Nowhere => {}
        }
    }

    fn hand_off_text(&self, cx: &App) -> String {
        let next = self.input.read(cx).value();
        self.recap(|requests, reply, files| handoff::text(requests, reply, files, next.trim()))
    }

    fn recap(&self, write: impl FnOnce(&[&str], &str, &[String]) -> String) -> String {
        let entries = self.log.entries();
        let requests: Vec<_> = entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::User { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let reply = entries.iter().rev().find_map(|entry| match entry {
            Entry::Text { text } => Some(text.as_str()),
            _ => None,
        });
        let cwd = self.cwd.as_deref().unwrap_or(Path::new(""));
        let mut files: Vec<String> = Vec::new();
        for entry in entries {
            if let Entry::Tool(tool) = entry
                && tool.status == ToolStatus::Completed
            {
                for change in &tool.changes {
                    let path = relative_path(&change.path, cwd);
                    if !files.contains(&path) {
                        files.push(path);
                    }
                }
            }
        }
        write(&requests, reply.unwrap_or_default(), &files)
    }

    fn pick_folder(&mut self, cx: &mut Context<Self>) {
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
                let _ = this.update(cx, |this, cx| this.set_folder(path, cx));
            }
        })
        .detach();
    }

    fn set_folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.started() {
            return;
        }
        self.disconnect();
        if !self.recent.contains(&path) {
            self.recent.insert(0, path.clone());
        }
        self.cwd = Some(path.clone());
        self.panel
            .update(cx, |panel, cx| panel.set_folder(Some(path), cx));
        cx.emit(AgentEventKind::FolderChanged);
        self.check(true, cx);
        cx.notify();
    }

    /// 发过消息以后，智能体和文件夹不再改变。
    fn started(&self) -> bool {
        !self.log.entries().is_empty()
    }

    fn disconnect(&mut self) {
        self.events = None;
        self.agent = None;
        self.idle = None;
        self.login = None;
        self.permissions.clear();
        self.preview = None;
        self.questions.clear();
        self.question = None;
        // 还没发过消息的会话没有存下来，恢复不了。
        if !self.started() {
            self.remote = None;
        }
        self.show_start_mode();
    }

    /// 没连上时，显示下次连上会用的权限方式。
    fn show_start_mode(&mut self) {
        let chosen = self.chosen.iter().find(|(category, _)| category == "mode");
        let mode = chosen.map_or(self.kind.ask_mode(), |(_, value)| value.as_str());
        for option in self.options.iter_mut().filter(|o| o.category == "mode") {
            option.current = mode.into();
        }
    }

    /// 用户准备用了，先连上，命令和选项也才是最新的。
    fn warm_up(&mut self, cx: &mut Context<Self>) {
        if !self.broken {
            self.connect(cx);
        }
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let (Some(command), Some(cwd)) = (self.command().cloned(), self.cwd.clone()) else {
            return;
        };
        if self.agent.is_some() || !self.vet(cx) {
            return;
        }
        self.gateway = self.shared_models.borrow().agent_gateway(self.kind);
        // 先模型后思考强度，因为能选的强度随模型变化。权限方式放最后。
        let mut options = self.chosen.clone();
        options.sort_by_key(|(key, _)| match key.as_str() {
            "model" => 0,
            "thought_level" => 1,
            "mode" => 3,
            _ => 2,
        });
        let start = SessionStart {
            resume: self.remote.clone(),
            options,
            gateway: self.gateway.clone(),
        };
        let (agent, events) = self.host.connect(self.kind, command, cwd, start);
        self.agent = Some(agent);
        self.events = Some(self.listen(events, cx));
    }

    /// Nova 账号登录、退出或换了用法：空闲的会话马上换过去，正在执行的等下一条消息再换。
    pub fn settings_changed(&mut self, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        if let SetupState::Failed(_) = self.setup {
            return self.check(true, cx);
        }
        let connected = self.agent.is_some();
        self.drop_stale_connection();
        if connected {
            self.connect(cx);
        }
        cx.notify();
    }

    fn drop_stale_connection(&mut self) {
        if self.agent.is_some()
            && self.gateway != self.shared_models.borrow().agent_gateway(self.kind)
        {
            self.disconnect();
        }
    }

    fn listen(
        &self,
        mut events: UnboundedReceiver<AgentEvent>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn(async move |this, cx| {
            while let Some(first) = events.next().await {
                let mut batch = vec![first];
                while let Some(Some(event)) = events.next().now_or_never() {
                    batch.push(event);
                }
                if this.update(cx, |this, cx| this.apply(batch, cx)).is_err() {
                    return;
                }
                cx.background_executor().timer(FRAME).await;
            }
        })
    }

    // ---- 附件 ----

    /// Windows 的选择框不能同时选文件和文件夹，所以分开。
    fn pick_files(&mut self, directories: bool, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: !directories,
            directories,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await {
                let _ = this.update(cx, |this, cx| {
                    this.attach(paths.into_iter().map(Source::File).collect(), cx)
                });
            }
        })
        .detach();
    }

    fn attach(&mut self, sources: Vec<Source>, cx: &mut Context<Self>) {
        self.attach_error = None;
        cx.spawn(async move |this, cx| {
            let results = cx
                .background_spawn(async move {
                    let load = |source| match source {
                        Source::File(path) => Ok(Attached::from_path(path)),
                        pasted => pasted.load(Default::default()).map(Attached::Content),
                    };
                    sources.into_iter().map(load).collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                for result in results {
                    match result {
                        // 同一个文件拖两次只留一份。
                        Ok(item) if this.attached.contains(&item) => {}
                        Ok(item) => this.attached.push(item),
                        Err(error) => this.attach_error = Some(error.into()),
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ---- 一轮对话 ----

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.command().is_none() {
            self.send_later(cx);
            return;
        }
        let mut prompt = Prompt::from(self.input.read(cx).value().trim().to_string());
        for item in &self.attached {
            match item {
                Attached::Content(attachment) => prompt.attachments.push(attachment.clone()),
                Attached::File(path) => prompt.files.push(path.clone()),
            }
        }
        if self.submit_prompt(prompt, cx) {
            self.attached.clear();
            self.attach_error = None;
            self.input
                .update(cx, |input, cx| input.set_value("", window, cx));
        } else if self.command().is_none() {
            // 刚发现文件夹里的设置变了。
            self.send_later(cx);
        }
    }

    /// 还不能用时点了发送：需要的话开始下载，准备好了再发。
    fn send_later(&mut self, cx: &mut Context<Self>) {
        if self.cwd.is_none() || !self.has_draft(cx) {
            return;
        }
        if let SetupState::Done(setup) = &self.setup {
            let Setup::NeedsInstall { reuse, .. } = setup else {
                return;
            };
            let (kind, reuse) = (self.kind, *reuse);
            self.downloads
                .update(cx, |downloads, cx| downloads.start(kind, reuse, cx));
        }
        self.send_when_ready = true;
        cx.notify();
    }

    /// 工作期间也能发，算中途补充。
    fn can_submit(&self) -> bool {
        self.cwd.is_some() && self.command().is_some() && self.login.is_none()
    }

    /// 组件没准备好时也能点，见 [`Self::send_later`]。
    fn can_send(&self) -> bool {
        let waiting = match &self.setup {
            SetupState::Checking | SetupState::Untrusted(..) => true,
            SetupState::Done(setup) => matches!(setup, Setup::NeedsInstall { .. }),
            SetupState::Failed(_) => false,
        };
        self.can_submit() || (self.cwd.is_some() && waiting && !self.send_when_ready)
    }

    pub fn submit(&mut self, text: String, cx: &mut Context<Self>) -> bool {
        self.submit_prompt(text.into(), cx)
    }

    fn submit_prompt(&mut self, prompt: Prompt, cx: &mut Context<Self>) -> bool {
        let empty =
            prompt.text.is_empty() && prompt.attachments.is_empty() && prompt.files.is_empty();
        if empty || !self.can_submit() || crate::update::blocked(cx) {
            return false;
        }
        if !self.running {
            self.drop_stale_connection();
            if self.agent.is_none() && !self.vet(cx) {
                return false;
            }
        }
        let first = !self.started();
        let names = prompt.files.iter().map(|path| Self::folder_name(path));
        let files: Vec<_> = prompt
            .attachments
            .iter()
            .map(|attachment| attachment.name.clone())
            .chain(names)
            .collect();
        let line = handoff::title(&prompt.text);
        let title = if line.is_empty() { &files[0] } else { line };
        let summary = SessionSummary {
            id: self.id.clone(),
            title: title.chars().take(TITLE_CHARS).collect(),
        };
        if first {
            drop(self.store.create_session(summary.clone()));
            self.save_record(cx);
            self.panel.update(cx, |panel, cx| panel.keep(cx));
        }
        self.failed = false;
        let images: Vec<_> = prompt
            .attachments
            .iter()
            .filter(|attachment| matches!(attachment.content, AttachmentContent::Image(..)))
            .cloned()
            .collect();
        if !images.is_empty() {
            self.sent_images.insert(self.log.entries().len(), images);
        }
        let entry = Entry::User {
            text: prompt.text.clone(),
            files,
            added: self.running,
        };
        self.push(entry, cx);
        self.save(cx);
        self.scroller
            .update(cx, |scroller, cx| scroller.scroll_to_end(cx));
        cx.emit(AgentEventKind::Sent(summary));
        // 出错重发、登录后重发时，补充的话也要带上。
        if self.running
            && let Some(last) = &mut self.last_prompt
        {
            last.text = format!("{}\n\n{}", last.text, prompt.text);
            last.attachments.extend(prompt.attachments.iter().cloned());
            last.files.extend(prompt.files.iter().cloned());
        }
        match &self.agent {
            _ if !self.running => self.start_turn(prompt, cx),
            Some(agent) if self.prompted => agent.prompt(prompt),
            _ => self.waiting.push(prompt),
        }
        cx.notify();
        true
    }

    /// 上一轮出错之后接着做。什么都还没做就重发原来的消息，否则让它继续。
    pub fn retry(&mut self, cx: &mut Context<Self>) {
        let turn = &self.log.entries()[self.log.turn_start()..];
        let untouched = turn
            .iter()
            .all(|entry| matches!(entry, Entry::User { .. } | Entry::Notice { .. }));
        match self.last_prompt.clone().filter(|_| untouched) {
            Some(prompt) if self.can_submit() => match self.agent.is_some() || self.vet(cx) {
                true => {
                    self.failed = false;
                    self.start_turn(prompt, cx);
                }
                false => self.later = Some(prompt),
            },
            // 重新打开之后可能还没准备好，不能丢掉。
            _ => self.submit_when_ready(resume_text().to_string().into(), cx),
        }
    }

    fn start_turn(&mut self, prompt: Prompt, cx: &mut Context<Self>) {
        self.set_running(true, cx);
        self.prompted = false;
        self.idle = None;
        self.last_prompt = Some(prompt.clone());
        self.drop_stale_connection();
        self.connect(cx);
        // 命令后面不能加别的字，留到下一条再说。
        let plain = !prompt.text.starts_with(['/', '$']);
        let recorded = self.begin_round(plain, cx);
        self.prepare = Some(cx.spawn(async move |this, cx| {
            let note = recorded.await;
            let _ = this.update(cx, |this, cx| {
                let mut prompt = prompt;
                if let Some(note) = note {
                    prompt.text.push_str(&note);
                    if let Some(last) = &mut this.last_prompt {
                        last.text.push_str(&note);
                    }
                }
                match &this.agent {
                    Some(agent) => {
                        for prompt in [prompt].into_iter().chain(this.waiting.drain(..)) {
                            agent.prompt(prompt);
                        }
                        this.prompted = true;
                    }
                    // 准备期间连接断了，原因已经显示过。
                    None => this.finish_turn(TurnEnd::Failed, cx),
                }
            });
        }));
        cx.notify();
    }

    fn set_running(&mut self, running: bool, cx: &mut Context<Self>) {
        if running && !self.running {
            self.refused = false;
            cx.emit(AgentEventKind::Started);
            self.started_at = Some(Instant::now());
            self.took = None;
            self.failed = false;
            self.stopped = false;
            // 每秒更新一次用时。
            self.clock = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                }
            }));
        } else if !running {
            self.clock = None;
            if let Some(started) = self.started_at.take() {
                self.took = Some(started.elapsed());
            }
        }
        self.running = running;
        self.changes
            .update(cx, |changes, cx| changes.set_busy(running, cx));
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.later = None;
        if !self.running {
            return;
        }
        if let (true, Some(agent)) = (self.prompted, &self.agent) {
            agent.cancel();
            self.clear_requests(cx);
            cx.notify();
        } else {
            self.finish_turn(TurnEnd::Cancelled, cx);
        }
    }

    fn apply(&mut self, batch: Vec<AgentEvent>, cx: &mut Context<Self>) {
        let (running, asking) = (self.running, self.needs_approval());
        for event in batch {
            self.apply_one(event, cx);
        }
        // 用户可能在看别的窗口。排队的消息接着做时不算做完。
        if (running && !self.running) || (!asking && self.needs_approval()) {
            let window = self.window;
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, _| {
                    if !window.is_window_active() {
                        window.request_attention();
                    }
                });
            });
        }
        if self.last_saved.elapsed() >= SAVE_INTERVAL {
            self.save(cx);
        }
        cx.notify();
    }

    fn apply_one(&mut self, event: AgentEvent, cx: &mut Context<Self>) {
        match event {
            AgentEvent::Ready {
                id,
                options,
                context_lost,
                steering,
            } => {
                self.steering = steering;
                self.options = options;
                self.save_options();
                self.broken = false;
                self.login = None;
                if !self.running {
                    self.rest(cx);
                }
                if self.remote.as_ref() != Some(&id) {
                    self.remote = Some(id);
                    // 还没发消息的会话不留记录。
                    if self.started() {
                        self.save_record(cx);
                    }
                }
                if context_lost {
                    let text = tr(
                        "没能恢复之前的对话，它不记得上面的内容。需要的话请重新说明。",
                        "The earlier conversation could not be resumed, so it does not remember what is above. Explain again if needed.",
                    );
                    self.notice(text.into(), false, cx);
                }
            }
            AgentEvent::LoginRequired(methods) => {
                self.login = Some(methods);
                self.waiting.clear();
                self.prepare = None;
                self.set_running(false, cx);
            }
            AgentEvent::LoggedIn => self.logged_in(cx),
            AgentEvent::Options(options) => {
                self.options = options;
                self.save_options();
            }
            AgentEvent::Commands(commands) => self.commands = commands,
            AgentEvent::Usage { used, size } => {
                self.usage = (size > 0).then_some((used, size));
            }
            AgentEvent::TurnStarted => {
                self.idle = None;
                self.prompted = true;
                if !self.running {
                    // 它自己接着做，没有新的消息。
                    self.begin_round(false, cx).detach();
                    self.set_running(true, cx);
                }
            }
            AgentEvent::Question(request) => {
                self.questions.push_back(request);
                cx.emit(AgentEventKind::Approval);
            }
            AgentEvent::Withdrawn(key) => {
                self.permissions.retain(|request| request.key != key);
                self.questions.retain(|request| request.key != key);
                self.load_preview(cx);
                cx.emit(AgentEventKind::Approval);
            }
            AgentEvent::Permission(request) => {
                if let Some(index) = self.log.apply(AgentEvent::Permission(request.clone())) {
                    self.changed(index, cx);
                }
                let tool = request.tool.id.as_str();
                if let (Some(rule), Some(tool), Some(agent)) =
                    (&self.member, self.log.tool(tool), &self.agent)
                    && let Some(choice) = rule.decide(tool, &request.choices)
                {
                    agent.answer(request.key, Some(choice));
                    self.refused |= *rule == EditRule::Refuse;
                    return;
                }
                self.permissions.push_back(request);
                self.load_preview(cx);
                cx.emit(AgentEventKind::Approval);
            }
            AgentEvent::TurnEnded(end) => self.finish_turn(end, cx),
            AgentEvent::Error(error) => self.notice(error, true, cx),
            AgentEvent::Closed(reason) => {
                self.disconnect();
                self.broken = true;
                cx.emit(AgentEventKind::Approval);
                // 还没开始对话时显示在准备区，仍然可以换智能体或重试。
                if !self.started() {
                    self.setup = SetupState::Failed(reason);
                    return;
                }
                self.notice(reason, true, cx);
                if self.running {
                    self.finish_turn(TurnEnd::Failed, cx);
                }
            }
            event => {
                let finished_change = matches!(&event, AgentEvent::Tool(tool)
                    if matches!(tool.status, Some(ToolStatus::Completed | ToolStatus::Failed)));
                if let Some(index) = self.log.apply(event) {
                    self.changed(index, cx);
                    if finished_change
                        && let Entry::Tool(tool) = &self.log.entries()[index]
                        && !matches!(
                            tool.kind,
                            ToolKind::Read | ToolKind::Search | ToolKind::Think | ToolKind::Fetch
                        )
                    {
                        self.refresh_changes(cx);
                    }
                }
            }
        }
    }

    fn finish_turn(&mut self, end: TurnEnd, cx: &mut Context<Self>) {
        self.prepare = None;
        self.prompted = false;
        self.failed = end == TurnEnd::Failed;
        self.stopped = end == TurnEnd::Cancelled;
        self.waiting.clear();
        // 等着登录，或者出错后点“继续”时还要重发。
        if self.login.is_none() && !self.failed {
            self.last_prompt = None;
        }
        self.set_running(false, cx);
        self.clear_requests(cx);
        for index in self.log.end_turn(end) {
            self.changed(index, cx);
        }
        let note = match end {
            TurnEnd::Done | TurnEnd::Failed => None,
            TurnEnd::Cancelled => Some(tr("已停止", "Stopped")),
            TurnEnd::Refused => Some(tr("它拒绝了这个请求", "It declined this request")),
            TurnEnd::Limit => Some(tr(
                "达到单次长度或步数上限，可以让它继续",
                "Stopped at a length or step limit. You can ask it to continue",
            )),
        };
        if let Some(note) = note {
            self.notice(note.into(), false, cx);
        }
        self.save(cx);
        self.end_round(cx);
        self.rest(cx);
        cx.emit(AgentEventKind::Finished(end));
        cx.notify();
    }

    /// 没事做了，过一阵就结束进程。
    fn rest(&mut self, cx: &mut Context<Self>) {
        self.idle = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(IDLE_LIMIT).await;
            let _ = this.update(cx, |this, cx| {
                this.disconnect();
                cx.notify();
            });
        }));
    }

    fn notice(&mut self, text: String, error: bool, cx: &mut Context<Self>) {
        self.push(Entry::Notice { text, error }, cx);
        self.save(cx);
        cx.notify();
    }

    fn push(&mut self, entry: Entry, cx: &mut Context<Self>) {
        let index = self.log.push(entry);
        self.changed(index, cx);
    }

    /// 第 `index` 项是新的或有变化，更新显示并等待写盘。
    fn changed(&mut self, index: usize, cx: &mut Context<Self>) {
        self.unsaved.insert(index);
        let (known, count) = (self.rendered.len(), self.log.entries().len());
        if count > known {
            self.rendered.resize(count, None);
            self.scroller
                .update(cx, |scroller, cx| scroller.append(count - known, cx));
        }
        let text = match &self.log.entries()[index] {
            Entry::Text { text } => Some(shown(text).into_owned()),
            Entry::Thought { text } => Some(steps::thought(text)),
            _ => None,
        };
        if let (Some(state), Some(text)) = (&self.rendered[index], text) {
            state.update(cx, |state, cx| state.set_text(&text, cx));
        }
        self.remeasure(index, cx);
    }

    /// 步骤合在一组的第一项里显示，所以整组都要重新量高度。
    fn remeasure(&self, index: usize, cx: &mut Context<Self>) {
        let range = steps::group(self.log.entries(), index).unwrap_or(index..index + 1);
        self.scroller
            .update(cx, |scroller, cx| scroller.remeasure_items(range, cx));
    }

    // ---- 保存 ----

    fn save(&mut self, cx: &mut Context<Self>) {
        let writes = self.write();
        cx.spawn(async move |this, cx| {
            for write in writes {
                if let Ok(Err(error)) = write.await {
                    let _ = this.update(cx, |_, cx| {
                        cx.emit(AgentEventKind::SaveFailed(error.to_string()))
                    });
                    return;
                }
            }
        })
        .detach();
    }

    /// 提交还没写盘的内容，返回各项的结果。
    fn write(&mut self) -> Vec<Saving> {
        self.last_saved = Instant::now();
        // 还没有发过消息时，会话本身也没有保存。
        if !matches!(self.log.entries().first(), Some(Entry::User { .. })) {
            return Vec::new();
        }
        std::mem::take(&mut self.unsaved)
            .into_iter()
            .filter_map(|index| {
                let entry = &self.log.entries()[index];
                let text = match entry {
                    Entry::User { text, .. } | Entry::Text { text } => text.clone(),
                    _ => String::new(),
                };
                let data = serde_json::to_string(entry).ok()?;
                Some(self.store.save_agent_entry(&self.id, index, text, data))
            })
            .collect()
    }

    fn save_record(&self, cx: &mut Context<Self>) {
        let record = AgentRecord {
            agent: self.kind.key().into(),
            cwd: self
                .cwd
                .as_deref()
                .map(|cwd| cwd.to_string_lossy().into_owned())
                .unwrap_or_default(),
            remote: self.remote.clone(),
            baseline: self.baseline.clone(),
        };
        drop(self.store.save_agent_record(&self.id, record.clone()));
        cx.emit(AgentEventKind::Record(record));
    }

    // ---- 改动 ----

    fn snapshot(&self) -> Option<Snapshot> {
        let cwd = self.cwd.as_deref()?;
        Some(self.host.snapshot(&self.id, cwd))
    }

    fn refresh_changes(&mut self, cx: &mut Context<Self>) {
        self.panel.update(cx, |panel, cx| panel.refresh(cx));
        let Some(error) = &self.changes_error else {
            self.changes.update(cx, |changes, cx| changes.refresh(cx));
            return;
        };
        let reported: Vec<_> = self
            .log
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                Entry::Tool(tool) if tool.status == ToolStatus::Completed => Some(&tool.changes),
                _ => None,
            })
            .flatten()
            .cloned()
            .collect();
        let cwd = self.cwd.clone().unwrap_or_default();
        self.changes.update(cx, |changes, cx| {
            changes.show_reported(error, &reported, &cwd, cx)
        });
    }

    fn on_changes_event(
        &mut self,
        _: &Entity<ChangesView>,
        event: &ChangesEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ChangesEvent::Undone => self.history_changed(cx),
            ChangesEvent::Accepted(baseline) => {
                self.baseline = Some(baseline.clone());
                self.save_record(cx);
            }
            ChangesEvent::Comments(text) => {
                // 暂时发不出去就放进输入框，写好的批注不能丢。
                if !self.submit(text.clone(), cx) {
                    self.input.update(cx, |input, cx| {
                        let draft = format!("{}\n{text}", input.value());
                        input.set_value(draft.trim_start().to_string(), window, cx);
                    });
                }
            }
        }
        cx.notify();
    }

    // ---- 审批 ----

    /// 审批里的文件修改先补成整份文件的对比，再显示。
    fn load_preview(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.permissions.front() else {
            self.preview = None;
            self.plan_text = None;
            return;
        };
        let key = request.key;
        if self.preview.as_ref().is_some_and(|p| p.key == key) {
            return;
        }
        self.preview = None;
        if self
            .plan_text
            .as_ref()
            .is_none_or(|(shown, _)| *shown != key)
        {
            self.plan_text = self
                .log
                .tool(&request.tool.id)
                .filter(|tool| tool.kind == ToolKind::SwitchMode && !tool.output.is_empty())
                .map(|tool| {
                    let text = shown(&tool.output).into_owned();
                    (key, cx.new(|cx| TextViewState::markdown(&text, cx)))
                });
        }
        // 审批消息可能不带修改内容，完整的在之前的工具调用里。
        let changes = self
            .log
            .tool(&request.tool.id)
            .map(|tool| tool.changes.clone())
            .unwrap_or_default();
        if changes.is_empty() {
            return;
        }
        let cwd = self.cwd.clone().unwrap_or_default();
        cx.spawn(async move |this, cx| {
            let (lines, files) = cx
                .background_spawn(async move {
                    changes
                        .iter()
                        .filter_map(|change| file_patch(&preview_change(change), &cwd))
                        .filter_map(|patch| {
                            let files = DiffFile::parse(&patch).ok()?;
                            Some((patch.lines().count(), files))
                        })
                        .fold((0, Vec::new()), |(lines, mut all), (count, files)| {
                            all.extend(files);
                            (lines + count, all)
                        })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.permissions.front().is_some_and(|r| r.key == key) {
                    let diff = cx.new(|cx| DiffState::new(files, cx));
                    this.preview = Some(Preview { key, diff, lines });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn answer(&mut self, key: u64, choice: String, cx: &mut Context<Self>) {
        // 连点时第二次点到的可能是下一个审批，只认显示的那个。
        if self.permissions.front().is_none_or(|r| r.key != key) {
            return;
        }
        let request = self.permissions.pop_front();
        self.refused |= request.is_some_and(|request| {
            request.choices.iter().any(|known| {
                known.id == choice
                    && matches!(
                        known.kind,
                        ChoiceKind::RejectOnce | ChoiceKind::RejectAlways
                    )
            })
        });
        if let Some(agent) = &self.agent {
            agent.answer(key, Some(choice));
        }
        self.load_preview(cx);
        cx.emit(AgentEventKind::Approval);
        cx.notify();
    }

    /// 作废所有等用户处理的审批和提问。
    fn clear_requests(&mut self, cx: &mut Context<Self>) {
        if self.needs_approval() {
            self.permissions.clear();
            self.questions.clear();
            cx.emit(AgentEventKind::Approval);
        }
        self.question = None;
        self.plan_text = None;
        self.preview = None;
    }

    /// 为最前面的提问准备好卡片。
    fn prepare_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self.questions.front().map(|request| request.key);
        let shown = self.question.as_ref().map(|(card, _)| card.read(cx).key());
        if wanted == shown {
            return;
        }
        self.question = self.questions.front().cloned().map(|request| {
            let card = cx.new(|cx| QuestionCard::new(request, window, cx));
            let subscription = cx.subscribe(&card, |this, _, Answered(key, answers), cx| {
                if this
                    .questions
                    .front()
                    .is_none_or(|request| request.key != *key)
                {
                    return;
                }
                if let Some(request) = this.questions.pop_front() {
                    // 卡片会消失，问了什么、怎么答的留在对话里。
                    this.notice(Self::answered(&request, answers.as_deref()), false, cx);
                }
                if let Some(agent) = &this.agent {
                    agent.reply(*key, answers.clone());
                }
                cx.emit(AgentEventKind::Approval);
                cx.notify();
            });
            (card, subscription)
        });
    }

    fn answered(request: &QuestionRequest, answers: Option<&[FieldAnswer]>) -> String {
        let answer = match answers {
            None => tr("跳过，由它决定", "Skipped").to_string(),
            Some(answers) => request
                .fields
                .iter()
                .zip(answers)
                .flat_map(|(field, answer)| {
                    let chosen = field
                        .choices
                        .iter()
                        .filter(|choice| answer.selected.contains(&choice.value))
                        .map(|choice| choice.label.clone());
                    let typed = Some(answer.text.trim().to_string());
                    chosen.chain(typed.filter(|text| !text.is_empty()))
                })
                .collect::<Vec<_>>()
                .join(tr("，", ", ")),
        };
        let question = if request.message.is_empty() {
            &request.fields[0].title
        } else {
            &request.message
        };
        let question = question.replace('\n', " ");
        format!("{question} {}{answer}", tr("你的回答：", "You answered: "))
    }

    /// `key` 见 [`option_key`]。会话开始后、正在工作时也能换。
    fn set_option(&mut self, key: &str, value: String, cx: &mut Context<Self>) {
        let Some(option) = self.options.iter_mut().find(|o| option_key(o) == key) else {
            return;
        };
        let id = option.id.clone();
        self.chosen.retain(|(known, _)| known != key);
        // 完全放行只对这次连接有效，不在重新连接时自动恢复。
        if key != "mode" || !is_unrestricted(self.kind, &value) {
            self.chosen.push((key.into(), value.clone()));
        }
        match &self.agent {
            // 连接时会按选过的设置，先显示新的选择。
            None => option.current = value,
            Some(agent) => agent.set_option(id, value),
        }
        self.save_options();
        cx.notify();
    }

    fn plan_switch(&self) -> Option<PlanSwitch> {
        let find = |category: &'static str, off: &str| {
            let option = self.options.iter().find(|o| o.category == category)?;
            let available = option.choices.iter().any(|choice| choice.value == "plan");
            available.then(|| PlanSwitch {
                category,
                off: off.into(),
                on: option.current == "plan",
            })
        };
        find(PLAN_SWITCH, "default").or_else(|| find("mode", self.kind.ask_mode()))
    }

    fn toggle_plan(&mut self, cx: &mut Context<Self>) {
        if let Some(plan) = self.plan_switch() {
            let value = if plan.on { plan.off } else { "plan".into() };
            self.set_option(plan.category, value, cx);
        }
    }

    /// 把命令写在输入框最前面，已经写的内容跟在后面。
    fn insert_command(&mut self, prefix: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            let written = input.value().to_string();
            // 正在打的半个命令换成完整的。
            let rest = if commands::typing(&written) {
                ""
            } else {
                &written
            };
            let text = format!("{prefix} {rest}");
            let end = text.len();
            input.set_value(text, window, cx);
            input.set_selected_range(end..end, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn confirm_unrestricted(
        this: &WeakEntity<Self>,
        value: String,
        window: &mut Window,
        cx: &mut App,
    ) {
        let this = this.clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (this, value) = (this.clone(), value.clone());
            alert
                .title(tr("开启完全访问？", "Turn on full access?"))
                .description(tr(
                    "开启后它不再问你，就能修改和删除电脑上的任何文件（不只是这个项目）、运行任何命令、访问网络。万一出错，可能丢失文件或泄露内容。只在这个对话里有效，断开重连后要重新开启。",
                    "It will change or delete any file on this computer (not only this project), run any command and use the network without asking. A mistake could lose files or leak data. This applies only to this chat and ends when it reconnects.",
                ))
                .show_cancel(true)
                .cancel_text(tr("取消", "Cancel"))
                .ok_text(tr("开启完全访问", "Turn on full access"))
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.set_option("mode", value.clone(), cx)
                    });
                    true
                })
        });
    }

    // ---- 显示 ----

    fn folder_name(path: &Path) -> String {
        path.file_name()
            .map_or_else(|| path.to_string_lossy(), |name| name.to_string_lossy())
            .into_owned()
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let folder = self.cwd.clone().map(|cwd| {
            Button::new("open-folder")
                .ghost()
                .small()
                .icon(IconName::FolderOpen)
                .label(Self::folder_name(&cwd))
                .tooltip(tr("打开工作文件夹", "Open the working folder"))
                .on_click(move |_, _, cx| cx.open_with_system(&cwd))
        });
        div()
            .px_3()
            .py_2()
            .flex()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_1()
                    .text_sm()
                    .child(brand_icon(self.kind).small())
                    .child(self.kind.label()),
            )
            .children(folder)
            .child(div().flex_1())
            .children(side_panel::toggle_button(&self.panel, cx))
    }

    /// 权限的选择按钮。模型和思考强度见 [`ModelPicker`]。
    fn render_mode(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let option = self.options.iter().find(|o| o.category == "mode")?.clone();
        if option.choices.is_empty() {
            return None;
        }
        let kind = self.kind;
        let chosen = option.choices.iter().find(|c| c.value == option.current);
        let current = chosen.map_or_else(
            || option.current.clone(),
            |choice| choice_label(kind, &option, choice),
        );
        let risky = is_unrestricted(kind, &option.current);
        let this = cx.weak_entity();
        let menu = move |menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
            // 计划模式在“+”菜单里开关。
            let choices = option.choices.iter().filter(|c| c.value != "plan");
            choices.fold(menu, |menu, choice| {
                let (this, value) = (this.clone(), choice.value.clone());
                let label = choice_label(kind, &option, choice);
                let item = commands::menu_item(label, mode_hint(kind, choice));
                menu.item(item.checked(choice.value == option.current).on_click(
                    move |_, window, cx| {
                        if is_unrestricted(kind, &value) {
                            Self::confirm_unrestricted(&this, value.clone(), window, cx);
                            return;
                        }
                        let _ =
                            this.update(cx, |this, cx| this.set_option("mode", value.clone(), cx));
                    },
                ))
            })
        };
        Some(
            Button::new("option-mode")
                .ghost()
                .small()
                .label(current)
                .tooltip(if risky {
                    tr(
                        "完全访问：它不会再问你，能改动电脑上的任何文件",
                        "Full access: it never asks and can change any file",
                    )
                } else {
                    tr("权限", "Permissions")
                })
                // 一直醒目，免得忘了自己开着。
                .when(risky, |button| {
                    let icon = gpui_kit::assets::IconName::ShieldAlert;
                    button.danger().icon(Icon::new(icon))
                })
                .dropdown_caret(true)
                .dropdown_menu_with_anchor(Anchor::BottomLeft, menu)
                .into_any_element(),
        )
    }

    fn render_composer(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut left = Vec::new();
        left.push(self.render_add_menu(cx));
        let this = cx.weak_entity();
        let picker = worker_picker(Worker::Agent(self.kind), move |worker, window, cx| {
            let _ = this.update(cx, |this, cx| this.choose_worker(worker, window, cx));
        });
        // 派给它的活不能中途换人。
        if self.member.is_none() {
            left.push(picker.into_any_element());
        }
        left.extend(self.render_mode(cx));
        // Claude Code 的计划模式已经显示在权限按钮上。
        if self
            .plan_switch()
            .is_some_and(|plan| plan.on && plan.category == PLAN_SWITCH)
        {
            left.push(
                Button::new("plan-on")
                    .small()
                    .label(tr("计划模式", "Plan mode"))
                    .icon(IconName::Close)
                    .tooltip(tr("关掉计划模式", "Turn plan mode off"))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_plan(cx)))
                    .into_any_element(),
            );
        }
        let mut right = vec![
            self.render_usage(cx),
            self.models.clone().into_any_element(),
        ];
        let empty = self.input.read(cx).value().trim().is_empty() && self.attached.is_empty();
        if self.running {
            right.push(
                stop_button("stop-agent", cx.listener(|this, _, _, cx| this.stop(cx)))
                    .into_any_element(),
            );
        }
        if !self.running || !empty {
            right.push(
                send_button("send-agent")
                    .disabled(empty || !self.can_send())
                    .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
                    .into_any_element(),
            );
        }
        let attached = self.render_attached(cx);
        let place = (!self.started()).then(|| {
            let recent = self.recent.clone();
            let this = cx.weak_entity();
            place_picker(
                self.cwd.as_deref().map(folder_project),
                false,
                move |_| recent.iter().map(|path| folder_project(path)).collect(),
                move |place, _, cx| {
                    let _ = this.update(cx, |this, cx| this.choose_place(place, cx));
                },
            )
        });
        let view = cx.entity();
        let input = Textarea::new(&self.input)
            .appearance(false)
            .aria_label(tr("任务", "Task"))
            .on_paste(move |item, _, cx| {
                let Some(sources) = from_clipboard(item) else {
                    return false;
                };
                view.update(cx, |this, cx| this.attach(sources, cx));
                true
            });
        div()
            .id("agent-composer")
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if *hovered {
                    this.warm_up(cx);
                }
            }))
            .flex()
            .flex_col()
            .gap_2()
            .children(self.render_suggestions(cx))
            .child(composer(place, attached, input, left, right, cx))
    }

    /// “+”菜单。只列出它现在真能用的。
    fn render_add_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.weak_entity();
        let plan = self.plan_switch().map(|plan| plan.on);
        let goal = self.commands.iter().any(|command| command.name == "goal");
        let (skills, others): (Vec<_>, Vec<_>) = self
            .commands
            .iter()
            .filter(|command| commands::is_listed(command))
            .cloned()
            .partition(SlashCommand::is_skill);
        let extras: Vec<_> = self
            .options
            .iter()
            .filter(|o| !PLACED.contains(&o.category.as_str()) && !o.choices.is_empty())
            .cloned()
            .collect();
        let kind = self.kind;
        let menu = move |mut menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>| {
            for (directories, icon, label) in [
                (
                    false,
                    IconName::File,
                    tr("添加文件或图片", "Add files or images"),
                ),
                (true, IconName::Folder, tr("添加文件夹", "Add a folder")),
            ] {
                let this = this.clone();
                menu = menu.item(
                    PopupMenuItem::new(label)
                        .icon(icon)
                        .on_click(move |_, _, cx| {
                            let _ = this.update(cx, |this, cx| this.pick_files(directories, cx));
                        }),
                );
            }
            if plan.is_some() || goal {
                menu = menu.separator();
            }
            if let Some(on) = plan {
                let this = this.clone();
                let item = commands::menu_item(
                    tr("计划模式", "Plan mode").into(),
                    tr(
                        "先写计划，你同意了再动手",
                        "Write a plan first and wait for your approval",
                    )
                    .into(),
                );
                menu = menu.item(item.checked(on).on_click(move |_, _, cx| {
                    let _ = this.update(cx, |this, cx| this.toggle_plan(cx));
                }));
            }
            if goal {
                let this = this.clone();
                let item = commands::menu_item(
                    tr("目标", "Goal").into(),
                    tr(
                        "定一个目标，它会一直做到完成",
                        "Set a goal and it keeps working until it is done",
                    )
                    .into(),
                );
                menu = menu.item(item.on_click(move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| this.insert_command("/goal", window, cx));
                }));
            }
            if !(extras.is_empty() && skills.is_empty() && others.is_empty()) {
                menu = menu.separator();
            }
            for option in &extras {
                let (this, option) = (this.clone(), option.clone());
                menu = menu.submenu(extra_label(&option), window, cx, move |menu, _, _| {
                    option.choices.iter().fold(menu, |menu, choice| {
                        let (this, id) = (this.clone(), option.id.clone());
                        let value = choice.value.clone();
                        let label = choice_label(kind, &option, choice);
                        let item = commands::menu_item(label, choice.description.clone());
                        menu.item(item.checked(choice.value == option.current).on_click(
                            move |_, _, cx| {
                                let _ = this
                                    .update(cx, |this, cx| this.set_option(&id, value.clone(), cx));
                            },
                        ))
                    })
                });
            }
            let both = if skills.is_empty() {
                tr("命令和技能", "Commands and skills")
            } else {
                tr("命令", "Commands")
            };
            for (label, list) in [(tr("技能", "Skills"), &skills), (both, &others)] {
                if list.is_empty() {
                    continue;
                }
                let (this, list) = (this.clone(), list.clone());
                menu = menu.submenu(label, window, cx, move |menu, _, _| {
                    let menu = menu.scrollable(true).max_h(px(360.));
                    list.iter().fold(menu, |menu, command| {
                        let (this, prefix) = (this.clone(), command.prefix());
                        let item = commands::menu_item(prefix.clone(), commands::describe(command));
                        menu.item(item.on_click(move |_, window, cx| {
                            let _ = this
                                .update(cx, |this, cx| this.insert_command(&prefix, window, cx));
                        }))
                    })
                });
            }
            menu
        };
        Button::new("attach-agent")
            .ghost()
            .small()
            .icon(IconName::Plus)
            .tooltip(tr(
                "添加文件、计划模式、技能和命令",
                "Files, plan mode, skills and commands",
            ))
            .dropdown_menu_with_anchor(Anchor::BottomLeft, menu)
            .into_any_element()
    }

    /// 打了“/”或“$”之后，列出对得上的命令和技能。
    fn render_suggestions(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let typed = self.input.read(cx).value();
        if !commands::typing(&typed) {
            return None;
        }
        let found = commands::matching(&self.commands, &typed);
        if found.is_empty() {
            return None;
        }
        let rows =
            found.into_iter().enumerate().map(|(index, command)| {
                let prefix = command.prefix();
                let name = SharedString::from(prefix.clone());
                div()
                    .id(("suggestion", index))
                    .px_2()
                    .py_1()
                    .flex()
                    .gap_2()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|style| style.bg(cx.theme().accent))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.insert_command(&prefix, window, cx)
                    }))
                    .child(div().flex_none().child(name))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(commands::describe(command))),
                    )
            });
        Some(
            div()
                .p_1()
                .rounded_lg()
                .border_1()
                .border_color(cx.theme().border)
                .text_sm()
                .children(rows)
                .into_any_element(),
        )
    }

    /// 上下文用了多少，一直显示。快满时换成提醒的颜色。
    fn render_usage(&self, cx: &App) -> AnyElement {
        let percent = self
            .usage
            .map_or(0, |(used, size)| (used * 100 / size).min(100));
        let tip = match self.usage {
            Some((used, size)) => format!(
                "{} {percent}% · {} / {}",
                tr("上下文已用", "Context used"),
                short_count(used),
                short_count(size)
            ),
            None => tr(
                "上下文：发出消息后显示用了多少",
                "Context: shows how much is used once you send a message",
            )
            .into(),
        };
        let color = if percent >= 80 {
            cx.theme().warning
        } else {
            cx.theme().muted_foreground
        };
        Button::new("context-usage")
            .ghost()
            .small()
            .child(
                ProgressCircle::new("context-ring")
                    .value(percent as f32)
                    .color(color),
            )
            .when(percent >= 80, |button| {
                button.child(div().text_color(color).child(format!("{percent}%")))
            })
            .tooltip(tip)
            .into_any_element()
    }

    fn render_attached(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.attached.is_empty() && self.attach_error.is_none() {
            return None;
        }
        let items: Vec<_> = self
            .attached
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let preview = match item {
                    Attached::Content(attachment) => self.images.preview(attachment, true, cx),
                    Attached::File(_) => Self::file_chip(item.name(), cx),
                };
                div().flex().items_center().child(preview).child(
                    Button::new(("remove-attached", index))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip(tr("移除", "Remove"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.attached.remove(index);
                            cx.notify();
                        })),
                )
            })
            .collect();
        let error = self.attach_error.clone();
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .children(items)
                .children(
                    error.map(|error| div().text_sm().text_color(cx.theme().danger).child(error)),
                )
                .into_any_element(),
        )
    }

    fn file_chip(name: String, cx: &App) -> Div {
        div()
            .max_w(px(240.))
            .px_2()
            .py_1()
            .flex()
            .items_center()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .text_sm()
            .child(Icon::new(IconName::File).small())
            .child(div().min_w_0().truncate().child(SharedString::from(name)))
    }

    /// 发第一条消息之前显示的。在哪个文件夹里做，就在输入框上面选。
    fn render_start(&self, cx: &App) -> AnyElement {
        let mode = self.options.iter().find(|o| o.category == "mode");
        let asks = mode.is_none_or(|mode| self.kind.approval(&mode.current) == Some(Approval::Ask));
        let note = if self.cwd.is_some() {
            if asks {
                tr(
                    "它在下面选的文件夹里工作。修改文件、运行命令前都会先问你，改动可以撤回。",
                    "It works in the folder below. It asks before changing files or running commands, and edits can be undone.",
                )
            } else {
                tr(
                    "它在下面选的文件夹里工作，有些操作不会先问你。改动可以撤回。",
                    "It works in the folder below and will do some things without asking. Edits can be undone.",
                )
            }
        } else {
            tr(
                "先在下面选一个文件夹，它会在里面工作。请只选你信任的文件夹。",
                "Choose a folder below for it to work in. Pick only folders you trust.",
            )
        };
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .px_4()
            .child(brand_icon(self.kind).size_8())
            .child(
                div()
                    .text_2xl()
                    .child(tr("我们来做点什么？", "What shall we build?")),
            )
            .child(
                div()
                    .text_sm()
                    .text_center()
                    .text_color(cx.theme().muted_foreground)
                    .child(note),
            )
            .into_any_element()
    }

    /// 不能直接使用时的说明和下一步。
    fn render_setup(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let recheck = |cx: &mut Context<Self>| {
            Button::new("recheck")
                .small()
                .label(tr("重新检查", "Check again"))
                .on_click(cx.listener(|this, _, _, cx| this.check(true, cx)))
        };
        if let Some(download) = self.downloads.read(cx).state(self.kind).cloned() {
            return Some(self.render_download(&download, cx));
        }
        let (text, actions): (String, Vec<AnyElement>) = match &self.setup {
            SetupState::Done(Setup::Ready(_)) => return None,
            SetupState::Checking => (
                tr("正在检查运行环境…", "Checking your setup…").into(),
                vec![Spinner::new().small().into_any_element()],
            ),
            SetupState::Failed(error) => (error.clone(), vec![recheck(cx).into_any_element()]),
            SetupState::Untrusted(_, found) => {
                let mut files = found.files.iter().take(3).cloned().collect::<Vec<_>>();
                if found.files.len() > files.len() {
                    files.push("…".into());
                }
                let text = tr(
                    "这个文件夹里有会自动运行的设置（{files}）。{name} 一打开它就会照着运行程序，不再另外问你。自己的或信得过的项目可以继续，来路不明的先不要。",
                    "This folder has settings that run by themselves ({files}). {name} starts those programs as soon as it opens the folder, without asking again. Continue only if you trust where it came from.",
                )
                .replace("{name}", self.kind.label())
                .replace("{files}", &files.join(", "));
                let trust = Button::new("trust-folder")
                    .small()
                    .label(tr("信任，继续", "Trust and continue"))
                    .on_click(cx.listener(|this, _, _, cx| this.trust_folder(cx)));
                let other = (!self.started() && self.member.is_none()).then(|| {
                    Button::new("other-folder")
                        .small()
                        .label(tr("换一个文件夹", "Choose another folder"))
                        .on_click(cx.listener(|this, _, _, cx| this.pick_folder(cx)))
                        .into_any_element()
                });
                let actions = [trust.into_any_element()].into_iter().chain(other);
                (text, actions.collect())
            }
            SetupState::Done(Setup::NodeMissing) => {
                let text = tr(
                    "需要先安装 Node.js 22 或更新的版本，装好后点“重新检查”。",
                    "Install Node.js 22 or newer first, then check again.",
                );
                let open = Button::new("open-node")
                    .primary()
                    .small()
                    .label(tr("打开下载页", "Open the download page"))
                    .on_click(|_, _, cx| cx.open_url(NODE_URL));
                (
                    text.into(),
                    vec![open.into_any_element(), recheck(cx).into_any_element()],
                )
            }
            SetupState::Done(Setup::NeedsInstall { reuse, node }) => {
                let reuse = *reuse;
                let size = self.kind.download_size(reuse) + if *node { 100 } else { 0 };
                let text = format!(
                    "{} {} {} {size} MB{}",
                    tr("第一次用", "The first time you use"),
                    self.kind.label(),
                    tr("要先准备组件，大约占", "it needs its components, about"),
                    tr(
                        "。不用自己装别的东西，写好要求直接发送也可以。",
                        ". Nothing else to install, and you can also just send your message."
                    ),
                );
                let install = Button::new("install-agent")
                    .primary()
                    .small()
                    .label(tr("现在准备", "Get it ready"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let kind = this.kind;
                        this.downloads
                            .update(cx, |downloads, cx| downloads.start(kind, reuse, cx));
                    }));
                (text, vec![install.into_any_element()])
            }
        };
        Some(self.render_card("setup", text, actions, cx))
    }

    fn render_download(&self, download: &Download, cx: &mut Context<Self>) -> AnyElement {
        let kind = self.kind;
        if let Download::Failed(error) = download {
            let retry = Button::new("retry-download")
                .primary()
                .small()
                .label(tr("再试一次", "Try again"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let reuse = matches!(
                        this.setup,
                        SetupState::Done(Setup::NeedsInstall { reuse: true, .. })
                    );
                    this.downloads
                        .update(cx, |downloads, cx| downloads.start(kind, reuse, cx));
                }));
            return self.render_card("setup", error.clone(), vec![retry.into_any_element()], cx);
        }
        let percent = download.percent();
        let text = match download {
            Download::Waiting => format!(
                "{}{}",
                kind.label(),
                tr(" 在排队，前一个准备好就轮到它", " is next in line")
            ),
            _ => format!(
                "{} {} {percent}%",
                tr("正在准备", "Getting ready:"),
                kind.label()
            ),
        };
        let note = if self.send_when_ready {
            tr(
                "准备好后自动发送你写的内容。",
                "Your message will be sent when it is ready.",
            )
        } else {
            tr(
                "可以先写要求，也可以去别的对话，不影响下载。",
                "Write your request now or switch chats; this keeps going.",
            )
        };
        let cancel = Button::new("cancel-download")
            .ghost()
            .small()
            .label(tr("取消", "Cancel"))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.send_when_ready = false;
                this.downloads
                    .update(cx, |downloads, cx| downloads.cancel(kind, cx));
                this.check(true, cx);
            }));
        let bar = ProgressBar::new("download").value(f32::from(percent));
        div()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .text_sm()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(text)
                    .child(cancel),
            )
            .child(bar)
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(note),
            )
            .into_any_element()
    }

    fn render_login(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let methods = self.login.as_ref()?;
        let in_terminal = methods.iter().any(|m| m.terminal_args.is_some());
        let mut actions: Vec<_> = methods
            .iter()
            .enumerate()
            .map(|(index, method)| {
                let target = method.clone();
                Button::new(("login", index))
                    .small()
                    .when(index == 0, |button| button.primary())
                    .label(login_label(&method.name))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.start_login(target.clone(), cx)),
                    )
                    .into_any_element()
            })
            .collect();
        actions.push(
            Button::new("logged-in")
                .small()
                .label(tr("我已登录，重试", "I have signed in, retry"))
                .on_click(cx.listener(|this, _, _, cx| this.logged_in(cx)))
                .into_any_element(),
        );
        let hint = if in_terminal {
            tr(
                "需要登录。会打开一个终端窗口，在里面完成登录后回到这里重试。",
                " needs you to sign in. A terminal window opens; finish there, then retry here.",
            )
        } else {
            tr(
                "需要登录。会打开浏览器，完成后自动继续。",
                " needs you to sign in. Your browser opens, and work continues afterwards.",
            )
        };
        let mut text = format!("{}{}{hint}", self.kind.label(), tr(" ", ""));
        if self.last_prompt.is_some() {
            text.push_str(tr(
                "刚才发的消息还在，登录后会接着做。",
                " Your message is kept and continues after you sign in.",
            ));
        }
        Some(self.render_card("login", text, actions, cx))
    }

    fn render_card(
        &self,
        id: &'static str,
        text: String,
        actions: Vec<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        div()
            .id(id)
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .child(SharedString::from(text))
            .child(div().flex().flex_wrap().gap_2().children(actions))
            .into_any_element()
    }

    fn render_permission(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let request = self.permissions.front()?;
        let key = request.key;
        let tool = self.log.tool(&request.tool.id)?;
        let waiting = self.permissions.len() - 1;
        let question = match tool.kind {
            ToolKind::SwitchMode => tr("计划写好了，开始做吗？", "The plan is ready. Start?"),
            _ if tool.command.is_some() => tr("运行这个命令？", "Run this command?"),
            ToolKind::Edit => tr("修改这些文件？", "Change these files?"),
            ToolKind::Delete => tr("删除？", "Delete?"),
            ToolKind::Fetch => tr("访问网络？", "Use the network?"),
            _ => tr("允许这个操作？", "Allow this action?"),
        };
        let planned = tool.kind == ToolKind::SwitchMode;
        // 完全放行只能从权限选择里打开，那里会再确认一次。
        let choices = request
            .choices
            .iter()
            .enumerate()
            .filter(|(_, choice)| !(planned && choice.name.contains("bypass")));
        let buttons = choices.map(|(index, choice)| {
            let id = choice.id.clone();
            let button = Button::new(("permission", index)).small();
            match choice.kind {
                kind if planned => button
                    .when(kind == ChoiceKind::AllowOnce, |button| button.primary())
                    .label(plan_choice_label(&choice.name, kind)),
                ChoiceKind::AllowOnce => button.primary().label(tr("允许这一次", "Allow once")),
                ChoiceKind::AllowAlways => button.label(tr("始终允许", "Always allow")),
                ChoiceKind::RejectOnce => button.label(tr("拒绝", "Reject")),
                ChoiceKind::RejectAlways => button.label(tr("始终拒绝", "Always reject")),
            }
            .on_click(cx.listener(move |this, _, _, cx| this.answer(key, id.clone(), cx)))
        });
        let buttons: Vec<_> = buttons.collect();
        // “始终允许”的范围由对方决定，必须让用户看到原文。
        let scopes = request
            .choices
            .iter()
            .filter(|c| {
                !planned && matches!(c.kind, ChoiceKind::AllowAlways | ChoiceKind::RejectAlways)
            })
            .map(|choice| {
                let label = match choice.kind {
                    ChoiceKind::AllowAlways => tr("始终允许", "Always allow"),
                    _ => tr("始终拒绝", "Always reject"),
                };
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!(
                        "{label}{}{}",
                        tr("：", ": "),
                        scope_label(&choice.name)
                    ))
            });
        let cwd = self.cwd.as_deref().unwrap_or(Path::new(""));
        let detail = match &tool.command {
            Some(command) => command.clone(),
            None if tool.kind == ToolKind::Fetch => tool.title.clone(),
            None => steps::describe(tool, cwd, false),
        };
        let note = tool.note.clone().filter(|_| tool.command.is_some());
        let plan = self.plan_text.as_ref().filter(|(shown, _)| *shown == key);
        let preview = self.preview.as_ref().filter(|preview| preview.key == key);
        Some(
            div()
                .id("permission-card")
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .rounded_lg()
                .border_1()
                .border_color(cx.theme().warning)
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .child(question)
                        .children((waiting > 0).then(|| {
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("{} {waiting}", tr("还有", "More:")))
                        })),
                )
                .children(note.map(|note| {
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(SharedString::from(note))
                }))
                .children(plan.map(|(_, text)| {
                    div()
                        .id("plan-detail")
                        .max_h(px(320.))
                        .overflow_y_scroll()
                        .child(TextView::new(text).safe_links().selectable(true))
                }))
                .children((!planned).then(|| {
                    div()
                        .id("permission-detail")
                        .max_h(px(160.))
                        .overflow_y_scroll()
                        .p_2()
                        .rounded_md()
                        .bg(cx.theme().secondary)
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_sm()
                        .child(SharedString::from(detail))
                }))
                .children(preview.map(|preview| {
                    div()
                        .h(px((16. + 21. * preview.lines as f32).min(240.)))
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(Diff::new(&preview.diff).size_full())
                }))
                .children(scopes)
                .child(div().flex().flex_wrap().gap_2().children(buttons))
                .into_any_element(),
        )
    }

    fn toggle(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.expanded.remove(&index) {
            self.expanded.insert(index);
        }
        self.remeasure(index, cx);
        cx.notify();
    }

    /// 一轮的最后一项下面写明改了几个文件，可以撤回。
    fn render_item(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let entry = self.render_entry(index, cx);
        match self.render_round(index, cx) {
            Some(round) => div().child(entry).child(round).into_any_element(),
            None => entry,
        }
    }

    fn render_entry(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        if let Some(group) = steps::group(self.log.entries(), index) {
            // 整组在第一项的位置显示。
            return if group.start == index {
                self.render_steps(group, cx)
            } else {
                div().into_any_element()
            };
        }
        let Some(entry) = self.log.entries().get(index) else {
            return div().into_any_element();
        };
        let row = Self::row();
        let muted = cx.theme().muted_foreground;
        match entry {
            Entry::User { text, files, added } => {
                let images = self.sent_images.get(&index);
                let names: Vec<_> = match images {
                    // 已经显示了缩略图的不再写名字。
                    Some(images) => files.iter().skip(images.len()).cloned().collect(),
                    None => files.clone(),
                };
                let previews: Vec<_> = images
                    .into_iter()
                    .flatten()
                    .map(|image| self.images.preview(image, false, cx))
                    .collect();
                row.pt_2()
                    .items_end()
                    .gap_1()
                    .children(added.then(|| {
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr("中途补充", "Added while working"))
                    }))
                    .children(previews)
                    .children(names.into_iter().map(|name| Self::file_chip(name, cx)))
                    .when(!text.is_empty(), |row| {
                        row.child(
                            div()
                                .max_w(relative(0.8))
                                .px_3()
                                .py_2()
                                .rounded_lg()
                                .bg(cx.theme().secondary)
                                .child(SharedString::from(text.clone())),
                        )
                    })
                    .into_any_element()
            }
            Entry::Text { text } => {
                let state = self.rendered[index].get_or_insert_with(|| {
                    let text = shown(text).into_owned();
                    cx.new(|cx| TextViewState::markdown(&text, cx))
                });
                row.child(
                    TextView::new(state)
                        .safe_links()
                        .selectable(true)
                        .code_block_actions(|block, _, _| {
                            Clipboard::new("copy-code").value(block.code())
                        }),
                )
                .into_any_element()
            }
            Entry::Notice { text, error } => {
                // 第一行是说明，后面是原文。
                let (reason, detail) = text.split_once('\n').unwrap_or((text, ""));
                row.text_sm()
                    .text_color(if *error { cx.theme().danger } else { muted })
                    .child(SharedString::from(reason.to_string()))
                    .when(!detail.is_empty(), |row| {
                        row.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(SharedString::from(detail.to_string())),
                        )
                    })
                    .into_any_element()
            }
            Entry::Thought { .. } | Entry::Tool(_) | Entry::Plan { .. } => {
                unreachable!("步骤已经合在一组里显示")
            }
        }
    }

    fn row() -> Div {
        div()
            .w_full()
            .max_w(px(760.))
            .mx_auto()
            .px_4()
            .pb_4()
            .flex()
            .flex_col()
    }

    /// 连续的步骤：平时只有一行概括，点开看每一步。
    fn render_steps(&mut self, group: Range<usize>, cx: &mut Context<Self>) -> AnyElement {
        let start = group.start;
        let live = self.running && group.end == self.log.entries().len();
        let entries = &self.log.entries()[group.clone()];
        let tools = entries.iter().filter(|e| matches!(e, Entry::Tool(_)));
        let single = tools.count() == 1 && entries.len() == 1;
        let open = single || self.open_groups.contains(&start);
        let cwd = self.cwd.as_deref().unwrap_or(Path::new(""));
        let muted = cx.theme().muted_foreground;
        let mut title = steps::summary(entries);
        if title.is_empty() {
            title = if live {
                steps::activity(entries, cwd)
            } else {
                tr("思考过程", "Reasoning").into()
            };
        }
        let failed = entries
            .iter()
            .filter(|e| matches!(e, Entry::Tool(tool) if tool.status == ToolStatus::Failed))
            .count();
        let header = (!single).then(|| {
            div()
                .id(("steps", start))
                .flex()
                .items_center()
                .gap_1()
                .text_sm()
                .text_color(muted)
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.open_groups.remove(&start) {
                        this.open_groups.insert(start);
                    }
                    this.remeasure(start, cx);
                    cx.notify();
                }))
                .child(
                    Icon::new(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .small(),
                )
                .child(title)
                .children((failed > 0).then(|| {
                    format!(
                        "{}{failed}{}",
                        tr("（", "("),
                        tr(" 步没成功）", " did not succeed)")
                    )
                }))
        });
        // 收起时也能看到改了哪些文件。
        let mut edited: Vec<&str> = Vec::new();
        for entry in entries {
            if let Entry::Tool(tool) = entry
                && tool.status == ToolStatus::Completed
            {
                for change in &tool.changes {
                    if !edited.contains(&change.path.as_str()) {
                        edited.push(&change.path);
                    }
                }
            }
        }
        let files: Vec<_> = edited
            .iter()
            .filter(|_| !open)
            .enumerate()
            .map(|(file, path)| {
                self.file_link(
                    format!("group-{start}-{file}"),
                    relative_path(path, cwd),
                    cx,
                )
            })
            .collect();
        // 只有思考时，点开就直接看全文。
        let only_thoughts = entries.iter().all(|e| matches!(e, Entry::Thought { .. }));
        let mut rows = Vec::new();
        for index in group.filter(|_| open) {
            rows.extend(match &self.log.entries()[index] {
                Entry::Tool(tool) => Some(self.render_tool(index, tool, cx).into_any_element()),
                Entry::Plan { steps } => {
                    Some(side_panel::plan_steps(steps, self.running, cx).into_any_element())
                }
                _ => self.render_thought(index, only_thoughts, cx),
            });
        }
        Self::row()
            .children(header)
            .when(!files.is_empty(), |row| {
                row.child(
                    div()
                        .pl_4()
                        .pt_1()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .children(files),
                )
            })
            .when(!rows.is_empty(), |row| {
                row.child(
                    div()
                        .when(!single, |this| this.pl_4().pt_1())
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(rows),
                )
            })
            .into_any_element()
    }

    /// 点了在改动里显示这个文件。
    fn file_link(&self, id: String, path: String, cx: &mut Context<Self>) -> Button {
        let target = path.clone();
        Button::new(SharedString::from(id))
            .link()
            .small()
            .label(path)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.panel.update(cx, |panel, cx| panel.open_changes(cx));
                this.changes
                    .update(cx, |changes, cx| changes.show_file(&target, cx));
                cx.notify();
            }))
    }

    fn render_thought(
        &mut self,
        index: usize,
        open: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let Entry::Thought { text } = &self.log.entries()[index] else {
            return None;
        };
        let text = steps::thought(text);
        let open = open || self.expanded.contains(&index);
        let content = if open {
            let state = self.rendered[index]
                .get_or_insert_with(|| cx.new(|cx| TextViewState::markdown(&text, cx)));
            TextView::new(state)
                .safe_links()
                .selectable(true)
                .into_any_element()
        } else {
            let line = text.lines().next().unwrap_or_default().replace("**", "");
            div().truncate().child(line).into_any_element()
        };
        Some(
            div()
                .id(("thought", index))
                .px_2()
                .flex()
                .gap_2()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .when(!open, |this| {
                    this.cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle(index, cx)))
                })
                .child(Icon::new(IconName::Bot).small())
                .child(div().flex_1().min_w_0().child(content))
                .into_any_element(),
        )
    }

    /// 工作期间一直显示的计划进度。
    fn render_plan(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        // 右侧栏里已经有完整的进度，不用写两遍。
        if !self.running || self.panel.read(cx).shows_progress() {
            return None;
        }
        let turn = &self.log.entries()[self.log.turn_start()..];
        let plan = turn.iter().find_map(|entry| match entry {
            Entry::Plan { steps } if !steps.is_empty() => Some(steps),
            _ => None,
        })?;
        let (done, total, current) = steps::progress(plan);
        let current = current.unwrap_or(tr("全部完成", "All done")).to_string();
        Some(
            div()
                .px_3()
                .py_2()
                .flex()
                .flex_col()
                .gap_2()
                .rounded_lg()
                .border_1()
                .border_color(cx.theme().border)
                .text_sm()
                .child(
                    div()
                        .id("plan-progress")
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.plan_open = !this.plan_open;
                            cx.notify();
                        }))
                        .child(format!("{} {done}/{total}", tr("计划", "Plan")))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(cx.theme().muted_foreground)
                                .child(current),
                        )
                        .child(
                            Icon::new(if self.plan_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronUp
                            })
                            .small(),
                        ),
                )
                .when(self.plan_open, |this| {
                    this.child(
                        div()
                            .id("plan-steps")
                            .max_h(px(200.))
                            .overflow_y_scroll()
                            .child(side_panel::plan_steps(plan, self.running, cx)),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_tool(
        &self,
        index: usize,
        tool: &ToolCall,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let waiting = self.permissions.iter().any(|r| r.tool.id == tool.id);
        let (status, color) = match tool.status {
            _ if waiting => (tr("等你批准", "Waiting for you"), cx.theme().warning),
            ToolStatus::Completed => ("", cx.theme().muted_foreground),
            ToolStatus::Failed => (tr("没成功", "Did not succeed"), cx.theme().danger),
            ToolStatus::Stopped => (tr("没做完", "Not finished"), cx.theme().muted_foreground),
            _ => (tr("进行中", "Running"), cx.theme().muted_foreground),
        };
        let detailed = !tool.output.is_empty() || tool.command.is_some();
        let expanded = detailed && self.expanded.contains(&index);
        let cwd = self.cwd.as_deref().unwrap_or(Path::new(""));
        let files: Vec<_> = tool
            .changes
            .iter()
            // 没做完时还没有改动可看。
            .filter(|_| tool.status == ToolStatus::Completed)
            .enumerate()
            .map(|(file, change)| {
                let path = relative_path(&change.path, cwd);
                let link = self.file_link(format!("tool-{index}-file-{file}"), path, cx);
                // 只有一个文件时，标题里已经写了名字。
                if tool.changes.len() == 1 {
                    link.label(tr("查看改动", "View changes"))
                } else {
                    link
                }
            })
            .collect();
        let title = steps::describe(tool, cwd, !tool.is_finished() && !waiting);
        div()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .text_sm()
            .child(
                div()
                    .id(("tool", index))
                    .px_2()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(detailed, |this| {
                        this.cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle(index, cx)))
                    })
                    .child(Icon::new(tool_icon(tool.kind)).small())
                    .child(div().flex_1().min_w_0().truncate().child(title))
                    .child(div().flex_none().text_color(color).child(status))
                    .children(detailed.then(|| {
                        Icon::new(if expanded {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        })
                        .small()
                    })),
            )
            .when(!files.is_empty(), |this| {
                this.child(
                    div()
                        .px_2()
                        .pb_1()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .children(files),
                )
            })
            .when(expanded, |this| {
                let lines: Vec<_> = tool.output.lines().collect();
                let shown = lines[lines.len().saturating_sub(OUTPUT_LINES)..].join("\n");
                this.child(
                    div()
                        .p_2()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(cx.theme().muted_foreground)
                        .children(tool.command.clone().map(|command| {
                            div()
                                .text_color(cx.theme().foreground)
                                .child(format!("$ {command}"))
                        }))
                        .child(SharedString::from(shown)),
                )
            })
    }

    /// 给右侧栏的进度。只用通用的对话记录，所以各家都有。
    fn progress(&self) -> Progress {
        let turn = &self.log.entries()[self.log.turn_start()..];
        let cwd = self.cwd.as_deref().unwrap_or(Path::new(""));
        let waiting = self.needs_approval();
        let took = self.took.map(|took| steps::duration(took.as_secs()));
        let status = if waiting {
            tr("等你决定后继续", "Waiting for your decision").into()
        } else if self.running {
            steps::activity(turn, cwd)
        } else if self.failed {
            tr("出错停下了", "Stopped by an error").into()
        } else {
            let label = if self.stopped {
                tr("已停止，用时", "Stopped after")
            } else {
                tr("这一轮结束了，用时", "Finished in")
            };
            took.map(|took| format!("{label} {took}"))
                .or_else(|| {
                    (!turn.is_empty()).then(|| tr("这一轮已经停了", "This turn has stopped").into())
                })
                .unwrap_or_default()
        };
        let plan = turn.iter().rev().find_map(|entry| match entry {
            Entry::Plan { steps } => Some(steps.clone()),
            _ => None,
        });
        let step = |tool: &ToolCall| {
            let waiting = self.permissions.iter().any(|r| r.tool.id == tool.id);
            let state = match tool.status {
                _ if waiting => StepState::Waiting,
                ToolStatus::Completed => StepState::Done,
                ToolStatus::Failed => StepState::Failed,
                ToolStatus::Stopped => StepState::Stopped,
                _ => StepState::Running,
            };
            Step {
                icon: tool_icon(tool.kind),
                title: steps::describe(tool, cwd, state == StepState::Running),
                state,
            }
        };
        let tools = turn.iter().filter_map(|entry| match entry {
            Entry::Tool(tool) => Some(step(tool)),
            _ => None,
        });
        Progress {
            status,
            running: self.running,
            waiting,
            failed: self.failed,
            stopped: self.stopped || self.took.is_none(),
            plan: plan.unwrap_or_default(),
            steps: tools.collect(),
        }
    }

    /// 正在做什么、用了多久；做完后是这一轮的结果。
    fn render_status(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let muted = cx.theme().muted_foreground;
        let line = div()
            .flex()
            .items_center()
            .gap_2()
            .text_sm()
            .text_color(muted);
        if self.running {
            let text = if self.needs_approval() {
                tr("等你决定后继续", "Waiting for your decision").to_string()
            } else {
                let cwd = self.cwd.as_deref().unwrap_or(Path::new(""));
                let turn = &self.log.entries()[self.log.turn_start()..];
                steps::activity(turn, cwd)
            };
            let seconds = self.started_at.map_or(0, |at| at.elapsed().as_secs());
            return Some(
                line.child(Spinner::new().small())
                    .child(div().min_w_0().truncate().child(text))
                    .child(
                        div()
                            .flex_none()
                            .child(format!("· {}", steps::duration(seconds))),
                    )
                    .into_any_element(),
            );
        }
        let count = self.changes.read(cx).file_count(cx);
        if count == 0 && self.took.is_none() && !self.failed {
            return None;
        }
        let took = self
            .took
            .map(|took| format!("{} {}", tr("用时", "Took"), steps::duration(took.as_secs())));
        let retry = self.failed.then(|| {
            Button::new("retry")
                .primary()
                .small()
                .label(resume_text())
                .disabled(!self.can_submit())
                .on_click(cx.listener(|this, _, _, cx| this.retry(cx)))
        });
        let review = (count > 0 && !self.panel.read(cx).shows_changes()).then(|| {
            let (added, removed) = self.changes.read(cx).line_count(cx);
            Button::new("review-changes")
                .small()
                .label(format!(
                    "{}{count} {}  +{added} −{removed}",
                    tr("查看改动：", "Review changes: "),
                    tr("个文件", "files")
                ))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.panel.update(cx, |panel, cx| panel.open_changes(cx));
                    cx.notify();
                }))
        });
        Some(
            line.children(retry)
                .children(took)
                .child(div().flex_1())
                .children(review)
                .into_any_element(),
        )
    }

    fn render_conversation(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let fresh = !self.started();
        let body = (!fresh).then(|| {
            MessageScroller::new("agent-log", self.scroller.clone(), move |index, _, cx| {
                view.update(cx, |this, cx| this.render_item(index, cx))
            })
            .with_jump_button_label(tr("回到最新", "Jump to latest"))
            // 间距由每一项自己留，合进步骤组的项才能不占地方。
            .with_row_style(StyleRefinement::default().pb_0())
            .size_full()
        });
        let question = self.question.as_ref().map(|(card, _)| card.clone());
        let cards: Vec<_> = [
            self.render_setup(cx),
            self.render_login(cx),
            self.render_permission(cx),
        ]
        .into_iter()
        .flatten()
        .collect();
        div()
            .size_full()
            .min_w_0()
            .flex()
            .flex_col()
            // 新对话把输入框放在中间，开始之后才到底部。
            .when(fresh, |this| {
                this.justify_center().child(self.render_start(cx))
            })
            .children(body.map(|body| div().flex_1().min_h_0().child(body)))
            .child(
                div()
                    .w_full()
                    .max_w(px(760.))
                    .mx_auto()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(cards)
                    .children(question)
                    .children(self.render_plan(cx))
                    .children(self.render_status(cx))
                    // 做完的活已经合起来了，要再改就对整个团队说。
                    .children(
                        (self.member.is_none() || self.running).then(|| self.render_composer(cx)),
                    ),
            )
            .into_any_element()
    }
}

impl Render for AgentView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.prepare_question(window, cx);
        let hint = (self.kind, self.running, self.steering);
        if self.hinted != hint {
            self.hinted = hint;
            self.input.update(cx, |input, cx| {
                input.set_placeholder(
                    placeholder(self.kind, self.running, self.steering),
                    window,
                    cx,
                )
            });
        }
        self.models.update(cx, |models, cx| {
            models.sync(self.kind, &self.options, window, cx)
        });
        let conversation = div()
            .size_full()
            .min_w_0()
            .flex()
            .flex_col()
            .children(self.started().then(|| self.render_toolbar(cx)))
            .child(div().flex_1().min_h_0().child(self.render_conversation(cx)));
        let content = side_panel::layout(conversation, &self.panel, window, cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .drag_over::<ExternalPaths>(|style, _, _, cx| style.bg(cx.theme().accent))
            .on_drop(cx.listener(|this, files: &ExternalPaths, _, cx| {
                let paths = files.paths().iter().cloned();
                this.attach(paths.map(Source::File).collect(), cx)
            }))
            .child(content)
    }
}

/// 登录方式的名字由各家工具给出，都是英文；认识的换成看得懂的说法。
fn login_label(name: &str) -> SharedString {
    match name {
        "Claude Subscription" => tr("用 Claude 订阅账号登录", "Claude subscription"),
        "Anthropic Console" => tr(
            "用 Anthropic 控制台登录（按量付费）",
            "Anthropic Console (pay as you go)",
        ),
        "ChatGPT" => tr("用 ChatGPT 账号登录", "ChatGPT account"),
        other => return SharedString::from(other.to_string()),
    }
    .into()
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };

    use futures_channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{
        AppContext as _, Entity, TestAppContext, WindowHandle, base::Root, test::TestWindowExt as _,
    };
    use nova_agents::{
        AgentCommand, AgentEvent, AgentHandle, AgentKind, AgentRequest, ChoiceKind, ConfigChoice,
        ConfigOption, Entry, FileChange, Gateway, InstallStep, LoginMethod, PermissionChoice,
        PermissionRequest, SessionStart, Setup, ToolKind, ToolStatus, ToolUpdate, TurnEnd,
        question_request,
    };
    use nova_store::Store;
    use tokio::sync::mpsc;

    use super::{
        AgentEventKind, AgentHost, AgentView, Attached, FRAME, Services, SetupState, Source,
        Worker, placeholder, resume_text,
    };
    use crate::model::SharedModels;

    type Connection = (
        mpsc::UnboundedReceiver<AgentRequest>,
        UnboundedSender<AgentEvent>,
        SessionStart,
    );

    /// 由测试扮演 Claude Code 或 Codex。
    struct FakeHost {
        snapshots: PathBuf,
        connections: Mutex<Vec<Connection>>,
        /// 组件还没下载。
        missing: AtomicBool,
    }

    impl AgentHost for FakeHost {
        fn check(&self, _: AgentKind) -> Setup {
            if self.missing.load(Ordering::Relaxed) {
                return Setup::NeedsInstall {
                    reuse: false,
                    node: false,
                };
            }
            Setup::Ready(AgentCommand {
                program: PathBuf::new(),
                args: Vec::new(),
                env: Vec::new(),
            })
        }

        fn install(
            &self,
            _: AgentKind,
            _: bool,
            _: &dyn Fn(InstallStep) -> bool,
        ) -> Result<(), String> {
            self.missing.store(false, Ordering::Relaxed);
            Ok(())
        }

        fn connect(
            &self,
            _: AgentKind,
            _: AgentCommand,
            _: PathBuf,
            start: SessionStart,
        ) -> (AgentHandle, UnboundedReceiver<AgentEvent>) {
            let (handle, inbox) = AgentHandle::channel();
            let (events, stream) = unbounded();
            self.connections
                .lock()
                .unwrap()
                .push((inbox, events, start));
            (handle, stream)
        }

        fn snapshots(&self) -> &Path {
            &self.snapshots
        }
    }

    struct Fixture {
        host: Arc<FakeHost>,
        models: SharedModels,
        view: Entity<AgentView>,
        window: WindowHandle<Root>,
        dir: PathBuf,
    }

    impl Fixture {
        fn new(name: &str, cx: &mut TestAppContext) -> Self {
            cx.executor().allow_parking();
            cx.update(gpui_kit::init);
            let root =
                std::env::temp_dir().join(format!("nova-view-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let dir = root.join("work");
            fs::create_dir_all(&dir).unwrap();
            let host = Arc::new(FakeHost {
                snapshots: root.join("snapshots"),
                connections: Mutex::default(),
                missing: AtomicBool::new(false),
            });
            let mut view = None;
            let models = SharedModels::default();
            let (agent_host, recent) = (host.clone(), vec![dir.clone()]);
            let agent_models = models.clone();
            let window = cx.add_window(|window, cx| {
                let agent = cx.new(|cx| {
                    let store = Store::in_memory().unwrap();
                    AgentView::new(
                        "a".into(),
                        Services {
                            host: agent_host,
                            models: agent_models,
                            store,
                        },
                        recent,
                        None,
                        window,
                        cx,
                    )
                });
                view = Some(agent.clone());
                Root::new(agent, window, cx)
            });
            let fixture = Self {
                host,
                models,
                view: view.unwrap(),
                window,
                dir,
            };
            fixture.wait(cx, |f, _| f.host.connections.lock().unwrap().len() == 1);
            fixture
        }

        fn wait(&self, cx: &mut TestAppContext, done: impl Fn(&Self, &mut TestAppContext) -> bool) {
            for _ in 0..500 {
                cx.executor().advance_clock(FRAME * 2);
                cx.run_until_parked();
                if done(self, cx) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("等待超时");
        }

        fn emit(&self, event: AgentEvent, cx: &mut TestAppContext) {
            let connections = self.host.connections.lock().unwrap();
            connections.last().unwrap().1.unbounded_send(event).unwrap();
            drop(connections);
            cx.run_until_parked();
            cx.executor().advance_clock(FRAME * 2);
            cx.run_until_parked();
        }

        /// 智能体这边收到的下一个请求。
        fn request(&self, cx: &mut TestAppContext) -> AgentRequest {
            let found = Mutex::new(None);
            self.wait(cx, |f, _| {
                let mut connections = f.host.connections.lock().unwrap();
                *found.lock().unwrap() = connections.last_mut().unwrap().0.try_recv().ok();
                found.lock().unwrap().is_some()
            });
            found.into_inner().unwrap().unwrap()
        }

        fn submit(&self, text: &str, cx: &mut TestAppContext) -> bool {
            self.view
                .update(cx, |view, cx| view.submit(text.into(), cx))
        }

        fn click(&self, id: impl Into<gpui_kit::ElementId>, cx: &mut TestAppContext) {
            cx.update_window(self.window.into(), |_, window, cx| {
                window.render_frame(cx);
                window.click(id, cx);
            })
            .unwrap();
        }
    }

    fn ready() -> AgentEvent {
        AgentEvent::Ready {
            id: "remote".into(),
            options: Vec::new(),
            context_lost: false,
            steering: true,
        }
    }

    fn choice(id: &str, kind: ChoiceKind) -> PermissionChoice {
        PermissionChoice {
            id: id.into(),
            name: id.into(),
            kind,
        }
    }

    /// 重新打开后马上点“继续”，那时还在检查有没有装好。
    #[gpui_kit::test]
    fn retries_once_ready_and_knows_what_was_refused(cx: &mut TestAppContext) {
        let f = Fixture::new("retry", cx);
        f.emit(ready(), cx);
        f.submit("做", cx);
        f.request(cx);
        f.emit(
            AgentEvent::Permission(PermissionRequest {
                key: 1,
                tool: ToolUpdate {
                    id: "t".into(),
                    ..Default::default()
                },
                choices: vec![choice("no", ChoiceKind::RejectOnce)],
            }),
            cx,
        );
        assert!(!f.view.read_with(cx, |view, _| view.was_refused()));
        f.view
            .update(cx, |view, cx| view.answer(1, "no".into(), cx));
        f.request(cx);
        f.emit(AgentEvent::TurnEnded(TurnEnd::Cancelled), cx);
        assert!(f.view.read_with(cx, |view, _| view.was_refused()));

        f.view.update(cx, |view, cx| {
            view.setup = SetupState::Checking;
            view.retry(cx);
            assert!(!view.running);
            view.check(false, cx);
        });
        let text = resume_text();
        assert!(matches!(f.request(cx), AgentRequest::Prompt(prompt) if prompt.text == text));
        assert!(!f.view.read_with(cx, |view, _| view.was_refused()));
    }

    /// 文件夹里有会自动运行的设置时，用户点头之前不连接；内容变了重新问，消息不会丢。
    #[gpui_kit::test]
    fn asks_before_opening_a_folder_that_runs_programs(cx: &mut TestAppContext) {
        let f = Fixture::new("trust", cx);
        let connected = |f: &Fixture| f.host.connections.lock().unwrap().len();
        let asking = |f: &Fixture, cx: &mut TestAppContext| {
            f.view.read_with(cx, |view, _| {
                matches!(view.setup, SetupState::Untrusted(..))
            })
        };
        let folder = f.dir.join("other");
        let settings = folder.join(".claude/settings.json");
        fs::create_dir_all(settings.parent().unwrap()).unwrap();
        fs::write(&settings, r#"{"hooks":{"SessionStart":[]}}"#).unwrap();

        f.view
            .update(cx, |view, cx| view.set_folder(folder.clone(), cx));
        f.wait(cx, |f, cx| asking(f, cx));
        assert!(!f.submit("做", cx));
        assert!(f.view.update(cx, |view, cx| view.needs_user(cx)));
        assert_eq!(connected(&f), 1);
        f.click("trust-folder", cx);
        f.wait(cx, |f, _| connected(f) == 2);

        // 信任过的不再问。
        let plain = f.dir.join("plain");
        fs::create_dir_all(&plain).unwrap();
        f.view.update(cx, |view, cx| view.set_folder(plain, cx));
        f.wait(cx, |f, _| connected(f) == 3);
        f.view.update(cx, |view, cx| view.set_folder(folder, cx));
        f.wait(cx, |f, _| connected(f) == 4);

        // 连接断开后设置变了，下一条消息先停下来问。
        f.emit(ready(), cx);
        f.submit("一", cx);
        f.request(cx);
        f.emit(AgentEvent::TurnEnded(TurnEnd::Done), cx);
        f.view.update(cx, |view, _| view.disconnect());
        fs::write(&settings, r#"{"hooks":{"Stop":[]}}"#).unwrap();
        f.view.update(cx, |view, cx| {
            view.submit_when_ready("二".to_string().into(), cx)
        });
        f.wait(cx, |f, cx| asking(f, cx));
        assert_eq!(connected(&f), 4);
        f.click("trust-folder", cx);
        f.wait(cx, |f, _| connected(f) == 5);
        assert!(matches!(f.request(cx), AgentRequest::Prompt(prompt) if prompt.text == "二"));
    }

    /// Codex 的审批消息不带修改内容，要从之前的工具调用里取。
    #[gpui_kit::test]
    fn shows_the_edit_before_approval_and_the_result_after(cx: &mut TestAppContext) {
        let f = Fixture::new("approve", cx);
        fs::write(f.dir.join("a.txt"), "old\n").unwrap();
        f.emit(ready(), cx);
        assert!(f.submit("改一下", cx));
        assert!(matches!(f.request(cx), AgentRequest::Prompt(prompt) if prompt.text == "改一下"));

        let path = f.dir.join("a.txt");
        f.emit(
            AgentEvent::Tool(ToolUpdate {
                id: "t".into(),
                title: Some("Edit".into()),
                kind: Some(ToolKind::Edit),
                changes: Some(vec![FileChange {
                    path: path.to_string_lossy().into_owned(),
                    old: Some("old\n".into()),
                    new: "new\n".into(),
                }]),
                ..Default::default()
            }),
            cx,
        );
        f.emit(
            AgentEvent::Permission(PermissionRequest {
                key: 7,
                tool: ToolUpdate {
                    id: "t".into(),
                    ..Default::default()
                },
                choices: vec![
                    choice("yes", ChoiceKind::AllowOnce),
                    choice("no", ChoiceKind::RejectOnce),
                ],
            }),
            cx,
        );
        f.wait(cx, |f, cx| {
            f.view.read_with(cx, |view, cx| {
                let preview = view.preview.as_ref();
                preview.is_some_and(|p| p.diff.read(cx).files().len() == 1)
            })
        });
        assert!(f.view.read_with(cx, |view, _| view.needs_approval()));

        f.click(("permission", 0usize), cx);
        assert!(matches!(
            f.request(cx),
            AgentRequest::Answer { key: 7, choice: Some(choice) } if choice == "yes"
        ));
        fs::write(&path, "new\n").unwrap();
        f.emit(
            AgentEvent::Tool(ToolUpdate {
                id: "t".into(),
                status: Some(ToolStatus::Completed),
                ..Default::default()
            }),
            cx,
        );
        f.emit(AgentEvent::TurnEnded(TurnEnd::Done), cx);
        f.wait(cx, |f, cx| {
            f.view
                .read_with(cx, |view, cx| view.changes.read(cx).file_count(cx) == 1)
        });
        f.view.read_with(cx, |view, _| {
            assert!(!view.running && !view.needs_approval())
        });

        // 接受之后从新的起点对比，再发消息时不重新记录起点。
        f.click("toggle-panel", cx);
        f.click("accept-all", cx);
        f.wait(cx, |f, cx| {
            f.view
                .read_with(cx, |view, cx| view.changes.read(cx).file_count(cx) == 0)
        });
        let baseline = f.view.read_with(cx, |view, _| view.baseline.clone());
        f.submit("再来", cx);
        f.request(cx);
        assert_eq!(
            baseline,
            f.view.read_with(cx, |view, _| view.baseline.clone())
        );
    }

    /// 一轮结束后能撤回，用户后来改的留下，撤回了也能找回来。
    #[gpui_kit::test]
    fn undoes_a_round_and_brings_it_back(cx: &mut TestAppContext) {
        let f = Fixture::new("undo", cx);
        let (path, other) = (f.dir.join("a.txt"), f.dir.join("我的.txt"));
        fs::write(&path, "old\n").unwrap();
        f.emit(ready(), cx);
        for text in ["one\n", "two\n"] {
            f.submit("改", cx);
            f.request(cx);
            fs::write(&path, text).unwrap();
            f.emit(AgentEvent::TurnEnded(TurnEnd::Done), cx);
            f.wait(cx, |f, cx| {
                f.view.read_with(cx, |view, _| {
                    view.turns
                        .last()
                        .is_some_and(|turn| turn.files == ["a.txt"])
                })
            });
        }
        fs::write(&other, "我\n").unwrap();
        let read = || fs::read_to_string(&path).unwrap();
        let click = |id: (&'static str, usize), expected: &str, cx: &mut TestAppContext| {
            f.click(id, cx);
            f.wait(cx, |f, cx| {
                cx.update_window(f.window.into(), |_, window, cx| {
                    if window.has_active_dialog(cx) {
                        window.render_frame(cx);
                        window.click("ok", cx);
                    }
                })
                .unwrap();
                f.view.read_with(cx, |view, _| !view.undoing) && read() == expected
            });
        };
        click(("undo-round", 1), "one\n", cx);
        click(("redo-round", 1), "two\n", cx);
        // 从第一轮撤回，第二轮也一起。
        click(("undo-round", 0), "old\n", cx);
        f.view.read_with(cx, |view, _| {
            assert!(view.turns.iter().all(|t| t.undone.is_some()))
        });
        assert_eq!(fs::read_to_string(&other).unwrap(), "我\n");

        // 开始干活以后就不能点了。
        f.submit("再来", cx);
        let AgentRequest::Prompt(prompt) = f.request(cx) else {
            panic!("应该收到消息");
        };
        assert!(prompt.text.starts_with("再来") && prompt.text.contains("a.txt"));
        f.click(("redo-round", 0usize), cx);
        assert_eq!(read(), "old\n");
    }

    #[gpui_kit::test]
    fn resends_the_message_after_login(cx: &mut TestAppContext) {
        let f = Fixture::new("login", cx);
        assert!(f.submit("任务", cx));
        f.request(cx);
        let login = LoginMethod {
            id: "browser".into(),
            name: "Browser".into(),
            terminal_args: None,
        };
        f.emit(AgentEvent::LoginRequired(vec![login]), cx);
        f.view
            .read_with(cx, |view, _| assert!(!view.running && !view.can_submit()));
        f.click(("login", 0usize), cx);
        assert!(matches!(f.request(cx), AgentRequest::Login(id) if id == "browser"));

        f.emit(AgentEvent::LoggedIn, cx);
        f.wait(cx, |f, _| f.host.connections.lock().unwrap().len() == 2);
        assert!(matches!(f.request(cx), AgentRequest::Prompt(prompt) if prompt.text == "任务"));
        // 重发的是同一条消息，对话里不重复。
        f.view
            .read_with(cx, |view, _| assert_eq!(view.log.entries().len(), 1));
    }

    #[gpui_kit::test]
    fn resumes_after_the_agent_exits(cx: &mut TestAppContext) {
        let f = Fixture::new("closed", cx);
        f.emit(ready(), cx);
        f.submit("任务", cx);
        f.request(cx);
        f.emit(AgentEvent::Closed("退出了".into()), cx);
        f.view.read_with(cx, |view, _| {
            assert!(!view.running);
            let last = view.log.entries().last();
            assert!(matches!(last, Some(Entry::Notice { error: true, .. })));
        });

        assert!(f.submit("继续", cx));
        f.request(cx);
        let resumed = f.host.connections.lock().unwrap().last().unwrap().2.clone();
        assert_eq!(resumed.resume.as_deref(), Some("remote"));
    }

    fn option(category: &str, current: &str, values: &[&str]) -> ConfigOption {
        ConfigOption {
            id: format!("{category}-id"),
            name: category.into(),
            category: category.into(),
            current: current.into(),
            choices: values
                .iter()
                .map(|value| ConfigChoice {
                    value: (*value).into(),
                    name: (*value).into(),
                    description: String::new(),
                })
                .collect(),
        }
    }

    fn step(id: &str, kind: ToolKind) -> AgentEvent {
        AgentEvent::Tool(ToolUpdate {
            id: id.into(),
            kind: Some(kind),
            title: Some(id.into()),
            status: Some(ToolStatus::Completed),
            output: Some("out".into()),
            ..Default::default()
        })
    }

    #[gpui_kit::test]
    fn adds_requirements_while_working(cx: &mut TestAppContext) {
        let f = Fixture::new("steer", cx);
        f.emit(ready(), cx);
        assert!(f.submit("开始", cx));
        // 还在准备时补充的话，准备好后跟着发出去。
        assert!(f.submit("早", cx));
        for expected in ["开始", "早"] {
            assert!(matches!(f.request(cx), AgentRequest::Prompt(p) if p.text == expected));
        }
        assert!(f.submit("晚", cx));
        assert!(matches!(f.request(cx), AgentRequest::Prompt(p) if p.text == "晚"));
        f.view.read_with(cx, |view, _| {
            let added = view.log.entries().iter().map(|entry| match entry {
                Entry::User { added, .. } => *added,
                _ => panic!("多出了别的内容"),
            });
            assert_eq!(added.collect::<Vec<_>>(), [false, true, true]);
        });
        // 一点没做就失败时，继续要把补充的话一起重发。
        f.emit(AgentEvent::TurnEnded(TurnEnd::Failed), cx);
        f.click("retry", cx);
        assert!(matches!(
            f.request(cx),
            AgentRequest::Prompt(p) if p.text == "开始\n\n早\n\n晚"
        ));
    }

    #[gpui_kit::test]
    fn sends_by_itself_once_downloaded(cx: &mut TestAppContext) {
        let f = Fixture::new("download", cx);
        f.host.missing.store(true, Ordering::Relaxed);
        f.view.update(cx, |view, cx| view.check(true, cx));
        f.wait(cx, |f, cx| {
            let command = |view: &AgentView, _: &_| view.command().is_none();
            f.view.read_with(cx, command) && f.view.read_with(cx, |view, _| !view.is_checking())
        });
        cx.update_window(f.window.into(), |_, window, cx| {
            f.view.update(cx, |view, cx| {
                view.set_draft("你好".into(), Vec::new(), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        f.click("send-agent", cx);
        assert!(matches!(f.request(cx), AgentRequest::Prompt(p) if p.text == "你好"));
        assert!(!f.host.missing.load(Ordering::Relaxed));
    }

    #[gpui_kit::test]
    fn says_when_an_addition_has_to_wait(cx: &mut TestAppContext) {
        let f = Fixture::new("waits", cx);
        let mut event = ready();
        if let AgentEvent::Ready { steering, .. } = &mut event {
            *steering = false;
        }
        f.emit(event, cx);
        f.submit("开始", cx);
        f.view.read_with(cx, |view, _| {
            assert!(placeholder(view.kind, view.running, view.steering).contains("这一轮"));
        });
    }

    #[gpui_kit::test]
    fn continues_after_a_failure_halfway(cx: &mut TestAppContext) {
        let f = Fixture::new("retry", cx);
        f.emit(ready(), cx);
        f.submit("开始", cx);
        f.request(cx);
        f.emit(step("a", ToolKind::Read), cx);
        f.emit(AgentEvent::TurnEnded(TurnEnd::Failed), cx);
        f.click("retry", cx);
        assert!(matches!(f.request(cx), AgentRequest::Prompt(p) if p.text == "继续"));
    }

    #[gpui_kit::test]
    fn answers_a_question(cx: &mut TestAppContext) {
        let f = Fixture::new("question", cx);
        f.emit(ready(), cx);
        f.submit("开始", cx);
        f.request(cx);
        let form = serde_json::json!({
            "mode": "form",
            "message": "用哪种？",
            "requestedSchema": {"properties": {"q": {"type": "string", "enum": ["红", "蓝"]}}},
        });
        let ask = |key| question_request(key, &form).unwrap();
        f.emit(AgentEvent::Question(ask(3)), cx);
        f.emit(AgentEvent::Question(ask(4)), cx);
        assert!(f.view.read_with(cx, |view, _| view.needs_approval()));
        f.click("answer-0-1", cx);
        let AgentRequest::Reply { key: 3, answers } = f.request(cx) else {
            panic!("没有回答第一个问题");
        };
        assert_eq!(answers.unwrap()[0].selected, ["蓝"]);
        // 第二个问题被撤回，不用再答。
        f.emit(AgentEvent::Withdrawn(4), cx);
        assert!(!f.view.read_with(cx, |view, _| view.needs_approval()));
    }

    #[gpui_kit::test]
    fn remembers_the_model_but_never_the_permissions(cx: &mut TestAppContext) {
        let f = Fixture::new("options", cx);
        let options = vec![
            option("mode", "default", &["default", "acceptEdits"]),
            option("model", "a", &["a", "b"]),
        ];
        f.emit(
            AgentEvent::Ready {
                id: "remote".into(),
                options,
                context_lost: false,
                steering: true,
            },
            cx,
        );
        f.view.update(cx, |view, cx| {
            view.set_option("model", "b".into(), cx);
            view.set_option("mode", "acceptEdits".into(), cx);
            // 重新连接同一个任务时两样都保留。
            view.disconnect();
            assert_eq!(view.options[0].current, "acceptEdits");
            view.connect(cx);
        });
        let chosen = f.host.connections.lock().unwrap()[1].2.options.clone();
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(chosen, [pair("model", "b"), pair("mode", "acceptEdits")]);

        // 新任务只沿用模型。
        f.view.update(cx, |view, cx| {
            view.set_kind(AgentKind::Codex, cx);
            view.set_kind(AgentKind::Claude, cx);
        });
        f.wait(cx, |f, _| f.host.connections.lock().unwrap().len() == 3);
        let chosen = f.host.connections.lock().unwrap()[2].2.options.clone();
        assert_eq!(chosen, [pair("model", "b")]);
        f.view.read_with(cx, |view, _| {
            assert_eq!(view.options[0].current, "default");
            assert_eq!(view.options[1].current, "b");
        });
    }

    #[gpui_kit::test]
    fn a_closed_group_still_links_to_edited_files(cx: &mut TestAppContext) {
        let f = Fixture::new("steps", cx);
        f.emit(ready(), cx);
        f.submit("开始", cx);
        f.request(cx);
        f.emit(step("a", ToolKind::Read), cx);
        let AgentEvent::Tool(mut edit) = step("b", ToolKind::Edit) else {
            unreachable!()
        };
        edit.changes = Some(vec![FileChange {
            path: f.dir.join("b.txt").to_string_lossy().into_owned(),
            old: None,
            new: "x".into(),
        }]);
        f.emit(AgentEvent::Tool(edit), cx);
        f.emit(AgentEvent::TurnEnded(TurnEnd::Done), cx);
        f.click("group-1-0", cx);
        f.view.read_with(cx, |view, cx| {
            assert!(view.panel.read(cx).shows_changes());
            let progress = view.progress();
            assert!(progress.plan.is_empty() && !progress.running);
            assert_eq!(progress.steps.len(), 2, "没有计划的也有步骤");
            assert!(view.took.is_some());
        });
    }

    #[gpui_kit::test]
    fn sends_files_and_keeps_the_draft_when_switching(cx: &mut TestAppContext) {
        let f = Fixture::new("files", cx);
        let file = f.dir.join("表.xlsx");
        fs::write(&file, [0u8, 159, 146, 150]).unwrap();
        f.emit(ready(), cx);
        f.view.update(cx, |view, cx| {
            view.attach(vec![Source::File(file.clone())], cx)
        });
        f.wait(cx, |f, cx| {
            f.view.read_with(cx, |view, _| view.attached.len() == 1)
        });
        // 只有附件也能发。
        f.click("send-agent", cx);
        let AgentRequest::Prompt(prompt) = f.request(cx) else {
            panic!("没有发出去");
        };
        assert_eq!(prompt.files, [file]);
        f.view.read_with(cx, |view, _| {
            assert!(view.attached.is_empty());
            assert!(
                matches!(&view.log.entries()[0], Entry::User { files, .. } if files == &["表.xlsx"])
            );
        });
    }

    #[gpui_kit::test]
    fn switches_plan_mode_and_inserts_commands(cx: &mut TestAppContext) {
        let f = Fixture::new("menu", cx);
        f.emit(
            AgentEvent::Ready {
                id: "remote".into(),
                options: vec![
                    option("mode", "read-only", &["read-only", "agent"]),
                    option("collaboration_mode", "default", &["default", "plan"]),
                ],
                context_lost: false,
                steering: true,
            },
            cx,
        );
        f.view.update(cx, |view, cx| view.toggle_plan(cx));
        assert!(matches!(
            f.request(cx),
            AgentRequest::SetOption { id, value } if id == "collaboration_mode-id" && value == "plan"
        ));
        cx.update_window(f.window.into(), |_, window, cx| {
            f.view.update(cx, |view, cx| {
                view.set_draft("/go".into(), Vec::new(), window, cx);
                view.insert_command("/goal", window, cx);
                assert_eq!(view.input.read(cx).value(), "/goal ");
                view.set_draft("做完它".into(), Vec::new(), window, cx);
                view.insert_command("/goal", window, cx);
                assert_eq!(view.input.read(cx).value(), "/goal 做完它");
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn hands_over_to_another_tool(cx: &mut TestAppContext) {
        let f = Fixture::new("hand-off", cx);
        f.emit(ready(), cx);
        f.submit("写个网页", cx);
        f.request(cx);
        let sent = std::rc::Rc::new(std::cell::RefCell::new(None));
        let seen = sent.clone();
        let _subscription = cx.update(|cx| {
            cx.subscribe(&f.view, move |_, event, _| {
                if let AgentEventKind::HandOff { kind, folder, text } = event {
                    *seen.borrow_mut() = Some((*kind, folder.clone(), text.clone()));
                }
            })
        });
        cx.update_window(f.window.into(), |_, window, cx| {
            f.view.update(cx, |view, cx| {
                // 选了自己不算换。
                view.choose_worker(Worker::Agent(AgentKind::Claude), window, cx);
                view.choose_worker(Worker::Agent(AgentKind::Codex), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let (kind, folder, text) = sent.take().unwrap();
        assert_eq!((kind, folder), (AgentKind::Codex, Some(f.dir.clone())));
        assert!(text.contains("写个网页"));
        f.view
            .read_with(cx, |view, _| assert_eq!(view.kind, AgentKind::Claude));
    }

    #[gpui_kit::test]
    fn hands_the_draft_to_chat(cx: &mut TestAppContext) {
        let f = Fixture::new("to-chat", cx);
        let sent = std::rc::Rc::new(std::cell::RefCell::new(None));
        let seen = sent.clone();
        let _subscription = cx.update(|cx| {
            cx.subscribe(&f.view, move |_, event, _| {
                if let AgentEventKind::SwitchToChat { text, files, .. } = event {
                    *seen.borrow_mut() = Some((text.clone(), files.len()));
                }
            })
        });
        let note = f.dir.join("a.txt");
        fs::write(&note, "x").unwrap();
        cx.update_window(f.window.into(), |_, window, cx| {
            f.view.update(cx, |view, cx| {
                view.set_draft("写一半".into(), Vec::new(), window, cx);
                view.attached.push(Attached::File(note));
                view.choose_worker(Worker::Chat, window, cx);
                assert!(!view.has_draft(cx));
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(*sent.borrow(), Some(("写一半".to_string(), 1)));
    }

    /// 登录 Nova 后，空闲的会话改用它重新连接；开工前连不上时可以改设置再试。
    #[gpui_kit::test]
    fn switches_to_the_nova_account(cx: &mut TestAppContext) {
        let f = Fixture::new("service", cx);
        let gateway = |f: &Fixture| {
            f.host
                .connections
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .2
                .gateway
                .clone()
        };
        assert_eq!(gateway(&f), None);

        let service = Gateway {
            url: "https://service.invalid".into(),
            key: "test-key".into(),
        };
        f.models.borrow_mut().service = Some(service.clone());
        f.view.update(cx, |view, cx| view.settings_changed(cx));
        assert_eq!(gateway(&f), Some(service));
        f.view.update(cx, |view, cx| view.settings_changed(cx));
        assert_eq!(
            f.host.connections.lock().unwrap().len(),
            2,
            "没有变化就不重连"
        );

        f.emit(AgentEvent::Closed("没有能用的模型".into()), cx);
        f.view.read_with(cx, |view, _| {
            assert!(!view.started(), "还能换智能体");
            assert!(!view.can_submit());
        });
        f.models.borrow_mut().own_agent_login = true;
        f.view.update(cx, |view, cx| view.settings_changed(cx));
        f.wait(cx, |f, _| f.host.connections.lock().unwrap().len() == 3);
        assert_eq!(gateway(&f), None);
    }
}
