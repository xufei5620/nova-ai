use std::{
    collections::HashSet,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use futures_util::{FutureExt as _, StreamExt as _};
use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        clipboard::Clipboard,
        input::{InputEvent, Textarea, TextareaState},
        message_scroller::{MessageScroller, MessageScrollerState},
        text::{TextView, TextViewState},
    },
    prelude::*,
    *,
};
use nova_core::{Attachment, Backend, ChatSession, Message, MessageStatus, Role, SessionEvent, tr};
use nova_store::{SessionSummary, Store};

use crate::attachments::{ImageCache, Source, from_clipboard};

/// 两次界面刷新的最小间隔。期间到达的文字片段合并成一次更新。
const FRAME: Duration = Duration::from_millis(16);
/// 生成期间写盘的最小间隔。结束时总会再写一次。
const SAVE_INTERVAL: Duration = Duration::from_secs(1);
const TITLE_CHARS: usize = 30;

fn placeholder() -> &'static str {
    tr(
        "输入消息，Enter 发送，Shift+Enter 换行",
        "Message. Enter sends, Shift+Enter adds a line",
    )
}

pub enum ChatEvent {
    /// 用户发出了一条消息。第一条消息决定标题。
    Sent(SessionSummary),
    SaveFailed(String),
}

impl EventEmitter<ChatEvent> for ChatView {}

