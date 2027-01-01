use std::{rc::Rc, time::Duration};

use futures_util::{FutureExt as _, StreamExt as _};
use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _,
        button::{Button, ButtonVariants as _},
        input::{InputEvent, Textarea, TextareaState},
        message_scroller::{MessageScroller, MessageScrollerState},
        text::{TextView, TextViewState},
    },
    prelude::*,
    *,
};
use nova_core::{Backend, ChatSession, MessageStatus, Role, SessionEvent, demo_history};

/// 两次界面刷新的最小间隔。期间到达的文字片段合并成一次更新。
const FRAME: Duration = Duration::from_millis(16);
const HISTORY_SIZE: usize = 1000;

pub struct ChatView {
    backend: Rc<dyn Backend>,
    session: ChatSession,
    /// 与消息一一对应，滚动到时才创建。
    rendered: Vec<Option<Entity<TextViewState>>>,
    input: Entity<TextareaState>,
    scroller: Entity<MessageScrollerState>,
    /// 丢弃即取消：流随任务一起释放，后端随之停止。
    reply: Option<Task<()>>,
    _subscription: Subscription,
}

impl ChatView {
    pub fn new(backend: Rc<dyn Backend>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .submit_on_enter(true)
                .placeholder("输入消息，Enter 发送，Shift+Enter 换行")
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        let subscription = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                this.send(window, cx);
            }
        });
        Self {
            backend,
            session: ChatSession::default(),
            rendered: Vec::new(),
            input,
            scroller: cx.new(|cx| MessageScrollerState::new(0, cx)),
            reply: None,
            _subscription: subscription,
        }
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value();
        if !self.session.submit(&text) {
            return;
        }
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.rendered.resize(self.session.messages().len(), None);
        self.scroller.update(cx, |scroller, cx| {
            scroller.append(2, cx);
            scroller.scroll_to_end(cx);
        });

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
                this.apply(vec![SessionEvent::Failed("连接中断".into())], cx)
            });
        }));
        cx.notify();
    }

    fn apply(&mut self, batch: Vec<SessionEvent>, cx: &mut Context<Self>) {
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
        self.remeasure(index, cx);
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.reply = None;
        self.session.stop();
        if let Some(index) = self.session.messages().len().checked_sub(1) {
            self.remeasure(index, cx);
        }
        cx.notify();
    }

    fn load_history(&mut self, cx: &mut Context<Self>) {
        self.reply = None;
        self.session = ChatSession::with_history(demo_history(HISTORY_SIZE));
        self.rendered = vec![None; HISTORY_SIZE];
        self.scroller.update(cx, |scroller, cx| {
            scroller.reset(HISTORY_SIZE, cx);
            scroller.scroll_to_end(cx);
        });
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
            return row
                .items_end()
                .child(
                    div()
                        .max_w(relative(0.8))
                        .px_3()
                        .py_2()
                        .rounded_lg()
                        .bg(cx.theme().secondary)
                        .child(SharedString::from(message.text.clone())),
                )
                .into_any_element();
        }
        let note = match &message.status {
            MessageStatus::Streaming if message.text.is_empty() => Some("正在思考…".into()),
            MessageStatus::Stopped => Some("已停止".into()),
            MessageStatus::Failed(reason) => Some(format!("出错：{reason}")),
            _ => None,
        };
        let text = self.rendered[index]
            .get_or_insert_with(|| cx.new(|cx| TextViewState::markdown(&message.text, cx)));
        row.child(TextView::new(text).selectable(true))
            .children(note.map(|note| {
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(note)
            }))
            .into_any_element()
    }
}

impl Render for ChatView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let streaming = self.session.is_streaming();
        let view = cx.entity();
        let action = if streaming {
            Button::new("stop")
                .label("停止")
                .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
        } else {
            Button::new("send")
                .primary()
                .label("发送")
                .disabled(self.input.read(cx).value().trim().is_empty())
                .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child("技术验证 · 本地演示模型")
                    .child(
                        Button::new("load-history")
                            .label(format!("载入 {HISTORY_SIZE} 条消息"))
                            .on_click(cx.listener(|this, _, _, cx| this.load_history(cx))),
                    ),
            )
            .child(
                div().flex_1().min_h_0().child(
                    MessageScroller::new("messages", self.scroller.clone(), move |index, _, cx| {
                        view.update(cx, |this, cx| this.render_message(index, cx))
                    })
                    .with_jump_button_label("回到最新")
                    .size_full(),
                ),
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
                        div()
                            .flex_1()
                            .child(Textarea::new(&self.input).aria_label("消息")),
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

    fn open(cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<ChatView>, Rc<ManualBackend>) {
        cx.update(gpui_kit::init);
        let backend = Rc::new(ManualBackend::default());
        let mut view = None;
        let window = cx.add_window(|window, cx| {
            let chat = cx.new(|cx| ChatView::new(backend.clone(), window, cx));
            view = Some(chat.clone());
            Root::new(chat, window, cx)
        });
        (window, view.unwrap(), backend)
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
    fn enter_sends_and_reply_streams(cx: &mut TestAppContext) {
        let (window, view, backend) = open(cx);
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
    }

    #[gpui_kit::test]
    fn stop_cancels_the_backend(cx: &mut TestAppContext) {
        let (window, view, backend) = open(cx);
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
    }

    #[gpui_kit::test]
    fn dropped_stream_is_reported_as_failure(cx: &mut TestAppContext) {
        let (window, view, backend) = open(cx);
        type_and_enter(window, "一", cx);
        backend.0.borrow_mut().clear();
        settle(cx);
        view.read_with(cx, |view, _| {
            assert!(matches!(
                view.session.messages()[1].status,
                MessageStatus::Failed(_)
            ));
        });
    }

    #[gpui_kit::test]
    fn long_history_renders_only_visible_rows(cx: &mut TestAppContext) {
        let (window, view, _) = open(cx);
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("load-history", cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            let created = view.rendered.iter().flatten().count();
            assert!(created > 0 && created < 100, "创建了 {created} 行");
        });
    }
}
