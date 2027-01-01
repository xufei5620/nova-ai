use std::{collections::HashMap, path::PathBuf, rc::Rc, sync::Arc};

use gpui_kit::{
    component::{
        ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        dialog::{DialogAction, DialogFooter},
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    },
    prelude::*,
    *,
};
use nova_agents::AgentKind;
use nova_core::{Backend, Message, tr};
use nova_store::{AgentRecord, SessionSummary, Store};

use crate::{
    agent::{AgentEventKind, AgentHost, AgentView, Restored, Services, brand_icon},
    chat_view::{ChatEvent, ChatView},
    model::SharedModels,
    settings_view::{SettingsEvent, SettingsView},
    update::{self, UpdatesEvent},
};

fn search_label() -> &'static str {
    tr("搜索对话", "Search chats")
}

pub struct Workspace {
    backend: Rc<dyn Backend>,
    store: Store,
    sessions: Vec<SessionSummary>,
    search: Entity<InputState>,
    /// 搜索结果。没有搜索词时为空，显示全部会话。
    found: Option<Vec<SessionSummary>>,
    /// 打开过的会话一直保留，切走后回复继续在后台生成。
    chats: HashMap<String, Entity<ChatView>>,
    agent_host: Arc<dyn AgentHost>,
    /// 打开过的智能体会话，同样一直保留。
    agents: HashMap<String, Entity<AgentView>>,
    /// 哪些会话属于智能体，以及它们的设置。
    agent_records: HashMap<String, AgentRecord>,
    active: String,
    settings: Entity<SettingsView>,
    models: SharedModels,
    show_settings: bool,
    notice: Option<SharedString>,
}

