mod check;
mod mail;

use std::{
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use futures_util::{FutureExt as _, StreamExt as _};
use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        clipboard::Clipboard,
        input::{InputEvent, Textarea, TextareaState},
        message_scroller::{MessageScroller, MessageScrollerState},
        notification::Notification,
        spinner::Spinner,
        text::{TextView, TextViewState},
    },
    prelude::*,
    *,
};
use nova_agents::AgentKind;
use nova_bots::{Ability, BOT_CARD, Bot, CHECK_CARD, CONNECT_CARD, Draft, MAIL_CARD, QUOTES_CARD};
use nova_core::{
    Attachment, AttachmentContent, Backend, ChatSession, Drawing, Message, MessageStatus, Note,
    NoteKind, Picture, Role, SessionEvent, tr,
};
use nova_documents::Control;
use nova_store::{Project, SessionSummary, Store};

use crate::links::SafeLinks as _;
use crate::{
    agent::Downloads,
    attachments::{ImageCache, Source, card, from_clipboard, to_image},
    bots::{Bots, avatar},
    composer::{
        PlaceChoice, Worker, composer, folder_project, place_picker, send_button, stop_button,
        worker_picker,
    },
    draft,
    draw_request::{wants_change, wants_edit, wants_picture},
    figure_view::{FigureEvent, FigureView},
    figures::{self, Figures},
    handoff,
    model_menu::ModelMenu,
    reply_text::shown,
    settings_view::direct_warning,
    side_panel::{self, Recap, SidePanel},
};

/// 两次界面刷新的最小间隔。期间到达的文字片段合并成一次更新。
const FRAME: Duration = Duration::from_millis(16);
/// 生成期间写盘的最小间隔。结束时总会再写一次。
const SAVE_INTERVAL: Duration = Duration::from_secs(1);
const TITLE_CHARS: usize = 30;

fn placeholder() -> &'static str {
    tr(
        "想问什么，想做什么，都可以写在这里",
        "Ask anything, or say what you need",
    )
}

pub enum ChatEvent {
    /// 去连接邮箱。
    ConnectMail,
    /// 用户发出了一条消息。第一条消息决定标题。
    Sent(SessionSummary),
    SaveFailed(String),
    /// 用户同意改为直连。`drawing` 表示是画图用的提供商，否则是聊天用的。
    UseDirect {
        drawing: bool,
    },
    /// 还没有能用的模型，用户要去设置里填。
    OpenSettings,
    /// 第一次问答后起好了标题。`from` 是之前自动取的标题。
    Titled {
        id: String,
        from: String,
        to: String,
    },
    /// 改由 Claude Code 或 Codex 来做，带上已经输入的内容。已经聊过的，也带上最后一轮。
    SwitchToAgent {
        kind: AgentKind,
        text: String,
        attachments: Vec<Attachment>,
    },
    /// 画好了一张图，收进作品。`open` 表示用户要接着改它。
    Drawn {
        picture: Picture,
        prompt: String,
        model: String,
        open: bool,
    },
    /// 改由几个 AI 分工来做，同样带上内容。
    SwitchToTeam {
        text: String,
        attachments: Vec<Attachment>,
    },
    /// 发第一条消息之前，用户选了在哪里做。
    ChoosePlace(Option<Project>),
    /// 把这个对话的做法存成 bot。
    SaveAsBot(Vec<Message>),
    /// 把这次提的要求补进正在聊的 bot。
    ImproveBot(String, Vec<Message>),
    /// 看一看再决定要不要存的 bot，由 bot 提议。
    ReviewBot(Box<Bot>),
    EditBot(String),
}

/// 有哪些项目可以选。
pub type Projects = Rc<dyn Fn(&App) -> Vec<Project>>;

impl EventEmitter<ChatEvent> for ChatView {}

/// 正在读取的一个文件。丢弃时停止读取。
struct Reading {
    id: uuid::Uuid,
    name: String,
    control: Control,
    /// 已经识别和一共要识别的图片数量。
    progress: Option<(u32, u32)>,
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.control.cancel();
    }
}

pub struct ChatView {
    /// 正在发或没发出去的邮件草稿。
    mail: HashMap<mail::Place, mail::Sending>,
    id: String,
    store: Store,
    backend: Rc<dyn Backend>,
    session: ChatSession,
    /// 与消息一一对应，滚动到时才创建。
    rendered: Vec<Option<Entity<TextViewState>>>,
    /// 用户点开或收起过的思考过程。没点过的，只在还没写出正文时展开。
    reasoning_shown: HashMap<usize, bool>,
    /// 这条回复开始生成的时间。
    started: Instant,
    models: Option<ModelMenu>,
    projects: Option<Projects>,
    /// 发出第一条消息后会放进的项目。
    project: Option<Project>,
    downloads: Option<Entity<Downloads>>,
    /// 下一条消息用来画图，不是聊天。
    /// 最后一条回复是因为系统代理用不了才失败的。
    proxy_failed: bool,
    last_saved: Instant,
    /// 正在编辑的用户消息。发送后替换它和后面的全部内容。
    editing: Option<usize>,
    /// 准备随下一条消息发送的附件。
    attachments: Vec<Attachment>,
    attachment_error: Option<SharedString>,
    /// 正在读取的文件。读完之前不发送，否则消息会漏掉它们。
    reading: Vec<Reading>,
    /// 读取时按了发送，读完后从这个窗口发出。
    send_when_read: Option<AnyWindowHandle>,
    images: ImageCache,
    figures: Figures,
    input: Entity<TextareaState>,
    scroller: Entity<MessageScrollerState>,
    panel: Entity<SidePanel>,
    /// 在和哪个 bot 聊，以及它的编号。普通聊天没有。
    bot: Option<(Entity<Bots>, String)>,
    /// 点开看全文的传话，消息和它里面的第几件事。
    relays_shown: Vec<(usize, usize)>,
    /// 右侧栏里的侧边聊天才有：主对话的近况，每次提问时带上。
    aside: Option<Recap>,
    /// 丢弃即取消：流随任务一起释放，后端随之停止。
    reply: Option<Task<()>>,
    _subscription: Subscription,
}

