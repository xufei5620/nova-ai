use std::{collections::HashMap, rc::Rc};

use gpui_kit::{
    component::{
        ActiveTheme as _, Selectable as _,
        button::{Button, ButtonVariants as _},
    },
    prelude::*,
    *,
};
use nova_core::{Backend, Message};
use nova_store::{SessionSummary, Store};

use crate::{
    chat_view::{ChatEvent, ChatView},
    model::SharedConfig,
    settings_view::{SettingsEvent, SettingsView},
};

pub struct Workspace {
    backend: Rc<dyn Backend>,
    store: Store,
    sessions: Vec<SessionSummary>,
    /// 打开过的会话一直保留，切走后回复继续在后台生成。
    chats: HashMap<String, Entity<ChatView>>,
    active: String,
    settings: Entity<SettingsView>,
    show_settings: bool,
    notice: Option<SharedString>,
}

impl Workspace {
    pub fn new(
        backend: Rc<dyn Backend>,
        config: SharedConfig,
        store: Store,
        notice: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = cx.new(|cx| SettingsView::new(store.clone(), config, window, cx));
        cx.subscribe_in(&settings, window, |this, _, event, window, cx| {
            this.show_settings = matches!(event, SettingsEvent::Loaded(false));
            if !this.show_settings {
                this.focus_chat(window, cx);
            }
            cx.notify();
        })
        .detach();
        let mut this = Self {
            backend,
            store,
            sessions: Vec::new(),
            chats: HashMap::new(),
            active: String::new(),
            settings,
            show_settings: false,
            notice: notice.map(Into::into),
        };
        this.new_chat(window, cx);
        this.load_sessions(cx);
        this
    }

