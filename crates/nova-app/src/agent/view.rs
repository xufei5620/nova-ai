use std::{
    collections::{BTreeSet, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use futures_channel::mpsc::UnboundedReceiver;
use futures_util::{FutureExt as _, StreamExt as _};
use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
        WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        clipboard::Clipboard,
        diff::{Diff, DiffFile, DiffState},
        input::{InputEvent, Textarea, TextareaState},
        menu::{DropdownMenu as _, PopupMenuItem},
        message_scroller::{MessageScroller, MessageScrollerState},
        resizable::{h_resizable, resizable_panel},
        spinner::Spinner,
        text::{TextView, TextViewState},
    },
    prelude::*,
    *,
};
use nova_agents::{
    AgentCommand, AgentEvent, AgentHandle, AgentKind, ChoiceKind, ConfigOption, Entry, Gateway,
    LoginMethod, PermissionRequest, PlanStepStatus, Setup, Snapshot, SnapshotError, ToolCall,
    ToolKind, ToolStatus, Transcript, TurnEnd, file_patch, open_login, preview_change,
    relative_path,
};
use nova_core::tr;
use nova_store::{AgentRecord, SessionSummary, Store};

use crate::model::SharedModels;

use super::{
    AgentHost,
    changes::{ChangesEvent, ChangesView},
    labels::{brand_icon, choice_label, is_unrestricted, option_label, tool_icon},
};

/// 两次界面刷新的最小间隔。期间到达的事件合并成一次更新。
const FRAME: Duration = Duration::from_millis(16);
/// 工作期间写盘的最小间隔。一轮结束时总会再写一次。
const SAVE_INTERVAL: Duration = Duration::from_secs(1);
/// 闲置这么久就结束智能体进程，下次发消息时再恢复。
const IDLE_LIMIT: Duration = Duration::from_secs(15 * 60);
const TITLE_CHARS: usize = 30;
/// 工具输出在界面里最多显示的行数。
const OUTPUT_LINES: usize = 200;
/// 窗口比这窄时，改动和对话不并排，只显示其中一个。
const SIDE_BY_SIDE: Pixels = px(1000.);
const NODE_URL: &str = "https://nodejs.org/";
const GIT_URL: &str = "https://git-scm.com/downloads/win";

fn placeholder() -> &'static str {
    tr(
        "描述任务，Enter 发送，Shift+Enter 换行",
        "Describe a task. Enter sends, Shift+Enter adds a line",
    )
}

pub enum AgentEventKind {
    /// 用户发出了一条消息。第一条消息决定标题。
    Sent(SessionSummary),
    /// 会话的设置有变化。
    Record(AgentRecord),
    /// 开始或不再等待审批。
    Approval,
    SaveFailed(String),
}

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
    Installing,
    Failed(String),
}

struct Preview {
    key: u64,
    diff: Entity<DiffState>,
}