impl ChatView {
    pub fn new(
        id: String,
        messages: Vec<Message>,
        backend: Rc<dyn Backend>,
        store: Store,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let count = messages.len();
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .submit_on_enter(true)
                .placeholder(placeholder())
        });
        let subscription = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                this.send(window, cx);
            }
        });
        // 生成期间隔一会儿才写盘，关掉程序时把最后一段也存下。
        let leave = |this: &mut Self| {
            if let Some(last) = this.session.messages().last()
                && this.session.is_streaming()
            {
                let index = this.session.messages().len() - 1;
                drop(this.store.save_message(&this.id, index, last));
            }
        };
        cx.on_release(move |this, _| leave(this)).detach();
        cx.on_app_quit(move |this, _| {
            leave(this);
            let saved = this.store.flush();
            async move {
                let _ = saved.await;
            }
        })
        .detach();
        let main = cx.weak_entity();
        let panel = cx.new(|cx| {
            let (id, store) = (id.clone(), store.clone());
            let source = side_panel::Source {
                recap: Some(Rc::new(move |cx| {
                    let main = main.upgrade();
                    main.map(|main| main.read(cx).recap(handoff::recap))
                        .unwrap_or_default()
                })),
                pickable: true,
                ..Default::default()
            };
            SidePanel::new(id, store, source, count > 0, window, cx)
        });
        Self {
            id,
            store,
            backend,
            session: ChatSession::with_history(messages),
            rendered: vec![None; count],
            reasoning_shown: HashMap::new(),
            started: Instant::now(),
            models: None,
            projects: None,
            project: None,
            downloads: None,
            proxy_failed: false,
            last_saved: Instant::now(),
            editing: None,
            attachments: Vec::new(),
            attachment_error: None,
            reading: Vec::new(),
            send_when_read: None,
            images: ImageCache::default(),
            figures: Figures::default(),
            input,
            scroller: cx.new(|cx| {
                let mut state = MessageScrollerState::new(count, cx);
                state.scroll_to_end(cx);
                state
            }),
            panel,
            bot: None,
            relays_shown: Vec::new(),
            mail: HashMap::new(),
            aside: None,
            reply: None,
            _subscription: subscription,
        }
    }

    /// 在输入框里显示模型选择。
    pub fn with_models(mut self, models: ModelMenu) -> Self {
        self.models = Some(models);
        self
    }

    /// 没发出去的文字留到下次打开。
    pub fn with_saved_draft(self, window: &Window, cx: &mut Context<Self>) -> Self {
        if !self.is_empty() {
            let keys = vec![draft::key(&self.id)];
            draft::restore(&self.input, &self.store, keys, window, cx);
        }
        let key_of = |this: &Self| match this.is_empty() {
            // 编辑旧消息时输入框里不是新内容。
            _ if this.editing.is_some() => None,
            true if this.bot.is_some() => None,
            true => Some(draft::NEW_CHAT.into()),
            false => Some(draft::key(&this.id)),
        };
        draft::remember(&self.input, self.store.clone(), key_of, cx);
        self
    }

    /// 程序刚打开时的新对话，接着上次没发出去的写。
    pub fn resume_draft(&self, window: &Window, cx: &App) {
        let keys = vec![draft::NEW_CHAT.into(), draft::NEW_TASK.into()];
        draft::restore(&self.input, &self.store, keys, window, cx);
    }

    /// 作为另一个会话的侧边聊天。
    pub fn beside(mut self, recap: Recap) -> Self {
        self.aside = Some(recap);
        self
    }

    /// 由 bot 来回答。后端要用对应的 [`crate::bots::BotBackend`]。
    pub fn with_bot(mut self, bots: Entity<Bots>, id: String, cx: &mut Context<Self>) -> Self {
        cx.observe(&bots, |_, _, cx| cx.notify()).detach();
        self.bot = Some((bots, id));
        self
    }

    pub fn bot_id(&self) -> Option<&str> {
        self.bot.as_ref().map(|(_, id)| id.as_str())
    }

    /// 新对话可以选项目，也能看到正在后台准备什么。
    pub fn with_projects(
        mut self,
        projects: Projects,
        downloads: Entity<Downloads>,
        cx: &mut Context<Self>,
    ) -> Self {
        self.projects = Some(projects);
        cx.observe(&downloads, |_, _, cx| cx.notify()).detach();
        self.downloads = Some(downloads);
        self
    }

    pub fn set_project(&mut self, project: Option<Project>, cx: &mut Context<Self>) {
        self.project = project;
        cx.notify();
    }

    fn choose_place(&mut self, place: PlaceChoice, cx: &mut Context<Self>) {
        match place {
            PlaceChoice::Project(project) => cx.emit(ChatEvent::ChoosePlace(Some(project))),
            PlaceChoice::Nowhere => cx.emit(ChatEvent::ChoosePlace(None)),
            PlaceChoice::PickFolder => {
                let picked = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: None,
                });
                cx.spawn(async move |this, cx| {
                    if let Ok(Ok(Some(paths))) = picked.await
                        && let Some(path) = paths.first()
                    {
                        let project = folder_project(path);
                        let _ =
                            this.update(cx, |_, cx| cx.emit(ChatEvent::ChoosePlace(Some(project))));
                    }
                })
                .detach();
            }
        }
    }

    /// 这句话要不要交给画图的模型。带了附件，或者正在改一张能编辑的图，都由聊天来回答；
    /// 只带了一张图片、明说要怎么改画面的除外。
    fn draws(&self, text: &str) -> bool {
        let last = self.session.messages().last();
        let editable = last.is_some_and(|message| {
            let attachments = message.attachments.iter();
            let mut contents = attachments.map(|attachment| &attachment.content);
            message.role == Role::Assistant
                && contents.any(|content| !matches!(content, AttachmentContent::Image(..)))
        });
        let change = match &self.attachments[..] {
            [] => {
                wants_picture(text)
                    || last.is_some_and(has_drawing)
                        && wants_change(text)
                        && self.backend.can_rework()
            }
            [one] => is_image(one) && wants_edit(text) && self.backend.can_rework(),
            _ => false,
        };
        change
            && self.bot.is_none()
            && self.aside.is_none()
            && self.reading.is_empty()
            && (!editable || !self.attachments.is_empty())
            && self.backend.drawing_model().is_some()
    }

    /// 这条回复是不是画的图，包括没画成的。
    fn is_drawing(&self, message: &Message) -> bool {
        let by_drawing_model = |model: &String| self.backend.can_draw(model);
        has_drawing(message) || message.model.as_ref().is_some_and(by_drawing_model)
    }

    /// 填入还没发送的内容。
    pub fn set_draft(
        &mut self,
        text: String,
        attachments: Vec<Attachment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.attachments = attachments;
        self.input.update(cx, |input, cx| {
            let end = text.len();
            input.set_value(text, window, cx);
            input.set_selected_range(end..end, cx);
        });
        cx.notify();
    }

    fn recap(&self, write: impl FnOnce(&[&str], &str, &[String]) -> String) -> String {
        let of = |role| {
            let messages = self.session.messages().iter();
            messages
                .filter(move |message| message.role == role)
                .map(|message| message.text.as_str())
        };
        let requests: Vec<_> = of(Role::User).collect();
        let reply = of(Role::Assistant).next_back().unwrap_or_default();
        write(&requests, reply, &[])
    }

    pub fn switch_to(&mut self, worker: Worker, window: &mut Window, cx: &mut Context<Self>) {
        if !self.reading.is_empty() {
            return;
        }
        let mut text = self.input.read(cx).value().to_string();
        if !self.session.messages().is_empty() {
            text = self
                .recap(|requests, reply, files| handoff::text(requests, reply, files, text.trim()));
        }
        let attachments = std::mem::take(&mut self.attachments);
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.emit(match worker {
            Worker::Chat => return,
            Worker::Agent(kind) => ChatEvent::SwitchToAgent {
                kind,
                text,
                attachments,
            },
            Worker::Team => ChatEvent::SwitchToTeam { text, attachments },
        });
    }

    pub fn language_changed(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            input.set_placeholder(placeholder(), window, cx)
        });
        self.panel
            .update(cx, |panel, cx| panel.language_changed(window, cx));
        // 按钮文字的长度变了，消息高度可能也变了。
        let count = self.session.messages().len();
        self.scroller
            .update(cx, |scroller, cx| scroller.remeasure_items(0..count, cx));
    }

    fn pick_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await {
                let _ = this.update(cx, |this, cx| this.add_files(paths, cx));
            }
        })
        .detach();
    }

    pub fn add_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.attach(paths.into_iter().map(Source::File).collect(), cx);
    }

    /// 一个接一个地读，卡片按添加的顺序排。
    fn attach(&mut self, sources: Vec<Source>, cx: &mut Context<Self>) {
        self.attachment_error = None;
        let mut queue = Vec::new();
        for source in sources {
            let (tx, mut progress) = futures_channel::mpsc::unbounded();
            let control = Control::new(move |done, total| {
                let _ = tx.unbounded_send((done, total));
            });
            let id = uuid::Uuid::new_v4();
            self.reading.push(Reading {
                id,
                name: source.name(),
                control: control.clone(),
                progress: None,
            });
            queue.push((id, source, control));
            cx.spawn(async move |this, cx| {
                while let Some(progress) = progress.next().await {
                    let _ = this.update(cx, |this, cx| {
                        let reading = this.reading.iter_mut().find(|reading| reading.id == id);
                        if let Some(reading) = reading {
                            reading.progress = Some(progress);
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            for (id, source, control) in queue {
                let load = cx.background_spawn(async move { source.load(control) });
                let result = load.await;
                let _ = this.update(cx, |this, cx| this.finish_reading(id, result, cx));
            }
        })
        .detach();
    }

    fn finish_reading(
        &mut self,
        id: uuid::Uuid,
        result: Result<Attachment, String>,
        cx: &mut Context<Self>,
    ) {
        // 找不到时，用户已经移除了它。
        let Some(index) = self.reading.iter().position(|reading| reading.id == id) else {
            return;
        };
        self.reading.remove(index);
        match result {
            // 同一个文件拖两次只留一份。
            Ok(attachment) if self.attachments.contains(&attachment) => {}
            Ok(attachment) => self.attachments.push(attachment),
            Err(error) => {
                let earlier = self.attachment_error.take();
                let errors = earlier.map_or(error.clone(), |earlier| format!("{earlier}\n{error}"));
                self.attachment_error = Some(errors.into());
                // 少了一个文件，让用户先看看再发。
                self.send_when_read = None;
            }
        }
        if self.reading.is_empty()
            && let Some(window) = self.send_when_read.take()
        {
            let this = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| this.send(window, cx))
                });
            });
        }
        cx.notify();
    }

    fn stop_reading(&mut self, id: uuid::Uuid, cx: &mut Context<Self>) {
        self.reading.retain(|reading| reading.id != id);
        self.send_when_read = None;
        cx.notify();
    }

    /// 返回 `false` 时按普通文字粘贴。
    fn paste(&mut self, item: &ClipboardItem, cx: &mut Context<Self>) -> bool {
        let Some(sources) = from_clipboard(item) else {
            return false;
        };
        self.attach(sources, cx);
        true
    }

    pub fn is_running(&self) -> bool {
        self.session.is_streaming()
    }

    /// 上次没加成的文件不再提示，写了一半的内容留着。
    pub fn forget_error(&mut self, cx: &mut Context<Self>) {
        self.attachment_error = None;
        cx.notify();
    }

    pub fn has_draft(&self, cx: &App) -> bool {
        !self.attachments.is_empty()
            || !self.reading.is_empty()
            || !self.input.read(cx).value().trim().is_empty()
            || self.panel.read(cx).has_unsaved(cx)
    }

    #[cfg(test)]
    pub fn draft(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    pub fn is_empty(&self) -> bool {
        self.session.messages().is_empty()
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// 保存第 `index` 条消息，失败时通知外层提示用户。
    fn save(&mut self, index: usize, cx: &mut Context<Self>) {
        self.last_saved = Instant::now();
        let saved = self
            .store
            .save_message(&self.id, index, &self.session.messages()[index]);
        cx.spawn(async move |this, cx| {
            if let Ok(Err(error)) = saved.await {
                let _ = this.update(cx, |_, cx| {
                    cx.emit(ChatEvent::SaveFailed(error.to_string()))
                });
            }
        })
        .detach();
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value();
        if (text.trim().is_empty() && self.attachments.is_empty() && self.reading.is_empty())
            || self.session.is_streaming()
            || crate::update::blocked(cx)
        {
            return;
        }
        if !self.reading.is_empty() {
            self.send_when_read = Some(window.window_handle());
            cx.notify();
            return;
        }
        if let Some(index) = self.editing.take() {
            self.truncate(index, cx);
        }
        let draw = self.draws(&text);
        let attachments = std::mem::take(&mut self.attachments);
        self.attachment_error = None;
        if !self.session.submit_with(&text, attachments) {
            return;
        }
        self.set_model(draw);
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.rendered.resize(self.session.messages().len(), None);
        self.scroller.update(cx, |scroller, cx| {
            scroller.append(2, cx);
            scroller.scroll_to_end(cx);
        });

        let summary = SessionSummary {
            id: self.id.clone(),
            title: self.title(),
        };
        let count = self.session.messages().len();
        if count == 2 {
            drop(self.store.create_session(summary.clone()));
            if let Some((bots, bot)) = &self.bot {
                drop(self.store.set_session_bot(&self.id, bot));
                bots.update(cx, |bots, _| bots.set_session(&self.id, bot));
            }
            self.panel.update(cx, |panel, cx| panel.keep(cx));
        }
        self.save(count - 2, cx);
        self.save(count - 1, cx);
        cx.emit(ChatEvent::Sent(summary));

        self.start_reply(draw, cx);
    }

    fn set_model(&mut self, draw: bool) {
        self.session.set_model(if draw {
            self.backend.drawing_model()
        } else {
            self.backend.model()
        });
    }

    /// 替用户发一句话。
    pub fn send_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.to_string();
        self.input
            .update(cx, |input, cx| input.set_value(text, window, cx));
        self.send(window, cx);
    }

    fn truncate(&mut self, len: usize, cx: &mut Context<Self>) {
        let old = self.session.messages().len();
        if !self.session.truncate(len) {
            return;
        }
        self.rendered.truncate(len);
        self.panel
            .update(cx, |panel, cx| panel.close_figures(figure_id(len, 0), cx));
        self.reasoning_shown.retain(|index, _| *index < len);
        self.relays_shown.retain(|(index, _)| *index < len);
        // 正在发的留着，免得重复发。
        self.mail
            .retain(|(index, _), state| *index < len || matches!(state, mail::Sending::Busy));
        self.scroller
            .update(cx, |scroller, cx| scroller.splice(len..old, 0, cx));
        drop(self.store.truncate_messages(&self.id, len));
    }

    pub fn regenerate(&mut self, cx: &mut Context<Self>) {
        let last = self.session.messages().last();
        // 画的图只能重新画，没有能画图的模型时不要改成聊天，旧的图也留着。
        let draw = last.is_some_and(|message| self.is_drawing(message));
        if self.editing.is_some()
            || (draw && self.backend.drawing_model().is_none())
            || crate::update::blocked(cx)
            || !self.session.regenerate()
        {
            return;
        }
        let index = self.session.messages().len() - 1;
        self.rendered[index] = None;
        self.reasoning_shown.remove(&index);
        self.panel
            .update(cx, |panel, cx| panel.close_figures(figure_id(index, 0), cx));
        self.set_model(draw);
        self.save(index, cx);
        self.remeasure(index, cx);
        self.start_reply(draw, cx);
    }

    fn start_edit(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.is_streaming() {
            return;
        }
        let message = &self.session.messages()[index];
        let text = message.text.clone();
        self.attachments = message.attachments.clone();
        self.attachment_error = None;
        self.editing = Some(index);
        self.input.update(cx, |input, cx| {
            let end = text.len();
            input.set_value(text, window, cx);
            input.set_selected_range(end..end, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = None;
        self.attachments.clear();
        self.attachment_error = None;
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    /// 为末尾的空回复请求内容。
    fn start_reply(&mut self, draw: bool, cx: &mut Context<Self>) {
        let history = self.session.messages();
        let history = &history[..history.len() - 1];
        let prompt = history.last().filter(|_| draw);
        let drawn = prompt.and_then(|_| self.backend.draw(drawing(history)?));
        let mut events = match (drawn, &self.aside) {
            (Some(drawn), _) => drawn,
            (None, Some(recap)) => {
                let mut history = history.to_vec();
                if let Some(question) = history.last_mut() {
                    question.text = handoff::aside(&recap(cx), &question.text);
                }
                self.backend.start(&history)
            }
            (None, None) => {
                match figures::with_rules(history, self.backend.drawing_model().is_some()) {
                    Some(history) => self.backend.start(&history),
                    None => self.backend.start(history),
                }
            }
        };
        self.started = Instant::now();
        self.proxy_failed = false;
        // 没有新内容时也要让用时继续走，看得出没有卡住。
        let ticking = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        });
        self.reply = Some(cx.spawn(async move |this, cx| {
            let _ticking = ticking;
            while let Some(first) = events.next().await {
                let mut batch = vec![first];
                while let Some(Some(event)) = events.next().now_or_never() {
                    batch.push(event);
                }
                if batch.last() == Some(&SessionEvent::Completed) {
                    batch.pop();
                    let finished = this.update(cx, |this, cx| {
                        this.apply(batch, cx);
                        this.finish_figures(cx)
                    });
                    let Ok(finished) = finished else { return };
                    let extra = match finished {
                        Some(finished) => finished.await,
                        None => figures::Finished::default(),
                    };
                    let _ = this.update(cx, |this, cx| {
                        if let Some(text) = extra.text {
                            this.session.set_text(text);
                        }
                        let mut batch: Vec<_> = extra
                            .attachments
                            .into_iter()
                            .map(SessionEvent::Attachment)
                            .collect();
                        batch.push(SessionEvent::Completed);
                        this.apply(batch, cx);
                    });
                    return;
                }
                if this.update(cx, |this, cx| this.apply(batch, cx)).is_err() {
                    return;
                }
                cx.background_executor().timer(FRAME).await;
            }
            // 正常结束时状态已经是完成；流意外中断则标为失败。
            let _ = this.update(cx, |this, cx| {
                this.apply(
                    vec![SessionEvent::Failed(
                        tr("连接中断", "Connection lost").into(),
                    )],
                    cx,
                )
            });
        }));
        cx.notify();
    }

    fn apply(&mut self, batch: Vec<SessionEvent>, cx: &mut Context<Self>) {
        // 正常结束后流关闭时还会来一次，此时没有可更新的内容。
        if !self.session.is_streaming() {
            return;
        }
        for event in batch {
            self.proxy_failed |= matches!(event, SessionEvent::ProxyFailed(_));
            self.session.apply(event);
        }
        let Some(index) = self.session.messages().len().checked_sub(1) else {
            return;
        };
        if let Some(state) = &self.rendered[index] {
            let text = self.visible_text(index);
            state.update(cx, |state, cx| state.set_text(&text, cx));
        }
        let message = &self.session.messages()[index];
        if message.status == MessageStatus::Done && !message.attachments.is_empty() {
            for at in 0..message.attachments.len() {
                self.share_drawing(index, at, false, cx);
            }
        }
        if !self.session.is_streaming() || self.last_saved.elapsed() >= SAVE_INTERVAL {
            self.save(index, cx);
        }
        if self.session.messages()[index].status == MessageStatus::Done && index == 1 {
            self.make_title(cx);
        }
        self.remeasure(index, cx);
        cx.notify();
    }

    /// 回复显示出来的样子。图的代码很长，画好之前先不显示。
    fn visible_text(&self, index: usize) -> String {
        let message = &self.session.messages()[index];
        let text = match message.status {
            MessageStatus::Streaming => figures::without_code(&message.text),
            _ => &message.text,
        };
        shown(text).into_owned()
    }

    /// 回复里有图的代码时，在后台把它变成图。
    fn finish_figures(&self, cx: &mut Context<Self>) -> Option<Task<figures::Finished>> {
        let message = self.session.messages().last()?;
        figures::has_code(&message.text).then(|| {
            let text = message.text.clone();
            let sheets = figures::sheets(self.session.messages());
            let typed = figures::typed(self.session.messages());
            cx.background_spawn(async move { figures::finish(&text, &sheets, &typed) })
        })
    }

    pub fn figure_drawn(&mut self, key: usize, image: figures::Image, cx: &mut Context<Self>) {
        self.figures.set(key, image);
        // 画好才知道多高。
        let count = self.session.messages().len();
        self.scroller
            .update(cx, |scroller, cx| scroller.remeasure_items(0..count, cx));
        cx.notify();
    }

    /// 在右侧栏里改一张图，改了就存回这条消息。
    pub fn open_figure(
        &mut self,
        index: usize,
        at: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = figure_id(index, at);
        if self.panel.update(cx, |panel, cx| panel.show_figure(id, cx)) {
            return;
        }
        let attachment = self.session.messages().get(index);
        let attachment = attachment.and_then(|message| message.attachments.get(at));
        let Some(figure) = attachment.and_then(figures::read) else {
            return;
        };
        let backend = self.backend.clone();
        let view = cx.new(|cx| FigureView::new(figure, backend, window, cx));
        cx.subscribe(&view, move |this, view, _: &FigureEvent, cx| {
            let new = figures::attachment(view.read(cx).figure());
            if this.session.replace_attachment(index, at, new) {
                this.save(index, cx);
                cx.notify();
            }
        })
        .detach();
        self.panel
            .update(cx, |panel, cx| panel.add_figure(id, view, cx));
    }

    /// 让模型给对话起个看得懂的标题。起不出来就保留原来的。
    fn make_title(&mut self, cx: &mut Context<Self>) {
        // 侧边聊天不进列表，用不着标题。
        if self.aside.is_some() {
            return;
        }
        let Some(mut events) = self.backend.title(self.session.messages()) else {
            return;
        };
        let (id, from) = (self.id.clone(), self.title());
        cx.spawn(async move |this, cx| {
            let mut text = String::new();
            while let Some(event) = events.next().await {
                match event {
                    SessionEvent::TextDelta(delta) => text.push_str(&delta),
                    SessionEvent::ReasoningDelta(_)
                    | SessionEvent::Attachment(_)
                    | SessionEvent::Undelivered { .. }
                    | SessionEvent::Note(_) => {}
                    SessionEvent::Completed => break,
                    SessionEvent::Failed(_) | SessionEvent::ProxyFailed(_) => return,
                }
            }
            if let Some(to) = clean_title(&text) {
                let _ = this.update(cx, |_, cx| cx.emit(ChatEvent::Titled { id, from, to }));
            }
        })
        .detach();
    }

    fn title(&self) -> String {
        let first = self.session.messages().first();
        let text = first.map_or("", |m| match m.attachments.first() {
            Some(attachment) if m.text.is_empty() => &attachment.name,
            _ => &m.text,
        });
        handoff::title(text).chars().take(TITLE_CHARS).collect()
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if !self.session.is_streaming() {
            return;
        }
        self.reply = None;
        self.session.stop();
        if let Some(index) = self.session.messages().len().checked_sub(1) {
            self.save(index, cx);
            self.remeasure(index, cx);
        }
        cx.notify();
    }

    fn shows_reasoning(&self, index: usize) -> bool {
        let message = &self.session.messages()[index];
        let thinking = message.status == MessageStatus::Streaming && message.text.is_empty();
        self.reasoning_shown
            .get(&index)
            .copied()
            .unwrap_or(thinking)
    }

    fn toggle_reasoning(&mut self, index: usize, cx: &mut Context<Self>) {
        let shown = self.shows_reasoning(index);
        self.reasoning_shown.insert(index, !shown);
        self.remeasure(index, cx);
        cx.notify();
    }

    fn remeasure(&self, index: usize, cx: &mut Context<Self>) {
        self.scroller.update(cx, |scroller, cx| {
            scroller.remeasure_items(index..index + 1, cx);
        });
    }

    /// 有用户满意的回复才谈得上“照着做”。和 bot 聊、侧边聊天时不用再存。
    fn can_become_bot(&self, message: &Message) -> bool {
        self.bot.is_none()
            && self.aside.is_none()
            && message.status == MessageStatus::Done
            && !message.text.trim().is_empty()
    }

    /// 和 bot 聊的时候又提了要求，可以让它记住。Nova Bot 只管分派，没有做法要改。
    fn can_improve(&self, message: &Message, cx: &App) -> bool {
        let Some((bots, id)) = &self.bot else {
            return false;
        };
        let mine = self.session.messages().iter();
        mine.filter(|message| message.role == Role::User).count() > 1
            && message.status == MessageStatus::Done
            && id != nova_bots::NOVA
            && bots.read(cx).get(id).is_some()
    }

    fn toggle_relay(&mut self, index: usize, at: usize, cx: &mut Context<Self>) {
        match self.relays_shown.iter().position(|key| *key == (index, at)) {
            Some(known) => drop(self.relays_shown.remove(known)),
            None => self.relays_shown.push((index, at)),
        }
        self.remeasure(index, cx);
        cx.notify();
    }

    /// bot 之间传的话放在回复上面，要用户处理的卡片放在下面。
    fn render_notes(
        &self,
        index: usize,
        cx: &mut Context<Self>,
    ) -> (Vec<AnyElement>, Vec<AnyElement>) {
        let (mut relays, mut cards) = (Vec::new(), Vec::new());
        let message = &self.session.messages()[index];
        let running = message.status == MessageStatus::Streaming;
        for (at, Note { id, kind }) in message.notes.iter().enumerate() {
            match kind {
                NoteKind::Relay {
                    from,
                    to,
                    text,
                    answer,
                } => {
                    let open = self.relays_shown.contains(&(index, at));
                    let relay = Relay {
                        people: (from, to),
                        text,
                        answer: answer.as_ref(),
                        running,
                        open,
                    };
                    let toggle = cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_relay(index, at, cx)
                    });
                    relays.push(relay.render(index * 100 + at, toggle, cx));
                }
                NoteKind::Card { kind, data } if kind == BOT_CARD => {
                    if let Ok(draft) = serde_json::from_str::<Draft>(data) {
                        cards.push(self.render_proposal(index * 100 + at, draft, cx));
                    }
                }
                NoteKind::Card { kind, data } if kind == MAIL_CARD => {
                    if let Ok(draft) = serde_json::from_str(data) {
                        let place = (index, id.clone());
                        cards.push(self.render_mail(index * 100 + at, place, draft, cx));
                    }
                }
                NoteKind::Card { kind, data } if kind == QUOTES_CARD => {
                    if let Ok(quotes) = serde_json::from_str(data) {
                        cards.push(check::render_quotes(&quotes, cx));
                    }
                }
                NoteKind::Card { kind, data } if kind == CHECK_CARD => {
                    if let Ok(checked) = serde_json::from_str(data) {
                        let last = index + 1 == self.session.messages().len();
                        cards.push(self.render_checked(index, checked, running, last, cx));
                    }
                }
                NoteKind::Card { kind, .. } if kind == CONNECT_CARD => {
                    cards.push(self.render_connect_mail(index * 100 + at, cx));
                }
                // 更新的版本做的卡片，这里不认识。
                NoteKind::Card { .. } => {}
            }
        }
        (relays, cards)
    }

    fn render_proposal(&self, id: usize, draft: Draft, cx: &mut Context<Self>) -> AnyElement {
        let bot = draft.into_bot();
        div()
            .p_3()
            .flex()
            .items_center()
            .gap_3()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .child(avatar(&bot, px(36.), cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(bot.name.clone())),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(bot.purpose.clone())),
                    ),
            )
            .child(
                Button::new(("review-bot", id))
                    .small()
                    .primary()
                    .label(tr("看一下并保存", "Review and save"))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(ChatEvent::ReviewBot(Box::new(bot.clone())))
                    })),
            )
            .into_any_element()
    }

    /// 输入框里写明在和谁聊，点了去改它的做法。
    fn render_bot_chip(&self, bot: Option<&Bot>, cx: &mut Context<Self>) -> AnyElement {
        let button = Button::new("chat-bot").ghost().small();
        match bot {
            Some(bot) => {
                let id = bot.id.clone();
                button
                    .icon(Icon::new(gpui_kit::assets::IconName::Bot))
                    .label(bot.name.clone())
                    .tooltip(tr("看看或修改它的做法", "View or change how it works"))
                    .on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(ChatEvent::EditBot(id.clone()))),
                    )
            }
            None => button.disabled(true).label(tr(
                "这个 bot 已经删除，改由普通聊天回答",
                "This bot was deleted; the normal chat answers",
            )),
        }
        .into_any_element()
    }

    /// 和 bot 刚开始聊时显示它是谁、能做什么，例子可以直接点。
    fn render_bot_intro(&self, bot: &Bot, cx: &mut Context<Self>) -> AnyElement {
        let starters = bot.starters.iter().enumerate().map(|(index, text)| {
            let text = text.clone();
            Button::new(("starter", index))
                .label(text.clone())
                .on_click(cx.listener(move |this, _, window, cx| {
                    let files = std::mem::take(&mut this.attachments);
                    this.set_draft(text.clone(), files, window, cx);
                    this.focus_input(window, cx);
                }))
        });
        let no_mail = bot.can(Ability::Mail)
            && self
                .bot
                .as_ref()
                .is_some_and(|(bots, _)| bots.read(cx).mailboxes().is_empty());
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .p_4()
            .child(avatar(bot, px(56.), cx))
            .child(div().text_xl().child(SharedString::from(bot.name.clone())))
            .child(
                div()
                    .max_w(px(480.))
                    .text_center()
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(bot.purpose.clone())),
            )
            .when(no_mail, |this| {
                this.child(
                    Button::new("connect-mail-first")
                        .primary()
                        .label(tr("连接邮箱", "Connect mailbox"))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(ChatEvent::ConnectMail))),
                )
            })
            .child(
                div()
                    .pt_2()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .children(starters),
            )
            .into_any_element()
    }

    /// 把画好的图交给“图片”页面。
    fn share_drawing(&self, index: usize, at: usize, open: bool, cx: &mut Context<Self>) {
        let messages = self.session.messages();
        let message = &messages[index];
        let Some(AttachmentContent::Image(kind, data)) =
            message.attachments.get(at).map(|found| &found.content)
        else {
            return;
        };
        let asked = index.checked_sub(1).map(|before| &messages[before]);
        cx.emit(ChatEvent::Drawn {
            picture: Picture {
                kind: *kind,
                data: data.clone(),
            },
            prompt: asked.map(|asked| asked.text.clone()).unwrap_or_default(),
            model: message.model.clone().unwrap_or_default(),
            open,
        });
    }

    fn save_drawing(&mut self, attachment: &Attachment, cx: &mut Context<Self>) {
        let AttachmentContent::Image(_, data) = &attachment.content else {
            return;
        };
        let folder = dirs::picture_dir().or_else(dirs::home_dir);
        let picked = cx.prompt_for_new_path(&folder.unwrap_or_default(), Some(&attachment.name));
        let data = data.clone();
        let extension = attachment.name.rsplit_once('.').map(|(_, end)| end);
        let extension = extension.unwrap_or("png").to_string();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = picked.await else {
                return;
            };
            let path = crate::save_path::with_extension(path, &extension);
            let write = cx.background_spawn(async move { std::fs::write(path, &data) });
            if let Err(error) = write.await {
                let _ = this.update(cx, |this, cx| {
                    let reason = tr("图片没有存上", "The image was not saved");
                    this.attachment_error = Some(format!("{reason}: {error}").into());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn render_message(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(message) = self.session.messages().get(index) else {
            return div().into_any_element();
        };
        let row = div()
            .w_full()
            .max_w(px(760.))
            .mx_auto()
            .px_4()
            .py_2()
            .flex()
            .flex_col();
        if message.role == Role::User {
            let previews: Vec<_> = message
                .attachments
                .iter()
                .map(|attachment| self.images.preview(attachment, false, cx))
                .collect();
            return row
                .items_end()
                .gap_1()
                .when(!previews.is_empty(), |this| {
                    this.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .justify_end()
                            .items_end()
                            .gap_2()
                            .children(previews),
                    )
                })
                .when(!message.text.is_empty(), |this| {
                    this.child(
                        div()
                            .max_w(relative(0.8))
                            .px_3()
                            .py_2()
                            .rounded_lg()
                            .bg(cx.theme().secondary)
                            .child(SharedString::from(message.text.clone())),
                    )
                })
                .child(
                    Button::new(("edit", index))
                        .ghost()
                        .small()
                        .label(tr("编辑", "Edit"))
                        .disabled(self.session.is_streaming())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.start_edit(index, window, cx)
                        })),
                )
                .into_any_element();
        }
        // 生成中说明进行到哪一步，出错、停止或没有内容时说明原因。
        let (note, working) = match &message.status {
            MessageStatus::Streaming => {
                let step = match (message.text.is_empty(), message.reasoning.is_empty()) {
                    _ if figures::has_code(&message.text) => tr("正在画图", "Drawing"),
                    _ if self.is_drawing(message) => tr("正在画图", "Drawing"),
                    (true, true) => tr("等待回复", "Waiting for a reply"),
                    (true, false) => tr("正在思考", "Thinking"),
                    (false, _) => tr("正在写", "Writing"),
                };
                let seconds = self.started.elapsed().as_secs();
                let seconds = format!("{step}… {seconds} {}", tr("秒", "s"));
                (Some(seconds), true)
            }
            MessageStatus::Stopped => (Some(tr("已停止", "Stopped").into()), false),
            MessageStatus::Failed(reason) => {
                (Some(format!("{}: {reason}", tr("出错", "Error"))), false)
            }
            MessageStatus::Done
                if message.text.trim().is_empty() && message.attachments.is_empty() =>
            {
                (
                    Some(
                        tr(
                            "模型没有返回内容，可以重新生成",
                            "The model returned nothing. Try regenerating.",
                        )
                        .into(),
                    ),
                    false,
                )
            }
            MessageStatus::Done => (None, false),
        };
        let reasoning = (!message.reasoning.is_empty()).then(|| {
            let expanded = self.shows_reasoning(index);
            let label = if expanded {
                tr("收起思考过程", "Hide reasoning")
            } else {
                tr("查看思考过程", "Show reasoning")
            };
            div()
                .flex()
                .flex_col()
                .items_start()
                .gap_1()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(
                    Button::new(("reasoning", index))
                        .ghost()
                        .small()
                        .label(label)
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.toggle_reasoning(index, cx)),
                        ),
                )
                .when(expanded, |this| {
                    this.child(SharedString::from(message.reasoning.clone()))
                })
        });
        let finished = message.status != MessageStatus::Streaming;
        let last = index + 1 == self.session.messages().len();
        // 失败后换了模型，就不是那个提供商的问题了。
        let drawing = self.is_drawing(message);
        let model = if drawing {
            self.backend.drawing_model()
        } else {
            self.backend.model()
        };
        let offer = last && finished && self.proxy_failed && message.model == model;
        let direct = offer.then(|| {
            div()
                .p_3()
                .flex()
                .flex_col()
                .items_start()
                .gap_2()
                .rounded_lg()
                .border_1()
                .border_color(cx.theme().warning)
                .child(tr(
                    "要改为直连吗？也可以打开 VPN 或代理软件后重新生成。",
                    "Connect directly instead? You can also turn on your VPN or proxy and regenerate.",
                ))
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "{}{}",
                            direct_warning(),
                            tr(
                                "之后可以在设置里改回来。",
                                " You can change this back in Settings."
                            )
                        )),
                )
                .child(
                    Button::new("use-direct")
                        .small()
                        .label(tr("改为直连并重试", "Connect directly and retry"))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(ChatEvent::UseDirect { drawing })
                        })),
                )
        });
        let images = message.attachments.iter().enumerate();
        let images: Vec<_> = images
            .filter_map(|(at, attachment)| match &attachment.content {
                AttachmentContent::Image(kind, data) => Some((at, attachment, *kind, data)),
                _ => None,
            })
            .collect();
        let pictures: Vec<_> = images
            .iter()
            .map(|&(at, attachment, kind, data)| {
                let (attachment, copied) = (attachment.clone(), data.clone());
                let id = index * 100 + at;
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(self.images.drawn(kind, data, cx))
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .child(
                                Button::new(("save-image", id))
                                    .ghost()
                                    .small()
                                    .icon(Icon::new(gpui_kit::assets::IconName::Download))
                                    .label(tr("保存图片", "Save image"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.save_drawing(&attachment, cx)
                                    })),
                            )
                            .child(
                                Button::new(("copy-image", id))
                                    .ghost()
                                    .small()
                                    .icon(Icon::new(gpui_kit::assets::IconName::Copy))
                                    .label(tr("复制图片", "Copy image"))
                                    .on_click(move |_, window, cx| {
                                        let image = to_image(kind, &copied);
                                        cx.write_to_clipboard(ClipboardItem::new_image(&image));
                                        let copied =
                                            Notification::success(tr("复制好了", "Copied"));
                                        window.push_notification(copied, cx);
                                    }),
                            )
                            .child(
                                Button::new(("edit-image", id))
                                    .ghost()
                                    .small()
                                    .icon(Icon::new(gpui_kit::assets::IconName::Pencil))
                                    .label(tr("接着改", "Keep editing"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.share_drawing(index, at, true, cx)
                                    })),
                            ),
                    )
            })
            .collect();
        let drawn: Vec<_> = message
            .attachments
            .iter()
            .enumerate()
            .filter_map(|(at, attachment)| match &attachment.content {
                AttachmentContent::Figure(svg) => Some((at, svg)),
                _ => None,
            })
            .map(|(at, svg)| {
                let id = figure_id(index, at) as usize;
                let open = cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.open_figure(index, at, window, cx)
                });
                let edit = cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.open_figure(index, at, window, cx)
                });
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_1()
                    .child(
                        div()
                            .id(("figure", id))
                            .w_full()
                            .cursor_pointer()
                            .on_click(open)
                            .child(self.figures.preview(svg, cx)),
                    )
                    .child(
                        Button::new(("edit-figure", id))
                            .ghost()
                            .small()
                            .icon(Icon::new(gpui_kit::assets::IconName::Shapes))
                            .label(tr("编辑和导出", "Edit and export"))
                            .tooltip(tr(
                                "在右侧栏里点选每个部分，看注释、改文字、导出",
                                "Select parts, read notes, change text and export in the side panel",
                            ))
                            .on_click(edit),
                    )
            })
            .collect();
        let actions = finished.then(|| {
            div()
                .flex()
                .gap_1()
                .when(!message.text.is_empty(), |this| {
                    this.child(Clipboard::new(("copy", index)).value(message.text.clone()))
                })
                .when(last && !drawing && model.is_none(), |this| {
                    this.child(
                        Button::new("set-up-model")
                            .primary()
                            .small()
                            .label(tr("去设置模型", "Set up a model"))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ChatEvent::OpenSettings))),
                    )
                })
                .when(last, |this| {
                    this.child(
                        Button::new("regenerate")
                            .ghost()
                            .small()
                            .label(tr("重新生成", "Regenerate"))
                            .disabled(drawing && model.is_none())
                            .on_click(cx.listener(|this, _, _, cx| this.regenerate(cx))),
                    )
                })
                .when(last && self.can_become_bot(message), |this| {
                    this.child(
                        Button::new("save-as-bot")
                            .ghost()
                            .small()
                            .icon(Icon::new(gpui_kit::assets::IconName::BotMessageSquare))
                            .label(tr("存成 bot", "Save as bot"))
                            .tooltip(tr(
                                "满意的话，以后都这样做，下次直接用",
                                "Happy with it? Do it the same way every time",
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.emit(ChatEvent::SaveAsBot(this.session.messages().to_vec()))
                            })),
                    )
                })
                .when(last && self.can_improve(message, cx), |this| {
                    this.child(
                        Button::new("improve-bot")
                            .ghost()
                            .small()
                            .icon(Icon::new(gpui_kit::assets::IconName::BotMessageSquare))
                            .label(tr("以后都这样做", "Always do it this way"))
                            .tooltip(tr(
                                "把你这次提的要求加进这个 bot 的做法，下次不用再说",
                                "Add what you asked for to this bot, so you need not repeat it",
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(id) = this.bot_id().map(str::to_string) {
                                    let history = this.session.messages().to_vec();
                                    cx.emit(ChatEvent::ImproveBot(id, history))
                                }
                            })),
                    )
                })
        });
        let author = message.model.clone().map(|model| {
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(SharedString::from(model))
        });
        let visible = self.visible_text(index);
        let state = self.rendered[index]
            .get_or_insert_with(|| cx.new(|cx| TextViewState::markdown(&visible, cx)));
        // 万一渲染出来什么都没有，直接显示原文，不能让回答看起来是空的。
        let rendered = state.read(cx);
        let invisible = !message.text.trim().is_empty()
            && !message.text.contains("![")
            && !rendered.is_parsing()
            && rendered.rendered_text().as_str().trim().is_empty();
        let text = state.clone();
        let (relays, cards) = self.render_notes(index, cx);
        row.gap_1()
            .children(author)
            .children(relays)
            .children(reasoning)
            .child(
                TextView::new(&text)
                    .safe_links()
                    .selectable(true)
                    .code_block_actions(|block, _, _| {
                        Clipboard::new("copy-code").value(block.code())
                    }),
            )
            .children(invisible.then(|| SharedString::from(message.text.clone())))
            .children(pictures)
            .children(drawn)
            .children(cards)
            .children(note.map(|note| {
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .children(working.then(|| Spinner::new().small()))
                    .child(div().min_w_0().child(note))
            }))
            .children(direct)
            .children(actions)
            .into_any_element()
    }
}