    fn load_sessions(&self, cx: &mut Context<Self>) {
        let sessions = self.store.sessions();
        cx.spawn(async move |this, cx| {
            let Ok(result) = sessions.await else { return };
            let _ = this.update(cx, |this, cx| {
                match result {
                    // 读取期间用户可能已经发了消息，保留已有的条目。
                    Ok(loaded) => {
                        for session in loaded {
                            if this.sessions.iter().all(|s| s.id != session.id) {
                                this.sessions.push(session);
                            }
                        }
                    }
                    Err(error) => this.notice = Some(format!("读不出历史会话：{error}").into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 已经在一个还没发过消息的新会话里，就不再新建。
        let unused = !self.active.is_empty() && self.sessions.iter().all(|s| s.id != self.active);
        if unused {
            self.show_settings = false;
            self.focus_chat(window, cx);
            cx.notify();
            return;
        }
        self.show_chat(uuid::Uuid::new_v4().to_string(), Vec::new(), window, cx);
    }

    fn show_chat(
        &mut self,
        id: String,
        messages: Vec<Message>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (backend, store) = (self.backend.clone(), self.store.clone());
        let chat = cx.new(|cx| ChatView::new(id.clone(), messages, backend, store, window, cx));
        cx.subscribe(&chat, Self::on_chat_event).detach();
        self.chats.insert(id.clone(), chat);
        self.activate(id, window, cx);
    }

    fn activate(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.active = id;
        self.show_settings = false;
        self.focus_chat(window, cx);
        cx.notify();
    }

    fn focus_chat(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(chat) = self.chats.get(&self.active) {
            chat.update(cx, |chat, cx| chat.focus_input(window, cx));
        }
    }

    fn open_session(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.chats.contains_key(&id) {
            self.activate(id, window, cx);
            return;
        }
        let messages = self.store.messages(&id);
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = messages.await else { return };
            let _ = this.update_in(cx, |this, window, cx| match result {
                // 连点两次时第二次直接切换，不覆盖已打开的会话。
                Ok(_) if this.chats.contains_key(&id) => this.activate(id, window, cx),
                Ok(messages) => this.show_chat(id, messages, window, cx),
                Err(error) => {
                    this.notice = Some(format!("打不开这个会话：{error}").into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn on_chat_event(&mut self, _: Entity<ChatView>, event: &ChatEvent, cx: &mut Context<Self>) {
        match event {
            ChatEvent::Sent(session) => {
                self.sessions.retain(|s| s.id != session.id);
                self.sessions.insert(0, session.clone());
            }
            ChatEvent::SaveFailed(error) => {
                self.notice = Some(format!("对话没有保存成功：{error}").into());
            }
        }
        cx.notify();
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sessions =
            self.sessions.iter().enumerate().map(|(index, session)| {
                let id = session.id.clone();
                Button::new(("session", index))
                    .ghost()
                    .w_full()
                    .justify_start()
                    .selected(!self.show_settings && session.id == self.active)
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .child(SharedString::from(session.title.clone())),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_session(id.clone(), window, cx)
                    }))
            });
        let sidebar = div()
            .w(px(240.))
            .flex_none()
            .h_full()
            .p_2()
            .flex()
            .flex_col()
            .gap_2()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("new-chat")
                    .w_full()
                    .label("新对话")
                    .on_click(cx.listener(|this, _, window, cx| this.new_chat(window, cx))),
            )
            .child(
                div()
                    .id("sessions")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(sessions),
            )
            .child(
                Button::new("settings")
                    .ghost()
                    .w_full()
                    .label("设置")
                    .selected(self.show_settings)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_settings = true;
                        cx.notify();
                    })),
            );
        let content = match self.chats.get(&self.active) {
            Some(chat) if !self.show_settings => chat.clone().into_any_element(),
            _ => self.settings.clone().into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(sidebar)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .children(self.notice.clone().map(|notice| {
                        div()
                            .px_4()
                            .py_2()
                            .text_sm()
                            .text_color(cx.theme().danger)
                            .child(notice)
                    }))
                    .child(div().flex_1().min_h_0().child(content)),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::{rc::Rc, time::Duration};

    use gpui_kit::{AnyWindowHandle, AppContext as _};
    use gpui_kit::{Entity, TestAppContext, WindowHandle, base::Root, test::TestWindowExt as _};
    use nova_core::{DemoBackend, Message};
    use nova_store::{SessionSummary, Store};

    use super::Workspace;

    fn open(store: Store, cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<Workspace>) {
        cx.update(gpui_kit::init);
        let backend = Rc::new(DemoBackend {
            sections: 0,
            chars_per_chunk: 100,
            interval: Duration::ZERO,
        });
        let mut view = None;
        let window = cx.add_window(|window, cx| {
            let workspace =
                cx.new(|cx| Workspace::new(backend, Default::default(), store, None, window, cx));
            view = Some(workspace.clone());
            Root::new(workspace, window, cx)
        });
        (window, view.unwrap())
    }

    /// 存储在真实线程上执行，等到条件成立为止。
    fn wait(cx: &mut TestAppContext, mut done: impl FnMut(&mut TestAppContext) -> bool) {
        for _ in 0..200 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("等待超时");
    }

    fn click(window: AnyWindowHandle, id: impl Into<gpui_kit::ElementId>, cx: &mut TestAppContext) {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn reopens_saved_sessions(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let store = Store::in_memory().unwrap();
        drop(store.create_session(SessionSummary {
            id: "a".into(),
            title: "旧会话".into(),
        }));
        drop(store.save_message("a", 0, &Message::user("你好")));
        let (window, view) = open(store, cx);
        wait(cx, |cx| {
            view.read_with(cx, |view, _| view.sessions.len() == 1)
        });

        click(window.into(), ("session", 0usize), cx);
        wait(cx, |cx| view.read_with(cx, |view, _| view.active == "a"));
        view.read_with(cx, |view, _| assert!(!view.show_settings));

        click(window.into(), "new-chat", cx);
        let fresh = view.read_with(cx, |view, _| view.active.clone());
        assert_ne!(fresh, "a");
        click(window.into(), "new-chat", cx);
        view.read_with(cx, |view, _| {
            assert_eq!(view.active, fresh, "空会话不重复新建")
        });
    }
}