pub struct AgentView {
    id: String,
    store: Store,
    host: Arc<dyn AgentHost>,
    models: SharedModels,
    /// 当前连接用的服务。设置改了以后要重新连接。
    gateway: Option<Gateway>,
    kind: AgentKind,
    cwd: Option<PathBuf>,
    recent: Vec<PathBuf>,
    remote: Option<String>,
    baseline: Option<String>,
    setup: SetupState,
    log: Transcript,
    /// 与对话里的文字段落对应，滚动到时才创建。
    rendered: Vec<Option<Entity<TextViewState>>>,
    expanded: HashSet<usize>,
    unsaved: BTreeSet<usize>,
    last_saved: Instant,
    agent: Option<AgentHandle>,
    events: Option<Task<()>>,
    options: Vec<ConfigOption>,
    running: bool,
    /// 这一轮的消息已经交给智能体。之前点停止只需作废本地的准备工作。
    prompted: bool,
    /// 发送前的准备工作，丢弃即取消。
    prepare: Option<Task<()>>,
    idle: Option<Task<()>>,
    /// 最近一条消息，登录之后自动重发。
    last_prompt: Option<String>,
    login: Option<Vec<LoginMethod>>,
    permissions: VecDeque<PermissionRequest>,
    preview: Option<Preview>,
    changes: Entity<ChangesView>,
    changes_error: Option<SnapshotError>,
    show_changes: bool,
    input: Entity<TextareaState>,
    scroller: Entity<MessageScrollerState>,
    _subscriptions: [Subscription; 2],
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
                .placeholder(placeholder())
        });
        let changes = cx.new(ChangesView::new);
        let subscriptions = [
            cx.subscribe_in(&input, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                    this.send(window, cx);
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
        let Services {
            host,
            models,
            store,
        } = services;
        let mut this = Self {
            id,
            store,
            host,
            models,
            gateway: None,
            kind,
            cwd,
            recent,
            remote,
            baseline,
            setup: SetupState::Checking,
            log: Transcript::with_entries(entries),
            rendered: vec![None; count],
            expanded: HashSet::new(),
            unsaved: BTreeSet::new(),
            last_saved: Instant::now(),
            agent: None,
            events: None,
            options: Vec::new(),
            running: false,
            prompted: false,
            prepare: None,
            idle: None,
            last_prompt: None,
            login: None,
            permissions: VecDeque::new(),
            preview: None,
            changes,
            changes_error: None,
            show_changes: false,
            input,
            scroller: cx.new(|cx| {
                let mut state = MessageScrollerState::new(count, cx);
                state.scroll_to_end(cx);
                state
            }),
            _subscriptions: subscriptions,
        };
        this.check(fresh, cx);
        this.track_changes(cx);
        this
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    pub fn language_changed(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            input.set_placeholder(placeholder(), window, cx)
        });
        self.changes.update(cx, |_, cx| cx.notify());
        let count = self.log.entries().len();
        self.scroller
            .update(cx, |scroller, cx| scroller.remeasure_items(0..count, cx));
    }

    pub fn needs_approval(&self) -> bool {
        !self.permissions.is_empty()
    }

    pub fn has_draft(&self, cx: &App) -> bool {
        !self.input.read(cx).value().trim().is_empty() || self.changes.read(cx).has_comments()
    }

    /// 正在执行，或者在等用户审批。
    pub fn is_running(&self) -> bool {
        self.running
    }

    #[cfg(test)]
    pub fn entry_count(&self) -> usize {
        self.log.entries().len()
    }

    /// 会话被删除：结束智能体，并清掉记录的文件内容。
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.disconnect();
        self.prepare = None;
        self.running = false;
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
        cx.spawn(async move |this, cx| {
            let setup = cx.background_spawn(async move { host.check(kind) }).await;
            let _ = this.update(cx, |this, cx| {
                // 检查期间用户可能换了智能体，那次检查的结果另有一份。
                if this.kind != kind {
                    return;
                }
                this.setup = SetupState::Done(setup);
                if connect {
                    this.connect(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn install(&mut self, reuse: bool, cx: &mut Context<Self>) {
        self.setup = SetupState::Installing;
        let (host, kind) = (self.host.clone(), self.kind);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { host.install(kind, reuse) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.kind != kind {
                    return;
                }
                match result {
                    Ok(()) => this.check(true, cx),
                    Err(error) => this.setup = SetupState::Failed(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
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
        if let Some(text) = self.last_prompt.clone() {
            self.start_turn(text, cx);
        }
        cx.notify();
    }

    // ---- 连接 ----

    fn select(&mut self, kind: AgentKind, cx: &mut Context<Self>) {
        if self.kind == kind || self.started() {
            return;
        }
        self.disconnect();
        self.kind = kind;
        self.check(true, cx);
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
        self.cwd = Some(path);
        self.connect(cx);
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
        self.options.clear();
        self.permissions.clear();
        self.preview = None;
        // 还没发过消息的会话不用接着用；换了智能体或文件夹后，旧编号也不适用。
        if !self.started() {
            self.remote = None;
        }
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let (Some(command), Some(cwd)) = (self.command().cloned(), self.cwd.clone()) else {
            return;
        };
        if self.agent.is_some() {
            return;
        }
        self.gateway = self.models.borrow().agent_gateway();
        let (agent, events) = self.host.connect(
            self.kind,
            command,
            cwd,
            self.remote.clone(),
            self.gateway.clone(),
        );
        self.agent = Some(agent);
        self.events = Some(self.listen(events, cx));
    }

    /// 设置里的服务或密钥变了：空闲的会话马上换过去，正在执行的等下一条消息再换。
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
        if self.agent.is_some() && self.gateway != self.models.borrow().agent_gateway() {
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

    // ---- 一轮对话 ----

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_string();
        if self.submit(text, cx) {
            self.input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    fn can_submit(&self) -> bool {
        !self.running && self.cwd.is_some() && self.command().is_some() && self.login.is_none()
    }

    pub fn submit(&mut self, text: String, cx: &mut Context<Self>) -> bool {
        if text.is_empty() || !self.can_submit() || crate::update::blocked(cx) {
            return false;
        }
        let first = !self.started();
        let line = text.lines().next().unwrap_or_default();
        let summary = SessionSummary {
            id: self.id.clone(),
            title: line.chars().take(TITLE_CHARS).collect(),
        };
        if first {
            drop(self.store.create_session(summary.clone()));
            self.save_record(cx);
        }
        self.push(Entry::User { text: text.clone() }, cx);
        self.save(cx);
        self.scroller
            .update(cx, |scroller, cx| scroller.scroll_to_end(cx));
        cx.emit(AgentEventKind::Sent(summary));
        self.start_turn(text, cx);
        true
    }

    fn start_turn(&mut self, text: String, cx: &mut Context<Self>) {
        self.set_running(true, cx);
        self.prompted = false;
        self.idle = None;
        self.last_prompt = Some(text.clone());
        self.drop_stale_connection();
        self.connect(cx);
        // 智能体动手之前先记下文件夹的内容，审阅时才有对比的起点。
        let snapshot = self
            .baseline
            .is_none()
            .then(|| self.snapshot())
            .flatten()
            .map(|snapshot| cx.background_spawn(async move { snapshot.take() }));
        self.prepare = Some(cx.spawn(async move |this, cx| {
            let taken = match snapshot {
                Some(task) => Some(task.await),
                None => None,
            };
            let _ = this.update(cx, |this, cx| {
                match taken {
                    Some(Ok(tree)) => {
                        this.changes_error = None;
                        this.baseline = Some(tree);
                        this.save_record(cx);
                        this.track_changes(cx);
                    }
                    Some(Err(error)) => this.changes_error = Some(error),
                    None => {}
                }
                match &this.agent {
                    Some(agent) => {
                        agent.prompt(text);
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
        self.running = running;
        self.changes
            .update(cx, |changes, cx| changes.set_busy(running, cx));
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if !self.running {
            return;
        }
        if let (true, Some(agent)) = (self.prompted, &self.agent) {
            agent.cancel();
            self.clear_permissions(cx);
            cx.notify();
        } else {
            self.finish_turn(TurnEnd::Cancelled, cx);
        }
    }

    fn apply(&mut self, batch: Vec<AgentEvent>, cx: &mut Context<Self>) {
        for event in batch {
            self.apply_one(event, cx);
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
            } => {
                self.options = options;
                self.login = None;
                if self.remote.as_ref() != Some(&id) {
                    self.remote = Some(id);
                    // 还没发消息的会话不留记录。
                    if self.started() {
                        self.save_record(cx);
                    }
                }
                if context_lost {
                    let text = tr(
                        "没能恢复之前的会话。智能体不记得上面的内容，需要的话请重新说明。",
                        "The earlier session could not be resumed. The agent does not remember the conversation above.",
                    );
                    self.notice(text.into(), false, cx);
                }
            }
            AgentEvent::LoginRequired(methods) => {
                self.login = Some(methods);
                self.prepare = None;
                self.set_running(false, cx);
            }
            AgentEvent::LoggedIn => self.logged_in(cx),
            AgentEvent::Options(options) => self.options = options,
            AgentEvent::Permission(request) => {
                if let Some(index) = self.log.apply(AgentEvent::Permission(request.clone())) {
                    self.changed(index, cx);
                }
                self.permissions.push_back(request);
                self.load_preview(cx);
                cx.emit(AgentEventKind::Approval);
            }
            AgentEvent::TurnEnded(end) => self.finish_turn(end, cx),
            AgentEvent::Error(error) => self.notice(error, true, cx),
            AgentEvent::Closed(reason) => {
                self.disconnect();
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
        // 等着登录时还要重发。
        if self.login.is_none() {
            self.last_prompt = None;
        }
        self.set_running(false, cx);
        self.clear_permissions(cx);
        for index in self.log.end_turn(end) {
            self.changed(index, cx);
        }
        let note = match end {
            TurnEnd::Done | TurnEnd::Failed => None,
            TurnEnd::Cancelled => Some(tr("已停止", "Stopped")),
            TurnEnd::Refused => Some(tr(
                "智能体拒绝了这个请求",
                "The agent declined this request",
            )),
            TurnEnd::Limit => Some(tr(
                "达到单次长度或步数上限，可以让它继续",
                "Stopped at a length or step limit. You can ask it to continue",
            )),
        };
        if let Some(note) = note {
            self.notice(note.into(), false, cx);
        }
        self.save(cx);
        self.refresh_changes(cx);
        self.idle = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(IDLE_LIMIT).await;
            let _ = this.update(cx, |this, cx| {
                this.disconnect();
                cx.notify();
            });
        }));
        cx.notify();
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
        let (shown, count) = (self.rendered.len(), self.log.entries().len());
        if count > shown {
            self.rendered.resize(count, None);
            self.scroller
                .update(cx, |scroller, cx| scroller.append(count - shown, cx));
        }
        if let (Some(state), Entry::Text { text }) =
            (&self.rendered[index], &self.log.entries()[index])
        {
            state.update(cx, |state, cx| state.set_text(text, cx));
        }
        self.remeasure(index, cx);
    }

    fn remeasure(&self, index: usize, cx: &mut Context<Self>) {
        self.scroller.update(cx, |scroller, cx| {
            scroller.remeasure_items(index..index + 1, cx);
        });
    }

    // ---- 保存 ----

    fn save(&mut self, cx: &mut Context<Self>) {
        self.last_saved = Instant::now();
        // 还没有发过消息时，会话本身也没有保存。
        if !matches!(self.log.entries().first(), Some(Entry::User { .. })) {
            return;
        }
        let writes: Vec<_> = std::mem::take(&mut self.unsaved)
            .into_iter()
            .filter_map(|index| {
                let entry = &self.log.entries()[index];
                let text = match entry {
                    Entry::User { text } | Entry::Text { text } => text.clone(),
                    _ => String::new(),
                };
                let data = serde_json::to_string(entry).ok()?;
                Some(self.store.save_agent_entry(&self.id, index, text, data))
            })
            .collect();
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

    fn track_changes(&mut self, cx: &mut Context<Self>) {
        let (Some(snapshot), Some(baseline)) = (self.snapshot(), self.baseline.clone()) else {
            return;
        };
        self.changes.update(cx, |changes, cx| {
            changes.track(Arc::new(snapshot), baseline, cx)
        });
    }

    fn refresh_changes(&mut self, cx: &mut Context<Self>) {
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
            ChangesEvent::Close => self.show_changes = false,
        }
        cx.notify();
    }

    // ---- 审批 ----

    /// 审批里的文件修改先补成整份文件的对比，再显示。
    fn load_preview(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.permissions.front() else {
            self.preview = None;
            return;
        };
        let key = request.key;
        if self.preview.as_ref().is_some_and(|p| p.key == key) {
            return;
        }
        self.preview = None;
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
            let files = cx
                .background_spawn(async move {
                    changes
                        .iter()
                        .filter_map(|change| file_patch(&preview_change(change), &cwd))
                        .filter_map(|patch| DiffFile::parse(&patch).ok())
                        .flatten()
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.permissions.front().is_some_and(|r| r.key == key) {
                    let diff = cx.new(|cx| DiffState::new(files, cx));
                    this.preview = Some(Preview { key, diff });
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
        self.permissions.pop_front();
        if let Some(agent) = &self.agent {
            agent.answer(key, Some(choice));
        }
        self.load_preview(cx);
        cx.emit(AgentEventKind::Approval);
        cx.notify();
    }

    fn clear_permissions(&mut self, cx: &mut Context<Self>) {
        if !self.permissions.is_empty() {
            self.permissions.clear();
            cx.emit(AgentEventKind::Approval);
        }
        self.preview = None;
    }

    fn set_option(&mut self, option: String, value: String, cx: &mut Context<Self>) {
        if let Some(agent) = &self.agent {
            agent.set_option(option, value);
        }
        cx.notify();
    }

    fn confirm_unrestricted(
        this: &WeakEntity<Self>,
        option: String,
        value: String,
        window: &mut Window,
        cx: &mut App,
    ) {
        let this = this.clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (this, option, value) = (this.clone(), option.clone(), value.clone());
            alert
                .title(tr("完全放行？", "Give full access?"))
                .description(tr(
                    "智能体可以不经询问修改和删除电脑上的任何文件、运行任何命令、访问网络。只对当前这次连接有效。",
                    "The agent can change or delete any file on this computer, run any command and use the network without asking. This lasts only for the current connection.",
                ))
                .show_cancel(true)
                .cancel_text(tr("取消", "Cancel"))
                .ok_text(tr("完全放行", "Give full access"))
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.set_option(option.clone(), value.clone(), cx)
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
        let options: Vec<_> = self
            .options
            .iter()
            .filter(|o| matches!(o.category.as_str(), "mode" | "model" | "thought_level"))
            .enumerate()
            .map(|(index, option)| {
                let current = option
                    .choices
                    .iter()
                    .find(|choice| choice.value == option.current)
                    .map_or_else(|| option.current.clone(), |c| choice_label(option, c));
                let (this, option) = (cx.weak_entity(), option.clone());
                let risky = option.category == "mode" && is_unrestricted(&option.current);
                Button::new(("option", index))
                    .ghost()
                    .small()
                    .label(format!("{}: {current}", option_label(&option)))
                    .when(risky, |button| button.danger())
                    .dropdown_caret(true)
                    .dropdown_menu(move |menu, _, _| {
                        option.choices.iter().fold(menu, |menu, choice| {
                            let (this, id, value) =
                                (this.clone(), option.id.clone(), choice.value.clone());
                            let confirm = option.category == "mode" && is_unrestricted(&value);
                            menu.item(
                                PopupMenuItem::new(choice_label(&option, choice))
                                    .checked(choice.value == option.current)
                                    .on_click(move |_, window, cx| {
                                        let (id, value) = (id.clone(), value.clone());
                                        if confirm {
                                            Self::confirm_unrestricted(
                                                &this, id, value, window, cx,
                                            );
                                            return;
                                        }
                                        let _ = this
                                            .update(cx, |this, cx| this.set_option(id, value, cx));
                                    }),
                            )
                        })
                    })
            })
            .collect();
        let count = self.changes.read(cx).file_count(cx);
        let title = self.cwd.as_deref().map(Self::folder_name);
        div()
            .px_3()
            .py_2()
            .flex()
            .flex_wrap()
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
                    .child(self.kind.label())
                    .children(
                        title.map(|title| {
                            div().text_color(cx.theme().muted_foreground).child(title)
                        }),
                    ),
            )
            .children(options)
            .child(div().flex_1())
            .child(
                Button::new("toggle-changes")
                    .ghost()
                    .small()
                    .label(format!("{} ({count})", tr("改动", "Changes")))
                    .selected(self.show_changes)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_changes = !this.show_changes;
                        if this.show_changes {
                            this.refresh_changes(cx);
                        }
                        cx.notify();
                    })),
            )
    }

    /// 发第一条消息之前：选智能体和文件夹。
    fn render_start(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let kinds = AgentKind::ALL.into_iter().enumerate().map(|(index, kind)| {
            Button::new(("agent", index))
                .icon(brand_icon(kind))
                .label(kind.label())
                .selected(self.kind == kind)
                .on_click(cx.listener(move |this, _, _, cx| this.select(kind, cx)))
        });
        let recent = self
            .recent
            .iter()
            .filter(|path| self.cwd.as_ref() != Some(*path))
            .take(5)
            .enumerate()
            .map(|(index, path)| {
                let target = path.clone();
                Button::new(("recent", index))
                    .ghost()
                    .small()
                    .icon(IconName::Folder)
                    .label(path.to_string_lossy().into_owned())
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.set_folder(target.clone(), cx)),
                    )
            })
            .collect::<Vec<_>>();
        let heading = |text: &'static str, cx: &App| {
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(text)
        };
        div()
            .id("agent-start")
            .size_full()
            .overflow_y_scroll()
            .child(
                div()
                    .w_full()
                    .max_w(px(760.))
                    .mx_auto()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(heading(tr("智能体", "Agent"), cx))
                    .child(div().flex().gap_2().children(kinds))
                    .child(heading(tr("工作文件夹", "Working folder"), cx))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .children(self.cwd.as_ref().map(|path| {
                                div().child(SharedString::from(path.to_string_lossy().into_owned()))
                            }))
                            .child(
                                Button::new("pick-folder")
                                    .icon(IconName::FolderOpen)
                                    .label(if self.cwd.is_some() {
                                        tr("更换", "Change")
                                    } else {
                                        tr("选择文件夹", "Choose a folder")
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| this.pick_folder(cx))),
                            ),
                    )
                    .when(!recent.is_empty(), |this| {
                        this.child(heading(tr("最近用过", "Recent"), cx))
                            .child(div().flex().flex_col().items_start().children(recent))
                    })
                    .child(heading(
                        tr(
                            "默认每次修改文件、运行命令前都会问你。智能体会以你的身份运行，请只选信任的文件夹。",
                            "By default it asks before every file change and command. The agent runs as you, so choose only folders you trust.",
                        ),
                        cx,
                    )),
            )
    }

    /// 不能直接使用时的说明和下一步。
    fn render_setup(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let recheck = |cx: &mut Context<Self>| {
            Button::new("recheck")
                .small()
                .label(tr("重新检查", "Check again"))
                .on_click(cx.listener(|this, _, _, cx| this.check(true, cx)))
        };
        let (text, actions): (String, Vec<AnyElement>) = match &self.setup {
            SetupState::Done(Setup::Ready(_)) => return None,
            SetupState::Checking => (
                tr("正在检查运行环境…", "Checking your setup…").into(),
                vec![Spinner::new().small().into_any_element()],
            ),
            SetupState::Installing => (
                tr(
                    "正在下载，可能需要几分钟…",
                    "Downloading. This can take a few minutes…",
                )
                .into(),
                vec![Spinner::new().small().into_any_element()],
            ),
            SetupState::Failed(error) => (error.clone(), vec![recheck(cx).into_any_element()]),
            SetupState::Done(Setup::NodeMissing | Setup::NodeTooOld(_)) => {
                let text = match &self.setup {
                    SetupState::Done(Setup::NodeTooOld(version)) => format!(
                        "{} {version}",
                        tr(
                            "需要 Node.js 22 或更新的版本，现在是",
                            "Node.js 22 or newer is required. Found"
                        )
                    ),
                    _ => tr(
                        "需要先安装 Node.js 22 或更新的版本。",
                        "Node.js 22 or newer must be installed first.",
                    )
                    .into(),
                };
                let open = Button::new("open-node")
                    .primary()
                    .small()
                    .label(tr("打开下载页", "Open the download page"))
                    .on_click(|_, _, cx| cx.open_url(NODE_URL));
                (
                    text,
                    vec![open.into_any_element(), recheck(cx).into_any_element()],
                )
            }
            SetupState::Done(Setup::NeedsInstall { reuse }) => {
                let reuse = *reuse;
                let size = match (reuse, self.kind) {
                    (true, AgentKind::Claude) => "90 MB",
                    (true, AgentKind::Codex) => "20 MB",
                    (false, _) => "500 MB",
                };
                let source = if reuse {
                    tr(
                        "会使用电脑上已有的命令行程序。",
                        " It uses the command-line program already on this computer.",
                    )
                } else {
                    tr(
                        "其中包含命令行程序。",
                        " This includes the command-line program.",
                    )
                };
                let text = format!(
                    "{} {} {}{size}{}{source}",
                    tr("第一次使用要从 npm 下载", "First use downloads the"),
                    self.kind.label(),
                    tr("的连接组件，约占 ", "connector from npm, about "),
                    tr("。", "."),
                );
                let install = Button::new("install-agent")
                    .primary()
                    .small()
                    .label(tr("下载", "Download"))
                    .on_click(cx.listener(move |this, _, _, cx| this.install(reuse, cx)));
                (text, vec![install.into_any_element()])
            }
        };
        Some(self.render_card("setup", text, actions, cx))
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
                    .label(method.name.clone())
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
        let text = format!("{}{}{hint}", self.kind.label(), tr(" ", ""));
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
            _ if tool.command.is_some() => tr("运行这个命令？", "Run this command?"),
            ToolKind::Edit => tr("修改这些文件？", "Change these files?"),
            ToolKind::Delete => tr("删除？", "Delete?"),
            ToolKind::Fetch => tr("访问网络？", "Use the network?"),
            _ => tr("允许这个操作？", "Allow this action?"),
        };
        let buttons = request.choices.iter().enumerate().map(|(index, choice)| {
            let id = choice.id.clone();
            let button = Button::new(("permission", index)).small();
            match choice.kind {
                ChoiceKind::AllowOnce => button.primary().label(tr("允许这一次", "Allow once")),
                ChoiceKind::AllowAlways => button.label(tr("始终允许", "Always allow")),
                ChoiceKind::RejectOnce => button.label(tr("拒绝", "Reject")),
                ChoiceKind::RejectAlways => button.label(tr("始终拒绝", "Always reject")),
            }
            .on_click(cx.listener(move |this, _, _, cx| this.answer(key, id.clone(), cx)))
        });
        let buttons: Vec<_> = buttons.collect();
        // “始终允许”的范围由智能体决定，必须让用户看到原文。
        let scopes = request
            .choices
            .iter()
            .filter(|c| matches!(c.kind, ChoiceKind::AllowAlways | ChoiceKind::RejectAlways))
            .map(|choice| {
                let label = match choice.kind {
                    ChoiceKind::AllowAlways => tr("始终允许", "Always allow"),
                    _ => tr("始终拒绝", "Always reject"),
                };
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("{label}: {}", choice.name))
            });
        let detail = tool.command.clone().unwrap_or_else(|| tool.title.clone());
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
                .child(
                    div()
                        .id("permission-detail")
                        .max_h(px(160.))
                        .overflow_y_scroll()
                        .p_2()
                        .rounded_md()
                        .bg(cx.theme().secondary)
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_sm()
                        .child(SharedString::from(detail)),
                )
                .children(preview.map(|preview| {
                    div()
                        .h(px(240.))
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

    fn render_entry(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(entry) = self.log.entries().get(index) else {
            return div().into_any_element();
        };
        let row = div()
            .w_full()
            .max_w(px(760.))
            .mx_auto()
            .px_4()
            .py_1()
            .flex()
            .flex_col();
        let muted = cx.theme().muted_foreground;
        match entry {
            Entry::User { text } => row
                .py_2()
                .items_end()
                .child(
                    div()
                        .max_w(relative(0.8))
                        .px_3()
                        .py_2()
                        .rounded_lg()
                        .bg(cx.theme().secondary)
                        .child(SharedString::from(text.clone())),
                )
                .into_any_element(),
            Entry::Text { text } => {
                let state = self.rendered[index]
                    .get_or_insert_with(|| cx.new(|cx| TextViewState::markdown(text, cx)));
                row.child(TextView::new(state).selectable(true).code_block_actions(
                    |block, _, _| Clipboard::new("copy-code").value(block.code()),
                ))
                .into_any_element()
            }
            Entry::Thought { text } => {
                let expanded = self.expanded.contains(&index);
                let label = if expanded {
                    tr("收起思考过程", "Hide reasoning")
                } else {
                    tr("查看思考过程", "Show reasoning")
                };
                row.items_start()
                    .text_sm()
                    .text_color(muted)
                    .child(
                        Button::new(("thought", index))
                            .ghost()
                            .small()
                            .label(label)
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle(index, cx))),
                    )
                    .when(expanded, |row| row.child(SharedString::from(text.clone())))
                    .into_any_element()
            }
            Entry::Tool(tool) => row
                .child(self.render_tool(index, tool, cx))
                .into_any_element(),
            Entry::Plan { steps } => row
                .text_sm()
                .gap_1()
                .children(steps.iter().map(|step| {
                    let icon = match step.status {
                        PlanStepStatus::Completed => IconName::CircleCheck,
                        PlanStepStatus::InProgress => IconName::LoaderCircle,
                        PlanStepStatus::Pending => IconName::Minus,
                    };
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .when(step.status == PlanStepStatus::Completed, |this| {
                            this.text_color(muted)
                        })
                        .child(Icon::new(icon).small())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(SharedString::from(step.content.clone())),
                        )
                }))
                .into_any_element(),
            Entry::Notice { text, error } => row
                .text_sm()
                .text_color(if *error { cx.theme().danger } else { muted })
                .child(SharedString::from(text.clone()))
                .into_any_element(),
        }
    }

    fn render_tool(
        &self,
        index: usize,
        tool: &ToolCall,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let waiting = self.permissions.iter().any(|r| r.tool.id == tool.id);
        let (status, color) = match tool.status {
            _ if waiting => (tr("待批准", "Waiting"), cx.theme().warning),
            ToolStatus::Completed => ("", cx.theme().muted_foreground),
            ToolStatus::Failed => (tr("未完成", "Not completed"), cx.theme().danger),
            _ => (tr("进行中", "Running"), cx.theme().muted_foreground),
        };
        let detailed = !tool.output.is_empty() || tool.command.is_some();
        let expanded = detailed && self.expanded.contains(&index);
        let cwd = self.cwd.as_deref().unwrap_or(Path::new(""));
        let files: Vec<_> = tool
            .changes
            .iter()
            .enumerate()
            .map(|(file, change)| {
                let path = relative_path(&change.path, cwd);
                let target = path.clone();
                Button::new(SharedString::from(format!("tool-{index}-file-{file}")))
                    .link()
                    .small()
                    .label(path)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.show_changes = true;
                        this.changes
                            .update(cx, |changes, cx| changes.show_file(&target, cx));
                        cx.notify();
                    }))
            })
            .collect();
        // 有的智能体给出的标题就是命令，可能很长，只显示一行。
        let title = tool.title.lines().next().unwrap_or_default().to_string();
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

    fn render_conversation(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let body = if self.started() {
            MessageScroller::new("agent-log", self.scroller.clone(), move |index, _, cx| {
                view.update(cx, |this, cx| this.render_entry(index, cx))
            })
            .with_jump_button_label(tr("回到最新", "Jump to latest"))
            .size_full()
            .into_any_element()
        } else {
            self.render_start(cx).into_any_element()
        };
        let action = if self.running {
            Button::new("stop-agent")
                .label(tr("停止", "Stop"))
                .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
        } else {
            Button::new("send-agent")
                .primary()
                .label(tr("发送", "Send"))
                .disabled(!self.can_submit() || self.input.read(cx).value().trim().is_empty())
                .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
        };
        let working = self.running && self.permissions.is_empty();
        let git = matches!(self.changes_error, Some(SnapshotError::GitMissing));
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
            .child(div().flex_1().min_h_0().child(body))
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
                    .children(working.then(|| {
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(Spinner::new().small())
                            .child(tr("正在工作…", "Working…"))
                    }))
                    .children(git.then(|| {
                        Button::new("open-git")
                            .link()
                            .small()
                            .label(tr(
                                "安装 Git 后可以审阅和撤销全部改动",
                                "Install Git to review and undo every change",
                            ))
                            .on_click(|_, _, cx| cx.open_url(GIT_URL))
                    }))
                    .child(
                        div()
                            .flex()
                            .items_end()
                            .gap_2()
                            .child(
                                div().flex_1().min_w_0().child(
                                    Textarea::new(&self.input).aria_label(tr("任务", "Task")),
                                ),
                            )
                            .child(action),
                    ),
            )
            .into_any_element()
    }
}

impl Render for AgentView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wide = window.viewport_size().width >= SIDE_BY_SIDE;
        let content = match (self.show_changes, wide) {
            (false, _) => self.render_conversation(cx),
            (true, false) => self.changes.clone().into_any_element(),
            (true, true) => h_resizable("agent-panels")
                .child(resizable_panel().child(self.render_conversation(cx)))
                .child(resizable_panel().size(px(480.)).child(self.changes.clone()))
                .into_any_element(),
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

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::{Arc, Mutex},
        time::Duration,
    };

    use futures_channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
    use gpui_kit::{
        AppContext as _, Entity, TestAppContext, WindowHandle, base::Root, test::TestWindowExt as _,
    };
    use nova_agents::{
        AgentCommand, AgentEvent, AgentHandle, AgentKind, AgentRequest, ChoiceKind, Entry,
        FileChange, Gateway, LoginMethod, PermissionChoice, PermissionRequest, Setup, ToolKind,
        ToolStatus, ToolUpdate, TurnEnd,
    };
    use nova_store::Store;
    use tokio::sync::mpsc;

    use super::{AgentHost, AgentView, FRAME, Services};
    use crate::model::SharedModels;

    type Connection = (
        mpsc::UnboundedReceiver<AgentRequest>,
        UnboundedSender<AgentEvent>,
        Option<String>,
        Option<Gateway>,
    );

    /// 由测试扮演智能体。
    struct FakeHost {
        snapshots: PathBuf,
        connections: Mutex<Vec<Connection>>,
    }

    impl AgentHost for FakeHost {
        fn check(&self, _: AgentKind) -> Setup {
            Setup::Ready(AgentCommand {
                program: PathBuf::new(),
                args: Vec::new(),
                env: Vec::new(),
            })
        }

        fn install(&self, _: AgentKind, _: bool) -> Result<(), String> {
            Ok(())
        }

        fn connect(
            &self,
            _: AgentKind,
            _: AgentCommand,
            _: PathBuf,
            resume: Option<String>,
            gateway: Option<Gateway>,
        ) -> (AgentHandle, UnboundedReceiver<AgentEvent>) {
            let (handle, inbox) = AgentHandle::channel();
            let (events, stream) = unbounded();
            self.connections
                .lock()
                .unwrap()
                .push((inbox, events, resume, gateway));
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
        }
    }

    fn choice(id: &str, kind: ChoiceKind) -> PermissionChoice {
        PermissionChoice {
            id: id.into(),
            name: id.into(),
            kind,
        }
    }

    /// Codex 的审批消息不带修改内容，要从之前的工具调用里取。
    #[gpui_kit::test]
    fn shows_the_edit_before_approval_and_the_result_after(cx: &mut TestAppContext) {
        let f = Fixture::new("approve", cx);
        fs::write(f.dir.join("a.txt"), "old\n").unwrap();
        f.emit(ready(), cx);
        assert!(f.submit("改一下", cx));
        assert!(matches!(f.request(cx), AgentRequest::Prompt(text) if text == "改一下"));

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
        f.click("toggle-changes", cx);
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
        assert!(matches!(f.request(cx), AgentRequest::Prompt(text) if text == "任务"));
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
        assert_eq!(resumed.as_deref(), Some("remote"));
    }

    /// 填好服务密钥后，空闲的会话改用它重新连接；开工前连不上时可以改设置再试。
    #[gpui_kit::test]
    fn switches_to_the_service_key(cx: &mut TestAppContext) {
        let f = Fixture::new("service", cx);
        let gateway = |f: &Fixture| f.host.connections.lock().unwrap().last().unwrap().3.clone();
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
        f.models.borrow_mut().service_for_agents = false;
        f.view.update(cx, |view, cx| view.settings_changed(cx));
        f.wait(cx, |f, _| f.host.connections.lock().unwrap().len() == 3);
        assert_eq!(gateway(&f), None);
    }
}