/// 一个 bot 给另一个传的话。
struct Relay<'a> {
    people: (&'a str, &'a str),
    text: &'a str,
    answer: Option<&'a Result<String, String>>,
    /// 整条回复还在写。
    running: bool,
    open: bool,
}

impl Relay<'_> {
    fn render(
        self,
        id: usize,
        toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        let (from, to) = self.people;
        let state = match self.answer {
            Some(Ok(_)) => Icon::new(IconName::Check)
                .small()
                .text_color(theme.success)
                .into_any_element(),
            Some(Err(_)) => Icon::new(IconName::TriangleAlert)
                .small()
                .text_color(theme.warning)
                .into_any_element(),
            None if self.running => Spinner::new().small().into_any_element(),
            // 中途停下的，不会再有回答。
            None => Icon::new(IconName::Minus).small().into_any_element(),
        };
        let said = |who: &str, text: &str| {
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(who.to_string())),
                )
                .child(SharedString::from(text.to_string()))
        };
        let answer = self.answer.map(|answer| match answer {
            Ok(text) | Err(text) => said(to, text),
        });
        let open = self.open;
        div()
            .id(("relay", id))
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .text_sm()
            .child(
                div()
                    .id(("relay-head", id))
                    .cursor_pointer()
                    .on_click(toggle)
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(state)
                    .child(SharedString::from(format!("{from} → {to}")))
                    .when(!open, |this| {
                        let first = self.text.lines().next().unwrap_or_default();
                        this.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(theme.muted_foreground)
                                .child(SharedString::from(first.to_string())),
                        )
                    })
                    .when(open, |this| this.child(div().flex_1()))
                    .child(
                        Icon::new(match open {
                            true => IconName::ChevronDown,
                            false => IconName::ChevronRight,
                        })
                        .small()
                        .text_color(theme.muted_foreground),
                    ),
            )
            .when(open, |this| {
                this.child(said(from, self.text)).children(answer)
            })
            .into_any_element()
    }
}