impl Workspace {
    pub fn new(
        backend: Rc<dyn Backend>,
        models: SharedModels,
        agent_host: Arc<dyn AgentHost>,
        store: Store,
        notice: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = cx.new(|cx| SettingsView::new(store.clone(), models.clone(), window, cx));
        cx.subscribe_in(&settings, window, |this, _, event, window, cx| {
            match event {
                SettingsEvent::LanguageChanged => return this.language_changed(window, cx),
                SettingsEvent::ModelsListed => return cx.notify(),
                SettingsEvent::AgentServiceChanged => return this.refresh_agents(cx),
                SettingsEvent::Loaded(_) | SettingsEvent::Saved => this.refresh_agents(cx),
            }
            // 智能体任务不需要 API 密钥，已经打开时不跳到设置页。
            this.show_settings = matches!(event, SettingsEvent::Loaded(false))
                && !this.agents.contains_key(&this.active);
            if !this.show_settings {
                this.focus_chat(window, cx);
            }
            cx.notify();
        })
        .detach();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(search_label()));
        cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.run_search(cx);
            }
        })
        .detach();
        if let Some(updates) = update::get(cx) {
            cx.observe(&updates, |_, _, cx| cx.notify()).detach();
            cx.subscribe_in(&updates, window, |this, _, event, window, cx| match event {
                UpdatesEvent::RestartRequested => this.restart_to_update(window, cx),
                UpdatesEvent::Failed => {
                    this.show_settings = true;
                    cx.notify();
                }
                UpdatesEvent::Idle => this.update_while_idle(window, cx),
            })
            .detach();
        }
        let mut this = Self {
            search,
            found: None,
            backend,
            store,
            sessions: Vec::new(),
            chats: HashMap::new(),
            agent_host,
            agents: HashMap::new(),
            agent_records: HashMap::new(),
            active: String::new(),
            settings,
            models,
            show_settings: false,
            notice: notice.map(Into::into),
        };
        this.new_chat(window, cx);
        this.load_sessions(cx);
        this
    }

    /// 有回复正在生成，或者智能体任务还没结束。这时重启会中断它们。
    fn is_busy(&self, cx: &App) -> bool {
        self.chats.values().any(|chat| chat.read(cx).is_running())
            || self
                .agents
                .values()
                .any(|agent| agent.read(cx).is_running())
    }

    /// 有没发出去的内容，重启后就没有了。
    fn has_draft(&self, cx: &App) -> bool {
        self.chats.values().any(|chat| chat.read(cx).has_draft(cx))
            || self
                .agents
                .values()
                .any(|agent| agent.read(cx).has_draft(cx))
    }

    fn restart_to_update(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy(cx) {
            window.open_alert_dialog(cx, |alert, _, _| {
                alert
                    .title(tr("还有任务在运行", "Work is still running"))
                    .description(tr(
                        "等它结束后再点更新按钮。你也可以不管它，下次打开 Nova AI 时会自动装上新版本。",
                        "Restart once it has finished, or leave it: the update installs the next time you open Nova AI.",
                    ))
                    .ok_text(tr("知道了", "OK"))
            });
        } else if self.has_draft(cx) {
            window.open_alert_dialog(cx, |alert, _, _| {
                alert
                    .title(tr("现在重启更新？", "Restart now?"))
                    .description(tr(
                        "输入框里还有没发送的内容，重启后会丢失。",
                        "You have an unsent message. Restarting will discard it.",
                    ))
                    .show_cancel(true)
                    .cancel_text(tr("取消", "Cancel"))
                    .ok_text(tr("重启更新", "Restart to update"))
                    .on_ok(|_, _, cx| {
                        Self::restart(false, cx);
                        true
                    })
            });
        } else {
            Self::restart(false, cx);
        }
    }

    /// 没人在用电脑时更新。只要有一点没做完的事就等下次。
    fn update_while_idle(&self, window: &mut Window, cx: &mut Context<Self>) {
        let unfinished = self.is_busy(cx)
            || self.has_draft(cx)
            || self.show_settings
            || window.has_active_dialog(cx);
        if !unfinished {
            Self::restart(!window.is_window_active(), cx);
        }
    }

    fn restart(minimized: bool, cx: &mut App) {
        if let Some(updates) = update::get(cx) {
            updates.update(cx, |updates, cx| updates.restart(minimized, cx));
        }
    }

    fn refresh_agents(&self, cx: &mut Context<Self>) {
        for agent in self.agents.values() {
            agent.update(cx, |agent, cx| agent.settings_changed(cx));
        }
    }

    fn language_changed(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |input, cx| {
            input.set_placeholder(search_label(), window, cx)
        });
        for chat in self.chats.values() {
            chat.update(cx, |chat, cx| chat.language_changed(window, cx));
        }
        for agent in self.agents.values() {
            agent.update(cx, |agent, cx| agent.language_changed(window, cx));
        }
        cx.notify();
    }

    /// 当前模型，点开可以换成其他已配置的提供商和它们的模型。
    fn model_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let models = self.models.borrow();
        let active = models.active;
        let current = models.ready.get(&active);
        let label = match current {
            Some(config) => format!("{} · {}", active.label(), config.model()),
            None => tr("还没有配置模型", "No model set up").to_string(),
        };
        let choices: Vec<_> = models
            .ready
            .iter()
            .map(|(provider, config)| {
                let mut names = models.available.get(provider).cloned().unwrap_or_default();
                let chosen = config.model().to_string();
                if !names.contains(&chosen) {
                    names.insert(0, chosen.clone());
                }
                (*provider, chosen, Rc::new(names))
            })
            .collect();
        let this = cx.weak_entity();
        Button::new("model")
            .ghost()
            .when(current.is_some(), |button| button.icon(active.icon()))
            .label(label)
            .dropdown_caret(true)
            .dropdown_menu(move |menu, window, cx| {
                let mut menu = menu;
                for (provider, chosen, names) in &choices {
                    let (provider, names) = (*provider, names.clone());
                    let checked = (provider == active).then(|| chosen.clone());
                    let choose = this.clone();
                    let list = move |menu: PopupMenu| {
                        names.iter().fold(menu, |menu, name| {
                            let (this, model) = (choose.clone(), name.clone());
                            menu.item(
                                PopupMenuItem::new(name.clone())
                                    .checked(checked.as_ref() == Some(name))
                                    .on_click(move |_, window, cx| {
                                        let _ = this.update(cx, |this, cx| {
                                            this.settings.update(cx, |settings, cx| {
                                                settings.choose(provider, &model, window, cx)
                                            });
                                            cx.notify();
                                        });
                                    }),
                            )
                        })
                    };
                    menu = menu.submenu_with_icon(
                        Some(provider.icon()),
                        provider.label(),
                        window,
                        cx,
                        move |menu, _, _| list(menu.scrollable(true).max_h(px(360.))),
                    );
                }
                let this = this.clone();
                menu.item(
                    PopupMenuItem::new(tr("设置模型…", "Model settings…")).on_click(
                        move |_, _, cx| {
                            let _ = this.update(cx, |this, cx| {
                                this.show_settings = true;
                                cx.notify();
                            });
                        },
                    ),
                )
            })
    }

    fn load_sessions(&self, cx: &mut Context<Self>) {
        let records = self.store.agent_records();
        let sessions = self.store.sessions();
        cx.spawn(async move |this, cx| {
            let records = records.await;
            let Ok(result) = sessions.await else { return };
            let _ = this.update(cx, |this, cx| {
                // 先认出智能体会话，否则点开时会被当成普通聊天。
                let result = match records {
                    Ok(Ok(records)) => {
                        for (id, record) in records {
                            this.agent_records.entry(id).or_insert(record);
                        }
                        result
                    }
                    Ok(Err(error)) => Err(error),
                    Err(_) => return,
                };
                match result {
                    // 读取期间用户可能已经发了消息，保留已有的条目。
                    Ok(loaded) => {
                        for session in loaded {
                            if this.sessions.iter().all(|s| s.id != session.id) {
                                this.sessions.push(session);
                            }
                        }
                    }
                    Err(error) => {
                        this.notice = Some(
                            format!(
                                "{}: {error}",
                                tr("读不出历史会话", "Cannot read past chats")
                            )
                            .into(),
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_string();
        if query.is_empty() {
            self.found = None;
            cx.notify();
            return;
        }
        let found = self.store.search(&query);
        cx.spawn(async move |this, cx| {
            let Ok(result) = found.await else { return };
            let _ = this.update(cx, |this, cx| {
                // 等结果时搜索词可能又变了，旧结果不再显示。
                if this.search.read(cx).value().trim() != query {
                    return;
                }
                match result {
                    Ok(found) => this.found = Some(found),
                    Err(error) => {
                        this.notice =
                            Some(format!("{}: {error}", tr("搜索失败", "Search failed")).into())
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn rename(&mut self, id: &str, title: String, cx: &mut Context<Self>) {
        for list in [Some(&mut self.sessions), self.found.as_mut()]
            .into_iter()
            .flatten()
        {
            if let Some(session) = list.iter_mut().find(|s| s.id == id) {
                session.title = title.clone();
            }
        }
        drop(self.store.rename_session(id, title));
        cx.notify();
    }

    fn delete(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        // 先停止生成并移除界面，之后不会再有写入；删除排在已提交的写入后面。
        if let Some(chat) = self.chats.remove(id) {
            chat.update(cx, |chat, cx| chat.stop(cx));
        }
        if let Some(agent) = self.agents.remove(id) {
            agent.update(cx, |agent, cx| agent.close(cx));
        } else if self.agent_records.contains_key(id) {
            let store = self.agent_host.snapshots().join(id);
            cx.background_spawn(async move {
                let _ = nova_agents::Snapshot::remove(&store);
            })
            .detach();
        }
        self.agent_records.remove(id);
        self.sessions.retain(|s| s.id != id);
        if let Some(found) = &mut self.found {
            found.retain(|s| s.id != id);
        }
        drop(self.store.delete_session(id));
        if self.active == id {
            self.active.clear();
            self.new_chat(window, cx);
        }
        cx.notify();
    }

    fn open_rename_dialog(
        this: &WeakEntity<Self>,
        session: &SessionSummary,
        window: &mut Window,
        cx: &mut App,
    ) {
        let title = session.title.clone();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(title));
        let (this, id) = (this.clone(), session.id.clone());
        let focus = input.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let (this, id, value) = (this.clone(), id.clone(), input.clone());
            dialog
                .title(tr("重命名对话", "Rename chat"))
                .child(
                    Input::new(&input)
                        .id("title")
                        .aria_label(tr("对话名称", "Chat name")),
                )
                .footer(
                    DialogFooter::new().child(
                        DialogAction::new().child(
                            Button::new("confirm-rename")
                                .primary()
                                .label(tr("保存", "Save")),
                        ),
                    ),
                )
                .on_ok(move |_, _, cx| {
                    let title = value.read(cx).value().trim().to_string();
                    if title.is_empty() {
                        return false;
                    }
                    let _ = this.update(cx, |this, cx| this.rename(&id, title, cx));
                    true
                })
        });
        focus.update(cx, |input, cx| input.focus(window, cx));
    }

    fn open_delete_dialog(
        this: &WeakEntity<Self>,
        session: &SessionSummary,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (this, session) = (this.clone(), session.clone());
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (this, id) = (this.clone(), session.id.clone());
            alert
                .title(tr("删除这个对话？", "Delete this chat?"))
                .description(format!(
                    "“{}”{}",
                    session.title,
                    tr("会被永久删除，无法恢复。", " will be permanently deleted.")
                ))
                .show_cancel(true)
                .cancel_text(tr("取消", "Cancel"))
                .ok_text(tr("删除", "Delete"))
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| this.delete(&id, window, cx));
                    true
                })
        });
    }

    fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 已经在一个还没发过消息的新会话里，就不再新建。
        if let Some(id) = self.unused(self.chats.keys()) {
            self.activate(id, window, cx);
            return;
        }
        self.show_chat(uuid::Uuid::new_v4().to_string(), Vec::new(), window, cx);
    }

    /// 还没发过消息的会话。
    fn unused<'a>(&self, mut open: impl Iterator<Item = &'a String>) -> Option<String> {
        open.find(|id| self.sessions.iter().all(|s| s.id != **id))
            .cloned()
    }

    fn new_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.unused(self.agents.keys()) {
            self.activate(id, window, cx);
            return;
        }
        self.show_agent(uuid::Uuid::new_v4().to_string(), None, window, cx);
    }

    fn show_agent(
        &mut self,
        id: String,
        restored: Option<Restored>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut recent: Vec<PathBuf> = Vec::new();
        let records = self.sessions.iter();
        for record in records.filter_map(|session| self.agent_records.get(&session.id)) {
            let path = PathBuf::from(&record.cwd);
            if !recent.contains(&path) {
                recent.push(path);
            }
        }
        let services = Services {
            host: self.agent_host.clone(),
            models: self.models.clone(),
            store: self.store.clone(),
        };
        let agent = cx.new(|cx| AgentView::new(id.clone(), services, recent, restored, window, cx));
        let key = id.clone();
        cx.subscribe(&agent, move |this, _, event, cx| {
            this.on_agent_event(&key, event, cx)
        })
        .detach();
        self.agents.insert(id.clone(), agent);
        self.activate(id, window, cx);
    }

    fn on_agent_event(&mut self, id: &str, event: &AgentEventKind, cx: &mut Context<Self>) {
        match event {
            AgentEventKind::Sent(session) => self.move_to_top(session),
            AgentEventKind::Record(record) => {
                self.agent_records.insert(id.into(), record.clone());
            }
            AgentEventKind::Approval => {}
            AgentEventKind::SaveFailed(error) => self.save_failed(error),
        }
        cx.notify();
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
        if let Some(agent) = self.agents.get(&self.active) {
            agent.update(cx, |agent, cx| agent.focus_input(window, cx));
        }
    }

    fn open_session(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_open(&id) {
            self.activate(id, window, cx);
            return;
        }
        if let Some(record) = self.agent_records.get(&id).cloned() {
            self.open_agent(id, record, window, cx);
            return;
        }
        let messages = self.store.messages(&id);
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = messages.await else { return };
            let _ = this.update_in(cx, |this, window, cx| match result {
                // 连点两次时第二次直接切换，不覆盖已打开的会话。
                Ok(_) if this.is_open(&id) => this.activate(id, window, cx),
                Ok(messages) => this.show_chat(id, messages, window, cx),
                Err(error) => this.open_failed(&error.to_string(), cx),
            });
        })
        .detach();
    }

    fn is_open(&self, id: &str) -> bool {
        self.chats.contains_key(id) || self.agents.contains_key(id)
    }

    fn open_failed(&mut self, error: &str, cx: &mut Context<Self>) {
        let title = tr("打不开这个会话", "Cannot open this chat");
        self.notice = Some(format!("{title}: {error}").into());
        cx.notify();
    }

    fn open_agent(
        &mut self,
        id: String,
        record: AgentRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(kind) = AgentKind::from_key(&record.agent) else {
            self.open_failed(&record.agent, cx);
            return;
        };
        let entries = self.store.agent_entries(&id);
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = entries.await else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.is_open(&id) {
                    this.activate(id, window, cx);
                    return;
                }
                let entries = result.map_err(|error| error.to_string()).and_then(|rows| {
                    rows.iter()
                        .map(|row| serde_json::from_str(row).map_err(|e| e.to_string()))
                        .collect()
                });
                match entries {
                    Ok(entries) => {
                        let restored = Restored {
                            kind,
                            record,
                            entries,
                        };
                        this.show_agent(id, Some(restored), window, cx);
                    }
                    Err(error) => this.open_failed(&error, cx),
                }
            });
        })
        .detach();
    }

    /// 已有的会话只移到最前，保留用户改过的名字。
    fn move_to_top(&mut self, session: &SessionSummary) {
        let known = self.sessions.iter().position(|s| s.id == session.id);
        let entry = known.map(|index| self.sessions.remove(index));
        self.sessions
            .insert(0, entry.unwrap_or_else(|| session.clone()));
    }

    fn save_failed(&mut self, error: &str) {
        let title = tr("对话没有保存成功", "The chat was not saved");
        self.notice = Some(format!("{title}: {error}").into());
    }

    fn on_chat_event(&mut self, _: Entity<ChatView>, event: &ChatEvent, cx: &mut Context<Self>) {
        match event {
            ChatEvent::Sent(session) => self.move_to_top(session),
            ChatEvent::SaveFailed(error) => self.save_failed(error),
        }
        cx.notify();
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let listed = self.found.as_ref().unwrap_or(&self.sessions);
        let empty = self.found.is_some() && listed.is_empty();
        let sessions: Vec<_> = listed
            .iter()
            .enumerate()
            .map(|(index, session)| {
                let id = session.id.clone();
                let (this, menu_session) = (cx.weak_entity(), session.clone());
                let record = self.agent_records.get(&id);
                let agent_icon = record.map(|record| {
                    AgentKind::from_key(&record.agent)
                        .map_or_else(|| Icon::new(IconName::Bot), brand_icon)
                        .small()
                });
                let waiting = self
                    .agents
                    .get(&id)
                    .is_some_and(|agent| agent.read(cx).needs_approval());
                div()
                    .flex()
                    .items_center()
                    .child(
                        Button::new(("session", index))
                            .ghost()
                            .flex_1()
                            .min_w_0()
                            .justify_start()
                            .selected(!self.show_settings && session.id == self.active)
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .children(agent_icon)
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .child(SharedString::from(session.title.clone())),
                                    )
                                    .children(waiting.then(|| {
                                        div()
                                            .flex_none()
                                            .text_xs()
                                            .text_color(cx.theme().warning)
                                            .child(tr("待批准", "Waiting"))
                                    })),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_session(id.clone(), window, cx)
                            })),
                    )
                    .child(
                        Button::new(("session-menu", index))
                            .ghost()
                            .icon(IconName::Ellipsis)
                            .tooltip(tr("更多操作", "More"))
                            .dropdown_menu(move |menu, _, _| {
                                let (rename, delete) = (this.clone(), this.clone());
                                let (to_rename, to_delete) =
                                    (menu_session.clone(), menu_session.clone());
                                menu.item(PopupMenuItem::new(tr("重命名", "Rename")).on_click(
                                    move |_, window, cx| {
                                        Self::open_rename_dialog(&rename, &to_rename, window, cx)
                                    },
                                ))
                                .item(
                                    PopupMenuItem::new(tr("删除", "Delete")).on_click(
                                        move |_, window, cx| {
                                            Self::open_delete_dialog(
                                                &delete, &to_delete, window, cx,
                                            )
                                        },
                                    ),
                                )
                            }),
                    )
            })
            .collect();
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
                    .label(tr("新对话", "New chat"))
                    .on_click(cx.listener(|this, _, window, cx| this.new_chat(window, cx))),
            )
            .child(
                Button::new("new-agent")
                    .w_full()
                    .label(tr("新智能体任务", "New agent task"))
                    .on_click(cx.listener(|this, _, window, cx| this.new_agent(window, cx))),
            )
            .child(
                Input::new(&self.search)
                    .id("search")
                    .cleanable(true)
                    .aria_label(search_label()),
            )
            .children(empty.then(|| {
                div()
                    .px_3()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr("没有找到", "Nothing found"))
            }))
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
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new("settings")
                            .ghost()
                            .flex_1()
                            .label(tr("设置", "Settings"))
                            .selected(self.show_settings)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_settings = true;
                                cx.notify();
                            })),
                    )
                    .children(update::sidebar_button(cx)),
            );
        let content = match (self.chats.get(&self.active), self.agents.get(&self.active)) {
            _ if self.show_settings => self.settings.clone().into_any_element(),
            (Some(chat), _) => chat.clone().into_any_element(),
            (None, Some(agent)) => agent.clone().into_any_element(),
            (None, None) => self.settings.clone().into_any_element(),
        };
        let show_models = !self.show_settings && self.chats.contains_key(&self.active);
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
                    .children(update::blocked(cx).then(|| {
                        div()
                            .px_4()
                            .py_2()
                            .text_sm()
                            .text_color(cx.theme().danger)
                            .child(tr(
                                "这个版本太旧，要更新后才能继续发消息。新版本已经下载好，点左下角的更新按钮。已有的对话仍然可以查看。",
                                "This version is too old to send messages. The update is ready: use the update button at the bottom left. You can still read your chats.",
                            ))
                    }))
                    .children(self.notice.clone().map(|notice| {
                        div()
                            .px_4()
                            .py_2()
                            .text_sm()
                            .text_color(cx.theme().danger)
                            .child(notice)
                    }))
                    .children(
                        show_models.then(|| div().px_2().pt_2().flex().child(self.model_menu(cx))),
                    )
                    .child(div().flex_1().min_h_0().child(content)),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::{rc::Rc, time::Duration};

    use gpui_kit::{AnyWindowHandle, AppContext as _, component::WindowExt as _};
    use gpui_kit::{Entity, TestAppContext, WindowHandle, base::Root, test::TestWindowExt as _};
    use nova_core::{DemoBackend, Message};
    use nova_store::{AgentRecord, SessionSummary, Store};

    use super::Workspace;
    use crate::agent::{AgentView, DemoHost};

    fn open(store: Store, cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<Workspace>) {
        cx.update(gpui_kit::init);
        let backend = Rc::new(DemoBackend {
            sections: 0,
            chars_per_chunk: 100,
            interval: Duration::ZERO,
        });
        let mut view = None;
        let window = cx.add_window(|window, cx| {
            let workspace = cx.new(|cx| {
                let host = DemoHost::shared(&std::env::temp_dir().join("nova-workspace"));
                Workspace::new(backend, Default::default(), host, store, None, window, cx)
            });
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
    /// 有回复在生成时不重启，结束后才真的去更新。
    #[gpui_kit::test]
    fn does_not_restart_to_update_while_replying(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let store = Store::in_memory().unwrap();
        cx.update(|cx| crate::update::tests::init_ready(store.clone(), cx));
        let (window, view) = open(store, cx);
        wait(cx, |cx| view.read_with(cx, |view, _| view.show_settings));
        let chat = view.read_with(cx, |view, _| view.chats[&view.active].clone());

        cx.update_window(window.into(), |_, window, cx| {
            chat.update(cx, |chat, cx| chat.send_text("你好", window, cx));
        })
        .unwrap();
        view.read_with(cx, |view, cx| assert!(view.is_busy(cx)));
        click(window.into(), "sidebar-update", cx);
        cx.update(|cx| assert_eq!(crate::update::tests::problem(cx), None));

        chat.update(cx, |chat, cx| chat.stop(cx));
        cx.update_window(window.into(), |_, window, cx| {
            assert!(window.has_active_dialog(cx));
            window.close_dialog(cx);
        })
        .unwrap();
        cx.run_until_parked();
        click(window.into(), "sidebar-update", cx);
        // 测试程序不是安装出来的，更新程序启动不了，应当提示而不是退出。
        wait(cx, |cx| {
            cx.update(|cx| crate::update::tests::problem(cx).is_some())
        });
    }

    #[gpui_kit::test]
    fn searches_renames_and_deletes(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let store = Store::in_memory().unwrap();
        for id in ["a", "b"] {
            drop(store.create_session(SessionSummary {
                id: id.into(),
                title: format!("会话 {id}"),
            }));
            drop(store.save_message(id, 0, &Message::user(format!("内容 {id}"))));
        }
        let (window, view) = open(store.clone(), cx);
        wait(cx, |cx| {
            view.read_with(cx, |view, _| view.sessions.len() == 2)
        });
        let search = |text: &str, cx: &mut TestAppContext| {
            let text = text.to_string();
            cx.update_window(window.into(), |_, window, cx| {
                let input = view.read(cx).search.clone();
                input.update(cx, |input, cx| input.set_value(text, window, cx));
                view.update(cx, |view, cx| view.run_search(cx));
            })
            .unwrap();
        };
        search("内容 a", cx);
        wait(cx, |cx| {
            view.read_with(cx, |view, _| {
                view.found.as_ref().is_some_and(|found| found.len() == 1)
            })
        });
        view.update(cx, |view, cx| view.rename("a", "新名字".into(), cx));
        view.read_with(cx, |view, _| {
            assert_eq!(view.found.as_ref().unwrap()[0].title, "新名字");
        });
        search("", cx);
        view.read_with(cx, |view, _| assert!(view.found.is_none()));

        click(window.into(), ("session", 1usize), cx);
        wait(cx, |cx| view.read_with(cx, |view, _| view.active == "a"));
        cx.update_window(window.into(), |_, window, cx| {
            view.update(cx, |view, cx| view.delete("a", window, cx));
        })
        .unwrap();
        view.read_with(cx, |view, _| {
            assert_ne!(view.active, "a");
            assert!(view.chats.contains_key(&view.active));
            assert_eq!(view.sessions.len(), 1);
        });
        let left = futures_executor::block_on(store.sessions())
            .unwrap()
            .unwrap();
        assert_eq!(left.len(), 1);
    }

    #[gpui_kit::test]
    fn runs_and_reopens_an_agent_task(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = std::env::temp_dir().join(format!("nova-task-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::in_memory().unwrap();
        // 之前用过的文件夹会自动选中。
        drop(store.create_session(SessionSummary {
            id: "old".into(),
            title: "旧任务".into(),
        }));
        drop(store.save_agent_record(
            "old",
            AgentRecord {
                agent: "claude".into(),
                cwd: dir.to_string_lossy().into_owned(),
                remote: None,
                baseline: None,
            },
        ));
        let (window, view) = open(store.clone(), cx);
        wait(cx, |cx| {
            view.read_with(cx, |view, _| view.sessions.len() == 1)
        });

        click(window.into(), "new-agent", cx);
        let id = view.read_with(cx, |view, _| view.active.clone());
        let agent = view.read_with(cx, |view, _| view.agents[&id].clone());
        let tick = |cx: &mut TestAppContext| {
            cx.executor().advance_clock(Duration::from_millis(50));
        };
        wait(cx, |cx| {
            tick(cx);
            agent.update(cx, |agent, cx| agent.submit("写文件".into(), cx))
        });
        for _ in 0..2 {
            wait(cx, |cx| {
                tick(cx);
                agent.read_with(cx, |agent, _| agent.needs_approval())
            });
            view.read_with(cx, |view, cx| {
                assert!(view.is_busy(cx), "等审批时不能重启更新")
            });
            click(window.into(), ("permission", 0usize), cx);
        }
        assert_eq!(
            std::fs::read_to_string(dir.join("nova-demo.txt")).unwrap(),
            "写文件\n"
        );
        wait(cx, |cx| {
            tick(cx);
            agent.read_with(cx, |agent, _| !agent.is_running())
        });

        // 从存储重新打开后仍是智能体会话，内容也在。
        cx.run_until_parked();
        let (window, view) = open(store, cx);
        wait(cx, |cx| {
            view.read_with(cx, |view, _| view.sessions.len() == 2)
        });
        click(window.into(), ("session", 0usize), cx);
        wait(cx, |cx| {
            view.read_with(cx, |view, _| view.agents.contains_key(&id))
        });
        let count = |agent: &gpui_kit::Entity<AgentView>, cx: &mut TestAppContext| {
            agent.read_with(cx, |agent, _| agent.entry_count())
        };
        let reopened = view.read_with(cx, |view, _| view.agents[&id].clone());
        assert_eq!(count(&reopened, cx), count(&agent, cx));
        // 后台可能还在对比文件夹，Windows 上这时删不掉。
        let _ = std::fs::remove_dir_all(&dir);
    }
}