pub struct ChatView {
    id: String,
    store: Store,
    backend: Rc<dyn Backend>,
    session: ChatSession,
    /// 与消息一一对应，滚动到时才创建。
    rendered: Vec<Option<Entity<TextViewState>>>,
    expanded_reasoning: HashSet<usize>,
    last_saved: Instant,
    /// 正在编辑的用户消息。发送后替换它和后面的全部内容。
    editing: Option<usize>,
    /// 准备随下一条消息发送的附件。
    attachments: Vec<Attachment>,
    attachment_error: Option<SharedString>,
    images: ImageCache,
    input: Entity<TextareaState>,
    scroller: Entity<MessageScrollerState>,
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
        Self {
            id,
            store,
            backend,
            session: ChatSession::with_history(messages),
            rendered: vec![None; count],
            expanded_reasoning: HashSet::new(),
            last_saved: Instant::now(),
            editing: None,
            attachments: Vec::new(),
            attachment_error: None,
            images: ImageCache::default(),
            input,
            scroller: cx.new(|cx| {
                let mut state = MessageScrollerState::new(count, cx);
                state.scroll_to_end(cx);
                state
            }),
            reply: None,
            _subscription: subscription,
        }
    }

    pub fn language_changed(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            input.set_placeholder(placeholder(), window, cx)
        });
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

    fn add_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.attach(paths.into_iter().map(Source::File).collect(), cx);
    }

    fn attach(&mut self, sources: Vec<Source>, cx: &mut Context<Self>) {
        self.attachment_error = None;
        cx.spawn(async move |this, cx| {
            let results = cx
                .background_spawn(async move {
                    sources.into_iter().map(Source::load).collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                for result in results {
                    match result {
                        Ok(attachment) => this.attachments.push(attachment),
                        Err(error) => this.attachment_error = Some(error.into()),
                    }
                }
                cx.notify();
            });
        })
        .detach();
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

    pub fn has_draft(&self, cx: &App) -> bool {
        !self.attachments.is_empty() || !self.input.read(cx).value().trim().is_empty()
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
        if (text.trim().is_empty() && self.attachments.is_empty())
            || self.session.is_streaming()
            || crate::update::blocked(cx)
        {
            return;
        }
        if let Some(index) = self.editing.take() {
            self.truncate(index, cx);
        }
        let attachments = std::mem::take(&mut self.attachments);
        self.attachment_error = None;
        if !self.session.submit_with(&text, attachments) {
            return;
        }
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
        }
        self.save(count - 2, cx);
        self.save(count - 1, cx);
        cx.emit(ChatEvent::Sent(summary));

        self.start_reply(cx);
    }

    #[cfg(test)]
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
        self.expanded_reasoning.retain(|index| *index < len);
        self.scroller
            .update(cx, |scroller, cx| scroller.splice(len..old, 0, cx));
        drop(self.store.truncate_messages(&self.id, len));
    }

    fn regenerate(&mut self, cx: &mut Context<Self>) {
        if self.editing.is_some() || crate::update::blocked(cx) || !self.session.regenerate() {
            return;
        }
        let index = self.session.messages().len() - 1;
        self.rendered[index] = None;
        self.expanded_reasoning.remove(&index);
        self.save(index, cx);
        self.remeasure(index, cx);
        self.start_reply(cx);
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
    fn start_reply(&mut self, cx: &mut Context<Self>) {
        let history = self.session.messages();
        let mut events = self.backend.start(&history[..history.len() - 1]);
        self.reply = Some(cx.spawn(async move |this, cx| {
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
            self.session.apply(event);
        }
        let Some(index) = self.session.messages().len().checked_sub(1) else {
            return;
        };
        if let Some(state) = &self.rendered[index] {
            let text = &self.session.messages()[index].text;
            state.update(cx, |state, cx| state.set_text(text, cx));
        }
        if !self.session.is_streaming() || self.last_saved.elapsed() >= SAVE_INTERVAL {
            self.save(index, cx);
        }
        self.remeasure(index, cx);
        cx.notify();
    }

    fn title(&self) -> String {
        let first = self.session.messages().first();
        let text = first.map_or("", |m| match m.attachments.first() {
            Some(attachment) if m.text.is_empty() => &attachment.name,
            _ => &m.text,
        });
        let line = text.lines().next().unwrap_or_default();
        line.chars().take(TITLE_CHARS).collect()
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

    fn toggle_reasoning(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.expanded_reasoning.remove(&index) {
            self.expanded_reasoning.insert(index);
        }
        self.remeasure(index, cx);
        cx.notify();
    }

    fn remeasure(&self, index: usize, cx: &mut Context<Self>) {
        self.scroller.update(cx, |scroller, cx| {
            scroller.remeasure_items(index..index + 1, cx);
        });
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
        let note = match &message.status {
            MessageStatus::Streaming if message.text.is_empty() => {
                Some(tr("正在思考…", "Thinking…").into())
            }
            MessageStatus::Stopped => Some(tr("已停止", "Stopped").into()),
            MessageStatus::Failed(reason) => Some(format!("{}: {reason}", tr("出错", "Error"))),
            _ => None,
        };
        let reasoning = (!message.reasoning.is_empty()).then(|| {
            let expanded = self.expanded_reasoning.contains(&index);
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
        let actions = finished.then(|| {
            div()
                .flex()
                .gap_1()
                .when(!message.text.is_empty(), |this| {
                    this.child(Clipboard::new(("copy", index)).value(message.text.clone()))
                })
                .when(last, |this| {
                    this.child(
                        Button::new("regenerate")
                            .ghost()
                            .small()
                            .label(tr("重新生成", "Regenerate"))
                            .on_click(cx.listener(|this, _, _, cx| this.regenerate(cx))),
                    )
                })
        });
        let text = self.rendered[index]
            .get_or_insert_with(|| cx.new(|cx| TextViewState::markdown(&message.text, cx)));
        row.children(reasoning)
            .child(
                TextView::new(text)
                    .selectable(true)
                    .code_block_actions(|block, _, _| {
                        Clipboard::new("copy-code").value(block.code())
                    }),
            )
            .children(note.map(|note| {
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(note)
            }))
            .children(actions)
            .into_any_element()
    }
}

impl Render for ChatView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
        let action = if streaming {
            Button::new("stop")
                .label(tr("停止", "Stop"))
                .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
        } else {
            Button::new("send")
                .primary()
                .label(tr("发送", "Send"))
                .disabled(
                    self.input.read(cx).value().trim().is_empty() && self.attachments.is_empty(),
                )
                .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .drag_over::<ExternalPaths>(|style, _, _, cx| style.bg(cx.theme().accent))
            .on_drop(cx.listener(|this, files: &ExternalPaths, _, cx| {
                this.add_files(files.paths().to_vec(), cx)
            }))
            .child(
                div().flex_1().min_h_0().child(
                    MessageScroller::new("messages", self.scroller.clone(), move |index, _, cx| {
                        view.update(cx, |this, cx| this.render_message(index, cx))
                    })
                    .with_jump_button_label(tr("回到最新", "Jump to latest"))
                    .size_full(),
                ),
            )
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
            .when(
                !pending.is_empty() || self.attachment_error.is_some(),
                |this| {
                    this.child(
                        div()
                            .w_full()
                            .max_w(px(760.))
                            .mx_auto()
                            .px_4()
                            .pt_2()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .children(pending)
                            .children(self.attachment_error.clone().map(|error| {
                                div().text_sm().text_color(cx.theme().danger).child(error)
                            })),
                    )
                },
            )
            .child(
                div()
                    .w_full()
                    .max_w(px(760.))
                    .mx_auto()
                    .p_4()
                    .flex()
                    .items_end()
                    .gap_2()
                    .child(
                        Button::new("attach")
                            .ghost()
                            .icon(IconName::Plus)
                            .tooltip(tr("添加图片或文本文件", "Add images or text files"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.pick_files(window, cx)),
                            ),
                    )
                    .child(
                        div().flex_1().child(
                            Textarea::new(&self.input)
                                .aria_label(tr("消息", "Message"))
                                .on_paste(move |item, _, cx| {
                                    paste_view.update(cx, |this, cx| this.paste(item, cx))
                                }),
                        ),
                    )
                    .child(action),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use gpui_kit::{
        AppContext as _, Entity, TestAppContext, WindowHandle, base::Root, test::TestWindowExt as _,
    };
    use nova_core::{
        Backend, EventSender, EventStream, Message, MessageStatus, SessionEvent, event_channel,
    };
    use nova_store::{SessionSummary, Store};

    // 不能用 `super::*`：它会带入 GPUI 的 `test` 宏，遮蔽标准库的 `#[test]`。
    use super::{ChatView, FRAME};

    /// 由测试手动推送事件的后端。
    #[derive(Default)]
    struct ManualBackend(RefCell<Vec<(Vec<Message>, EventSender)>>);

    impl Backend for ManualBackend {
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
            assert_eq!(view.session.messages()[1], Message::assistant("**你好**"));
            let shown = view.rendered[1].as_ref().expect("回复已渲染");
            assert_eq!(shown.read(cx).rendered_text().as_str().trim(), "你好");
        });
        assert_eq!(
            saved(&store),
            [Message::user("你好"), Message::assistant("**你好**")]
        );
        let sessions = futures_executor::block_on(store.sessions())
            .unwrap()
            .unwrap();
        assert_eq!(sessions[0].title, "你好");
    }

    #[gpui_kit::test]
    fn reasoning_is_collapsed_until_clicked(cx: &mut TestAppContext) {
        let mut reply = Message::assistant("答");
        reply.reasoning = "想".into();
        let Fixture { window, view, .. } = open(vec![Message::user("问"), reply], cx);
        view.read_with(cx, |view, _| assert!(view.expanded_reasoning.is_empty()));
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("reasoning", 1usize), cx);
        })
        .unwrap();
        view.read_with(cx, |view, _| assert!(view.expanded_reasoning.contains(&1)));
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
            [Message::user("一"), Message::assistant("新")],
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