/// 回复里有模型画的图。用户消息里的图片是附件，不算。
/// 最后一句话要画的图。接着刚画好的图说的，就照着那张图改。
fn drawing(history: &[Message]) -> Option<Drawing> {
    let (asked, before) = history.split_last()?;
    let mut drawing = Drawing::new(asked.text.as_str());
    let last = before.last().filter(|message| has_drawing(message));
    let last = last.filter(|_| wants_change(&asked.text));
    // 自己带了图的，改的是带来的那张。
    let own = Some(asked).filter(|asked| asked.attachments.iter().any(is_image));
    if let Some(message) = own.or(last) {
        let images = message.attachments.iter().rev();
        let found = images.filter_map(|attachment| match &attachment.content {
            AttachmentContent::Image(kind, data) => Some(Picture {
                kind: *kind,
                data: data.clone(),
            }),
            _ => None,
        });
        drawing.pictures = found.take(1).collect();
    }
    Some(drawing)
}

fn has_drawing(message: &Message) -> bool {
    message.role == Role::Assistant && message.attachments.iter().any(is_image)
}

fn is_image(attachment: &Attachment) -> bool {
    matches!(attachment.content, AttachmentContent::Image(..))
}

/// 一张图在右侧栏里的编号，越靠后的消息越大。
fn figure_id(message: usize, at: usize) -> u32 {
    (message * 100 + at) as u32
}

/// 去掉模型爱加的引号、句号和“标题：”。
fn clean_title(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let line = line.trim_start_matches(['#', ' ', '*']);
    let line = ["标题：", "标题:", "Title:"]
        .iter()
        .find_map(|prefix| line.strip_prefix(prefix))
        .unwrap_or(line);
    let line = line.trim_matches(|c: char| c.is_whitespace() || "\"'“”‘’《》「」。.*`".contains(c));
    (!line.is_empty()).then(|| line.chars().take(TITLE_CHARS).collect())
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let streaming = self.session.is_streaming();
        let (view, paste_view) = (cx.entity(), cx.entity());
        let pending: Vec<_> = self
            .attachments
            .iter()
            .enumerate()
            .map(|(index, attachment)| {
                div()
                    .flex()
                    .items_center()
                    .child(self.images.preview(attachment, true, cx))
                    .child(
                        Button::new(("remove-attachment", index))
                            .ghost()
                            .small()
                            .icon(IconName::Close)
                            .tooltip(tr("移除", "Remove"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.attachments.remove(index);
                                cx.notify();
                            })),
                    )
            })
            .collect();
        let empty = self.input.read(cx).value().trim().is_empty()
            && self.attachments.is_empty()
            && self.reading.is_empty();
        let action = if streaming {
            stop_button("stop", cx.listener(|this, _, _, cx| this.stop(cx)))
        } else {
            send_button("send")
                .disabled(empty || self.send_when_read.is_some())
                .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
        };
        let attach = Button::new("attach")
            .ghost()
            .small()
            .icon(IconName::Plus)
            .tooltip(tr(
                "添加图片、PDF、Word、Excel、PPT 或文本文件",
                "Add images, PDF, Word, Excel, PowerPoint or text files",
            ))
            .on_click(cx.listener(|this, _, window, cx| this.pick_files(window, cx)));
        let mut left = vec![attach.into_any_element()];
        let fresh = self.session.messages().is_empty();
        // 侧边聊天只用来问一句，不换人干活，也没有自己的右侧栏。
        let aside = self.aside.is_some();
        let with_bot = self.bot.is_some();
        let bot = self.bot.as_ref();
        let bot = bot.and_then(|(bots, id)| bots.read(cx).get(id));
        if with_bot {
            left.push(self.render_bot_chip(bot.as_ref(), cx));
        } else if !aside {
            let this = cx.weak_entity();
            let picker = worker_picker(Worker::Chat, move |worker, window, cx| {
                if worker != Worker::Chat {
                    let _ = this.update(cx, |this, cx| this.switch_to(worker, window, cx));
                }
            });
            left.push(picker.into_any_element());
        }
        // 指定了模型的 bot 不跟着聊天用的走，换模型要去改 bot。
        let fixed = bot.as_ref().is_some_and(|bot| bot.model.is_some());
        let models = self.models.as_ref().filter(|_| !fixed);
        let models = models.map(ModelMenu::button);
        let right = models.into_iter().chain([action.into_any_element()]);
        let reading = self.reading.iter().map(|reading| {
            let id = reading.id;
            let detail = match reading.progress {
                // 只有一张时，数字没有用处。
                Some((_, 1)) => tr("正在识别文字…", "Recognizing text…").into(),
                Some((done, total)) => {
                    let label = tr("正在识别文字", "Recognizing text");
                    format!("{label} {done}/{total}")
                }
                None => tr("正在读取…", "Reading…").into(),
            };
            div()
                .flex()
                .items_center()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .pl_3()
                        .rounded_md()
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(Spinner::new().small())
                        .child(card(&reading.name, Some(detail), cx)),
                )
                .child(
                    Button::new(SharedString::from(format!("stop-reading-{id}")))
                        .ghost()
                        .small()
                        .icon(IconName::Close)
                        .tooltip(tr("移除", "Remove"))
                        .on_click(cx.listener(move |this, _, _, cx| this.stop_reading(id, cx))),
                )
                .into_any_element()
        });
        let muted = cx.theme().muted_foreground;
        let waiting = self.send_when_read.is_some().then(|| {
            let text = tr("读完后自动发送", "Will send when ready");
            div().text_sm().text_color(muted).child(text)
        });
        let error = self.attachment_error.clone().map(|error| {
            let error = div().text_sm().child(error);
            error.text_color(cx.theme().danger)
        });
        let pending = pending.into_iter().map(IntoElement::into_any_element);
        let notes = waiting.into_iter().chain(error);
        let shown: Vec<_> = pending
            .chain(reading)
            .chain(notes.map(IntoElement::into_any_element))
            .collect();
        let attached = (!shown.is_empty()).then(|| {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .children(shown)
                .into_any_element()
        });
        let input = Textarea::new(&self.input)
            .appearance(false)
            .aria_label(tr("消息", "Message"))
            .on_paste(move |item, _, cx| paste_view.update(cx, |this, cx| this.paste(item, cx)));
        let place = self
            .projects
            .clone()
            .filter(|_| fresh && !with_bot)
            .map(|projects| {
                let this = cx.weak_entity();
                place_picker(
                    self.project.clone(),
                    true,
                    move |cx| projects(cx),
                    move |place, _, cx| {
                        let _ = this.update(cx, |this, cx| this.choose_place(place, cx));
                    },
                )
            });
        let downloads = self.downloads.as_ref().filter(|_| fresh);
        let downloads = downloads.and_then(|downloads| Downloads::render_line(downloads, cx));
        let input = composer(place, attached, input, left, right.collect(), cx);
        let toggle = if aside {
            None
        } else {
            side_panel::toggle_button(&self.panel, cx)
        };
        let toggle = toggle.map(|button| {
            let row = div().px_3().pt_2().flex().justify_end().child(button);
            // 新会话的内容居中，按钮不占位置。
            row.when(fresh, |row| row.absolute().top_0().right_0())
        });
        let conversation = div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .drag_over::<ExternalPaths>(|style, _, _, cx| style.bg(cx.theme().accent))
            .on_drop(cx.listener(|this, files: &ExternalPaths, _, cx| {
                this.add_files(files.paths().to_vec(), cx)
            }))
            .children(toggle)
            .when(fresh && aside, |this| {
                let about = tr(
                    "在这里随便问，不会打断主对话。回答时会参考主对话最近的内容，关掉标签页后这里的内容不保留。",
                    "Ask anything here without interrupting the main conversation. Answers take its latest content into account. Nothing here is kept once you close the tab.",
                );
                this.child(div().flex_1().min_h_0().child(side_panel::hint(about, cx)))
            })
            .when_some(bot.filter(|_| fresh), |this, bot| {
                let intro = self.render_bot_intro(&bot, cx);
                this.child(div().flex_1().min_h_0().child(intro))
            })
            .when(fresh && !aside && !with_bot, |this| {
                this.justify_center().child(
                    div()
                        .text_center()
                        .text_2xl()
                        .child(tr("今天想做点什么？", "What would you like to do today?")),
                )
            })
            .children((!fresh).then(|| {
                div().flex_1().min_h_0().child(
                    MessageScroller::new("messages", self.scroller.clone(), move |index, _, cx| {
                        view.update(cx, |this, cx| this.render_message(index, cx))
                    })
                    .with_jump_button_label(tr("回到最新", "Jump to latest"))
                    .size_full(),
                )
            }))
            .children(self.editing.map(|_| {
                div()
                    .w_full()
                    .max_w(px(760.))
                    .mx_auto()
                    .px_4()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr(
                        "正在编辑：发送后，这条消息之后的内容会被替换",
                        "Editing: sending replaces everything after this message",
                    ))
                    .child(
                        Button::new("cancel-edit")
                            .ghost()
                            .small()
                            .label(tr("取消", "Cancel"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.cancel_edit(window, cx)),
                            ),
                    )
            }))
            .child(div().w_full().max_w(px(760.)).mx_auto().p_4().child(input))
            .children(downloads);
        if aside {
            return conversation.into_any_element();
        }
        side_panel::layout(conversation, &self.panel, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use gpui_kit::{
        AppContext as _, Entity, TestAppContext, WindowHandle, base::Root, test::TestWindowExt as _,
    };
    use nova_core::{
        Attachment, Backend, Drawing, EventSender, EventStream, Message, MessageStatus,
        SessionEvent, event_channel,
    };
    use nova_store::{SessionSummary, Store};

    // 不能用 `super::*`：它会带入 GPUI 的 `test` 宏，遮蔽标准库的 `#[test]`。
    use super::{ChatView, FRAME};

    /// 由测试手动推送事件的后端。
    #[derive(Default)]
    struct ManualBackend(RefCell<Vec<(Vec<Message>, EventSender)>>);

    impl Backend for ManualBackend {
        fn model(&self) -> Option<String> {
            Some("测试模型".into())
        }

        fn drawing_model(&self) -> Option<String> {
            Some("画图模型".into())
        }

        fn can_rework(&self) -> bool {
            true
        }

        fn draw(&self, drawing: Drawing) -> Option<EventStream> {
            let (pictures, prompt) = (drawing.pictures.len(), drawing.prompt);
            let request = format!("画 {pictures}：{prompt}");
            Some(self.start(&[Message::user(request)]))
        }

        fn start(&self, history: &[Message]) -> EventStream {
            let (tx, rx) = event_channel();
            self.0.borrow_mut().push((history.to_vec(), tx));
            rx
        }
    }

    impl ManualBackend {
        fn emit(&self, event: SessionEvent) -> bool {
            self.0
                .borrow()
                .last()
                .unwrap()
                .1
                .unbounded_send(event)
                .is_ok()
        }
    }

    struct Fixture {
        window: WindowHandle<Root>,
        view: Entity<ChatView>,
        backend: Rc<ManualBackend>,
        store: Store,
    }

    fn open(messages: Vec<Message>, cx: &mut TestAppContext) -> Fixture {
        // 保存结果由真实的存储线程返回。
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let backend = Rc::new(ManualBackend::default());
        let store = Store::in_memory().unwrap();
        if !messages.is_empty() {
            drop(store.create_session(SessionSummary {
                id: "s".into(),
                title: "一".into(),
            }));
            for (index, message) in messages.iter().enumerate() {
                drop(store.save_message("s", index, message));
            }
            assert_eq!(saved(&store), messages);
        }
        let mut view = None;
        let window = cx.add_window(|window, cx| {
            let (backend, store) = (backend.clone(), store.clone());
            let chat = cx.new(|cx| ChatView::new("s".into(), messages, backend, store, window, cx));
            chat.update(cx, |chat, cx| chat.focus_input(window, cx));
            view = Some(chat.clone());
            Root::new(chat, window, cx)
        });
        Fixture {
            window,
            view: view.unwrap(),
            backend,
            store,
        }
    }

    fn reply(text: &str) -> Message {
        Message {
            model: Some("测试模型".into()),
            ..Message::assistant(text)
        }
    }

    fn saved(store: &Store) -> Vec<Message> {
        futures_executor::block_on(store.messages("s"))
            .unwrap()
            .unwrap()
    }

    fn type_and_enter(window: WindowHandle<Root>, text: &str, cx: &mut TestAppContext) {
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.input(text, cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn settle(cx: &mut TestAppContext) {
        cx.executor().advance_clock(FRAME * 2);
        cx.run_until_parked();
    }

    /// 只发一次，发出后重开对话也记得。没发出去时说明原因，可以再点。
    #[gpui_kit::test]
    fn sends_a_mail_draft_once(cx: &mut TestAppContext) {
        use crate::chat_view::{Bots, Duration, MAIL_CARD, Note, NoteKind, mail};
        use std::io::{BufRead as _, BufReader, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let sent = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = sent.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut out = stream.unwrap();
                let mut body = false;
                write!(out, "220 hi\r\n").unwrap();
                for line in BufReader::new(out.try_clone().unwrap()).lines() {
                    let line = line.unwrap();
                    let answer = match line.as_str() {
                        "." => {
                            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            body = false;
                            "250 ok"
                        }
                        _ if body => continue,
                        "DATA" => {
                            body = true;
                            "354 go"
                        }
                        line if line.starts_with("EHLO") => "250 AUTH PLAIN",
                        line if line.starts_with("AUTH") => "235 ok",
                        _ => "250 ok",
                    };
                    let _ = write!(out, "{answer}\r\n");
                }
            }
        });
        let draft = nova_mail::Draft {
            account: "me@example.com".into(),
            to: vec!["you@example.com".into()],
            subject: "好".into(),
            body: "好的".into(),
            ..Default::default()
        };
        let mut message = reply("写好了");
        message.notes = vec![Note {
            id: "mail-1".into(),
            kind: NoteKind::Card {
                kind: MAIL_CARD.into(),
                data: serde_json::to_string(&draft).unwrap(),
            },
        }];
        let Fixture { view, store, .. } = open(vec![Message::user("回信"), message], cx);
        let bots = cx.update(|cx| cx.new(|cx| Bots::new(store.clone(), cx)));
        view.update(cx, |view, _| view.bot = Some((bots.clone(), "mail".into())));
        let place = || (1, "mail-1".to_string());
        // 邮箱已经断开。
        view.update(cx, |view, cx| view.send_mail(place(), cx));
        view.read_with(cx, |view, _| {
            assert!(matches!(
                view.mail.get(&place()),
                Some(mail::Sending::Failed(_))
            ))
        });
        let mailbox = nova_bots::Mailbox {
            account: nova_mail::Account {
                address: "me@example.com".into(),
                smtp_host: "127.0.0.1".into(),
                smtp_port: port,
                plain: true,
                ..Default::default()
            },
            password: "x".into(),
        };
        bots.update(cx, |bots, cx| bots.add_mailbox(mailbox, cx));
        view.update(cx, |view, cx| {
            view.send_mail(place(), cx);
            view.send_mail(place(), cx);
        });
        let is_sent = |message: &Message| match &message.notes[0].kind {
            NoteKind::Card { data, .. } => serde_json::from_str::<nova_mail::Draft>(data)
                .unwrap()
                .sent
                .is_some(),
            _ => false,
        };
        for _ in 0..1000 {
            cx.run_until_parked();
            if view.read_with(cx, |view, _| is_sent(&view.session.messages()[1])) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        view.update(cx, |view, cx| view.send_mail(place(), cx));
        cx.run_until_parked();
        assert!(is_sent(&saved(&store)[1]));
        assert_eq!(sent.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[gpui_kit::test]
    fn side_chat_knows_the_main_conversation(cx: &mut TestAppContext) {
        let Fixture {
            window,
            view,
            backend,
            ..
        } = open(Vec::new(), cx);
        view.update(cx, |view, _| {
            view.aside = Some(Rc::new(|_| "最后的回复：\n改好了\n\n".into()));
        });
        let table = std::env::temp_dir().join(format!("nova-{}.csv", uuid::Uuid::new_v4()));
        std::fs::write(&table, "姓名,金额\n王,5").unwrap();
        view.update(cx, |view, cx| view.add_files(vec![table.clone()], cx));
        cx.run_until_parked();
        std::fs::remove_file(table).unwrap();
        type_and_enter(window, "为什么？", cx);
        let message = backend.0.borrow()[0].0[0].clone();
        assert_eq!(message.attachments.len(), 1, "侧边聊天也能读文件");
        let sent = message.text;
        assert!(sent.contains("改好了") && sent.ends_with("为什么？"));
        view.read_with(cx, |view, _| {
            let shown = &view.session.messages()[0].text;
            assert_eq!(shown, "为什么？", "带上的内容不显示给用户");
        });
    }

    #[gpui_kit::test]
    fn enter_sends_streams_and_saves(cx: &mut TestAppContext) {
        let Fixture {
            window,
            view,
            backend,
            store,
        } = open(Vec::new(), cx);
        type_and_enter(window, "你好", cx);
        assert_eq!(backend.0.borrow()[0].0, [Message::user("你好")]);
        view.read_with(cx, |view, cx| {
            assert!(view.session.is_streaming());
            assert_eq!(view.input.read(cx).value(), "");
        });

        backend.emit(SessionEvent::TextDelta("**你".into()));
        settle(cx);
        cx.update_window(window.into(), |_, window, cx| window.render_frame(cx))
            .unwrap();
        backend.emit(SessionEvent::TextDelta("好**".into()));
        backend.emit(SessionEvent::Completed);
        settle(cx);
        view.read_with(cx, |view, cx| {
            assert_eq!(view.session.messages()[1], reply("**你好**"));
            let shown = view.rendered[1].as_ref().expect("回复已渲染");
            assert_eq!(shown.read(cx).rendered_text().as_str().trim(), "你好");
        });
        assert_eq!(saved(&store), [Message::user("你好"), reply("**你好**")]);
        let sessions = futures_executor::block_on(store.sessions())
            .unwrap()
            .unwrap();
        assert_eq!(sessions[0].title, "你好");
    }

    /// 第二页是空白的 PDF。
    const PDF: &str = "%PDF-1.4
1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj
2 0 obj<</Type/Pages/Count 2/Kids[4 0 R 6 0 R]>>endobj
3 0 obj<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>endobj
4 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 600 800]/Resources<</Font<</F 3 0 R>>>>/Contents 5 0 R>>endobj
5 0 obj<</Length 44>>stream
BT /F 12 Tf 72 700 Td (Hello from a PDF) Tj ET
endstream endobj
6 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 600 800]>>endobj
trailer<</Size 7/Root 1 0 R>>
%%EOF";

    #[gpui_kit::test]
    fn documents_are_read_before_sending(cx: &mut TestAppContext) {
        let Fixture {
            window,
            view,
            backend,
            ..
        } = open(Vec::new(), cx);
        let folder = std::env::temp_dir().join(format!("nova-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&folder).unwrap();
        let (pdf, bad) = (folder.join("论文.pdf"), folder.join("坏.pdf"));
        std::fs::write(&pdf, PDF).unwrap();
        std::fs::write(&bad, "%PDF-1.4").unwrap();

        view.update(cx, |view, cx| view.add_files(vec![pdf, bad], cx));
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.input("讲了什么", cx);
            window.press("enter", cx);
        })
        .unwrap();
        assert!(backend.0.borrow().is_empty(), "还没读完，不能发送");
        view.read_with(cx, |view, _| assert!(view.send_when_read.is_some()));
        cx.run_until_parked();
        std::fs::remove_dir_all(&folder).unwrap();
        view.read_with(cx, |view, _| {
            assert!(view.reading.is_empty());
            let error = view.attachment_error.as_ref().unwrap();
            assert!(error.starts_with("坏.pdf: "), "{error}");
        });

        assert!(backend.0.borrow().is_empty(), "有文件没读成，先不发");

        type_and_enter(window, "？", cx);
        let sent = backend.0.borrow()[0].0[0].clone();
        assert_eq!(sent.text, "讲了什么？");
        assert_eq!(sent.attachments.len(), 1);
        let nova_core::AttachmentContent::Document(document) = &sent.attachments[0].content else {
            panic!("应当读成文档");
        };
        assert!(document.text.contains("Hello from a PDF"), "{document:?}");
    }

    #[gpui_kit::test]
    fn messages_wait_for_files(cx: &mut TestAppContext) {
        let Fixture {
            window,
            view,
            backend,
            ..
        } = open(Vec::new(), cx);
        let file = |name: &str| {
            let path = std::env::temp_dir().join(format!("nova-{}-{name}", uuid::Uuid::new_v4()));
            std::fs::write(&path, "姓名,金额\n王,5").unwrap();
            path
        };
        let (kept, removed) = (file("账.csv"), file("别的.csv"));
        let files = vec![removed.clone(), kept.clone()];
        view.update(cx, |view, cx| {
            view.add_files(files, cx);
            view.stop_reading(view.reading[0].id, cx);
        });
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.input("多少", cx);
            window.press("enter", cx);
        })
        .unwrap();
        assert!(backend.0.borrow().is_empty());
        cx.run_until_parked();
        for path in [kept, removed] {
            std::fs::remove_file(path).unwrap();
        }
        let sent = backend.0.borrow()[0].0[0].clone();
        assert_eq!((sent.text.as_str(), sent.attachments.len()), ("多少", 1));
        assert!(sent.attachments[0].name.ends_with("账.csv"));
    }

    #[gpui_kit::test]
    fn figures_in_replies_can_be_edited(cx: &mut TestAppContext) {
        let Fixture {
            window,
            view,
            backend,
            store,
        } = open(Vec::new(), cx);
        type_and_enter(window, "画个流程图", cx);
        // 画图的写法只发给模型，不存进对话。
        assert!(backend.0.borrow()[0].0[0].text.contains("nova-chart"));
        let svg = "<svg viewBox='0 0 100 60'><g><title>甲</title><rect x='10' y='10' width='50' height='30'/></g><g><title>乙</title><rect x='70' y='10' width='20' height='30'/></g></svg>";
        backend.emit(SessionEvent::TextDelta(format!("好。\n```svg\n{svg}\n```")));
        backend.emit(SessionEvent::Completed);
        settle(cx);
        let messages = saved(&store);
        assert_eq!(messages[0], Message::user("画个流程图"));
        assert_eq!(messages[1].text, "好。");
        assert_eq!(messages[1].status, MessageStatus::Done);
        assert!(super::figures::read(&messages[1].attachments[0]).is_some());

        cx.update_window(window.into(), |_, window, cx| {
            view.update(cx, |view, cx| view.open_figure(1, 0, window, cx));
            window.render_frame(cx);
        })
        .unwrap();
        let editor = view.read_with(cx, |view, cx| view.panel.read(cx).figure(100).unwrap());
        cx.update_window(window.into(), |_, window, cx| {
            editor.update(cx, |editor, cx| {
                let key = editor.figure().parts()[0].key;
                editor.select(Some(key), window, cx);
                editor.remove(window, cx);
            });
        })
        .unwrap();
        settle(cx);
        let figure = super::figures::read(&saved(&store)[1].attachments[0]).unwrap();
        assert_eq!(figure.parts().len(), 1, "改动存回了对话");
        // 重新生成后，旧的图不在了，编辑它的标签页也关掉。
        view.update(cx, |view, cx| view.regenerate(cx));
        view.read_with(cx, |view, cx| {
            assert!(view.panel.read(cx).figure(100).is_none())
        });
    }

    #[gpui_kit::test]
    fn draws_saves_and_redraws(cx: &mut TestAppContext) {
        let Fixture {
            window,
            view,
            backend,
            store,
        } = open(Vec::new(), cx);
        type_and_enter(window, "画一只猫", cx);
        assert_eq!(backend.0.borrow()[0].0, [Message::user("画 0：画一只猫")]);
        let image = Attachment::generated(b"\x89PNG\r\n\x1a\n".to_vec()).unwrap();
        backend.emit(SessionEvent::Attachment(image.clone()));
        backend.emit(SessionEvent::Completed);
        settle(cx);
        cx.update_window(window.into(), |_, window, cx| window.render_frame(cx))
            .unwrap();
        let drawn = Message {
            attachments: vec![image],
            model: Some("画图模型".into()),
            ..Message::assistant("")
        };
        assert_eq!(saved(&store), [Message::user("画一只猫"), drawn]);

        // 接着说要怎么改，就照着这张图改。
        type_and_enter(window, "把背景改成夜晚", cx);
        assert_eq!(
            backend.0.borrow().last().unwrap().0,
            [Message::user("画 1：把背景改成夜晚")]
        );
        backend.emit(SessionEvent::Completed);
        settle(cx);
        view.update(cx, |view, cx| view.truncate(2, cx));

        // 自己带一张图来，说清楚怎么改画面才是改图。
        let photo = Attachment::generated(b"\x89PNG\r\n\x1a\nme".to_vec()).unwrap();
        for (text, draws) in [("把背景换成海边", true), ("把这张图里的字打出来", false)]
        {
            view.update(cx, |view, _| view.attachments = vec![photo.clone()]);
            type_and_enter(window, text, cx);
            let asked = backend.0.borrow().last().unwrap().0.clone();
            assert_eq!(asked == [Message::user(format!("画 1：{text}"))], draws);
            backend.emit(SessionEvent::Completed);
            settle(cx);
            view.update(cx, |view, cx| view.truncate(2, cx));
        }

        // 重新生成仍然是画图，说别的则是聊天。
        view.update(cx, |view, cx| view.regenerate(cx));
        assert_eq!(
            backend.0.borrow().last().unwrap().0,
            [Message::user("画 0：画一只猫")]
        );
        backend.emit(SessionEvent::Failed("断网".into()));
        settle(cx);
        type_and_enter(window, "谢谢", cx);
        assert_eq!(backend.0.borrow().last().unwrap().0.len(), 3);
        view.read_with(cx, |view, _| {
            let last = view.session.messages().last().unwrap();
            assert_eq!(last.model.as_deref(), Some("测试模型"));
        });
    }

    #[gpui_kit::test]
    fn reasoning_is_collapsed_until_clicked(cx: &mut TestAppContext) {
        let mut reply = Message::assistant("答");
        reply.reasoning = "想".into();
        let Fixture { window, view, .. } = open(vec![Message::user("问"), reply], cx);
        view.read_with(cx, |view, _| assert!(!view.shows_reasoning(1)));
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("reasoning", 1usize), cx);
        })
        .unwrap();
        view.read_with(cx, |view, _| assert!(view.shows_reasoning(1)));
    }

    /// 模型直接输出网页时，界面上要能看到代码。
    #[gpui_kit::test]
    fn shows_progress_and_web_page_code(cx: &mut TestAppContext) {
        let Fixture {
            window,
            view,
            backend,
            store,
        } = open(Vec::new(), cx);
        type_and_enter(window, "画一个网页", cx);
        backend.emit(SessionEvent::ReasoningDelta("先想想".into()));
        settle(cx);
        view.read_with(cx, |view, _| assert!(view.shows_reasoning(1), "思考时展开"));
        backend.emit(SessionEvent::TextDelta(
            "<!DOCTYPE html>\n<html>\n<body>".into(),
        ));
        settle(cx);
        view.read_with(cx, |view, _| {
            assert!(!view.shows_reasoning(1), "写正文时收起")
        });
        cx.update_window(window.into(), |_, window, cx| window.render_frame(cx))
            .unwrap();
        backend.emit(SessionEvent::TextDelta("</body>\n</html>".into()));
        backend.emit(SessionEvent::Completed);
        settle(cx);
        view.read_with(cx, |view, cx| {
            let shown = view.rendered[1].as_ref().unwrap().read(cx).rendered_text();
            assert!(shown.as_str().contains("</html>"), "{}", shown.as_str());
        });
        let reply = &saved(&store)[1];
        assert_eq!(reply.model.as_deref(), Some("测试模型"));
        assert!(reply.text.starts_with("<!DOCTYPE"), "保存的是原文");
    }

    #[gpui_kit::test]
    fn offers_a_direct_connection_when_the_proxy_fails(cx: &mut TestAppContext) {
        let Fixture {
            window,
            view,
            backend,
            ..
        } = open(Vec::new(), cx);
        type_and_enter(window, "你好", cx);
        backend.emit(SessionEvent::ProxyFailed("代理没开".into()));
        settle(cx);
        let asked = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = asked.clone();
        cx.update(|cx| {
            cx.subscribe(&view, move |_, event, _| {
                seen.set(matches!(
                    event,
                    super::ChatEvent::UseDirect { drawing: false }
                ));
            })
            .detach()
        });
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("use-direct", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(asked.get());
        view.update(cx, |view, cx| {
            view.regenerate(cx);
            assert!(!view.proxy_failed, "重试时不再提示");
        });
    }

    #[test]
    fn cleans_titles() {
        for (text, title) in [
            ("《网页动画》。\n", "网页动画"),
            ("标题：修复登录", "修复登录"),
            ("**Fix login**", "Fix login"),
        ] {
            assert_eq!(super::clean_title(text).as_deref(), Some(title));
        }
        assert_eq!(super::clean_title(" \n"), None);
    }

    #[gpui_kit::test]
    fn editing_replaces_later_messages(cx: &mut TestAppContext) {
        let history = vec![
            Message::user("一"),
            Message::assistant("答一"),
            Message::user("二"),
            Message::assistant("答二"),
        ];
        let Fixture {
            window,
            view,
            backend,
            store,
        } = open(history, cx);
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("edit", 2usize), cx);
            window.render_frame(cx);
            window.click("cancel-edit", cx);
        })
        .unwrap();
        view.read_with(cx, |view, cx| {
            assert_eq!(view.session.messages().len(), 4, "取消后不变");
            assert_eq!(view.input.read(cx).value(), "");
        });

        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("edit", 0usize), cx);
        })
        .unwrap();
        type_and_enter(window, "改", cx);
        assert_eq!(backend.0.borrow()[0].0, [Message::user("一改")]);
        assert_eq!(saved(&store).len(), 2);
        view.read_with(cx, |view, cx| {
            assert_eq!(view.scroller.read(cx).item_count(), 2);
        });
    }

    #[gpui_kit::test]
    fn regenerate_replaces_the_last_reply(cx: &mut TestAppContext) {
        let history = vec![Message::user("一"), Message::assistant("旧")];
        let Fixture {
            window,
            backend,
            store,
            ..
        } = open(history, cx);
        // Markdown 在后台解析，解析完按钮位置才固定。
        cx.update_window(window.into(), |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("regenerate", cx);
        })
        .unwrap();
        assert_eq!(backend.0.borrow()[0].0, [Message::user("一")]);
        backend.emit(SessionEvent::TextDelta("新".into()));
        backend.emit(SessionEvent::Completed);
        settle(cx);
        assert_eq!(
            saved(&store),
            [Message::user("一"), reply("新")],
            "只重写回复"
        );
    }

    #[gpui_kit::test]
    fn attachments_are_sent_saved_and_restored_for_editing(cx: &mut TestAppContext) {
        let Fixture {
            window,
            view,
            backend,
            store,
        } = open(Vec::new(), cx);
        let path = std::env::temp_dir().join(format!("nova-attach-{}.txt", std::process::id()));
        std::fs::write(&path, "内容").unwrap();
        view.update(cx, |view, cx| {
            view.add_files(vec![path.clone(), "不存在".into()], cx)
        });
        cx.run_until_parked();
        std::fs::remove_file(&path).unwrap();
        view.read_with(cx, |view, _| {
            assert_eq!(view.attachments.len(), 1);
            assert!(view.attachment_error.is_some(), "读不到的文件要提示");
        });
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("send", cx);
        })
        .unwrap();
        let sent = backend.0.borrow()[0].0.clone();
        assert_eq!((sent[0].text.as_str(), sent[0].attachments.len()), ("", 1));
        backend.emit(SessionEvent::Completed);
        settle(cx);
        assert_eq!(saved(&store)[0], sent[0]);
        cx.update_window(window.into(), |_, window, cx| {
            view.update(cx, |view, cx| {
                assert!(view.attachments.is_empty());
                assert!(view.title().ends_with(".txt"));
                view.start_edit(0, window, cx);
                assert_eq!(view.attachments, sent[0].attachments);
            })
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn stop_cancels_the_backend(cx: &mut TestAppContext) {
        let Fixture {
            window,
            view,
            backend,
            store,
        } = open(Vec::new(), cx);
        type_and_enter(window, "一", cx);
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("stop", cx);
        })
        .unwrap();
        settle(cx);
        assert!(!backend.emit(SessionEvent::Completed), "流应已释放");
        view.read_with(cx, |view, _| {
            assert_eq!(view.session.messages()[1].status, MessageStatus::Stopped);
        });
        assert_eq!(saved(&store)[1].status, MessageStatus::Stopped);
    }

    #[gpui_kit::test]
    fn quitting_keeps_the_latest_text(cx: &mut TestAppContext) {
        let Fixture {
            window,
            view,
            backend,
            store,
        } = open(Vec::new(), cx);
        type_and_enter(window, "一", cx);
        backend.emit(SessionEvent::TextDelta("写到一半".into()));
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.session.messages()[1].text, "写到一半")
        });
        cx.update(|cx| cx.shutdown());
        assert_eq!(saved(&store)[1].text, "写到一半");
    }

    #[gpui_kit::test]
    fn dropped_stream_is_reported_as_failure(cx: &mut TestAppContext) {
        let Fixture {
            window,
            backend,
            store,
            ..
        } = open(Vec::new(), cx);
        type_and_enter(window, "一", cx);
        backend.0.borrow_mut().clear();
        settle(cx);
        assert!(matches!(saved(&store)[1].status, MessageStatus::Failed(_)));
    }

    #[gpui_kit::test]
    fn long_history_renders_only_visible_rows(cx: &mut TestAppContext) {
        let history = (0..500)
            .flat_map(|i| {
                [
                    Message::user(format!("问 {i}")),
                    Message::assistant("答 **粗体**"),
                ]
            })
            .collect();
        let Fixture { window, view, .. } = open(history, cx);
        cx.update_window(window.into(), |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            let created = view.rendered.iter().flatten().count();
            assert!(created > 0 && created < 100, "创建了 {created} 行");
        });
    }
}
