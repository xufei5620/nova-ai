mod selection;
mod sidebar;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use gpui_kit::{
    component::{
        ActiveTheme as _, WindowExt as _,
        button::ButtonVariant,
        input::{InputEvent, InputState},
        notification::Notification,
    },
    prelude::*,
    *,
};
use nova_agents::AgentKind;
use nova_core::{Attachment, Backend, Message, tr};
use nova_store::{AgentRecord, Project, SessionSummary, Store, WorkKind};

use self::sidebar::Sidebar;
use crate::{
    agent::{AgentEventKind, AgentHost, AgentView, Downloads, Restored},
    chat_view::{ChatEvent, ChatView, Projects},
    composer::{folder_project, is_folder},
    model::SharedModels,
    model_menu::ModelMenu,
    settings_view::{SettingsEvent, SettingsView},
    side_panel::{self, SideChats},
    studio::{Studio, StudioEvent, Works, WorksEvent, title_of},
    update::{self, UpdatesEvent},
    window_place,
};

fn search_label() -> &'static str {
    tr("搜索对话", "Search chats")
}

/// 左侧栏右边显示什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    /// 当前的会话。
    Session,
    Settings,
    /// 图片或视频页面。
    Studio(WorkKind),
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
    page: Page,
    works: Entity<Works>,
    images: Entity<Studio>,
    videos: Entity<Studio>,
    sidebar: Sidebar,
    /// 从项目里新建、还没发过消息的会话，和它们的项目。
    planned: HashMap<String, String>,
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
                SettingsEvent::Loaded(_) | SettingsEvent::Saved => {}
            }
            // 密钥有了，上次没等到的视频可以接着取。
            this.works.update(cx, |works, cx| works.resume(cx));
            // 智能体任务不需要 API 密钥，已经打开时不跳到设置页。
            let unset = matches!(event, SettingsEvent::Loaded(false))
                && !this.agents.contains_key(&this.active);
            this.page = if unset { Page::Settings } else { Page::Session };
            if !unset {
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
                    this.page = Page::Settings;
                    cx.notify();
                }
                UpdatesEvent::Idle => this.update_while_idle(window, cx),
            })
            .detach();
        }
        let folder = agent_host.snapshots().with_file_name("works");
        let works = cx.new(|cx| Works::new(store.clone(), folder, models.clone(), cx));
        cx.observe(&works, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(&works, window, Self::on_work_done).detach();
        let mut studio = |kind| {
            let menu = Self::model_menu(&models, cx);
            let (works, store) = (works.clone(), store.clone());
            let studio = cx.new(|cx| Studio::new(kind, works, menu, store, window, cx));
            cx.subscribe_in(&studio, window, |this, _, event, window, cx| match event {
                StudioEvent::MakeVideo(file) => {
                    let file = file.clone();
                    this.show_studio(WorkKind::Video, window, cx);
                    this.videos
                        .update(cx, |videos, cx| videos.start_from(file, window, cx));
                }
                StudioEvent::OpenSettings => {
                    this.page = Page::Settings;
                    cx.notify();
                }
            })
            .detach();
            studio
        };
        let (images, videos) = (studio(WorkKind::Image), studio(WorkKind::Video));
        let mut this = Self {
            works,
            images,
            videos,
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
            page: Page::Session,
            sidebar: Sidebar::default(),
            planned: HashMap::new(),
            notice: notice.map(Into::into),
        };
        let workspace = cx.weak_entity();
        let models = Self::model_menu(&this.models, cx);
        cx.set_global(SideChats {
            backend: this.backend.clone(),
            models,
            use_direct: Rc::new(move |drawing, window, cx| {
                let _ = workspace.update(cx, |this, cx| this.use_direct(drawing, window, cx));
            }),
        });
        this.new_chat(window, cx);
        this.load_sessions(cx);
        window_place::remember(this.store.clone(), window, cx);
        this.cancel_selection_on_escape(cx);
        Downloads::shared(&this.agent_host, &this.store, cx)
            .update(cx, |downloads, cx| downloads.prepare_ahead(cx));
        // 侧边栏里“几分钟前”要跟着时间变。
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(60))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        })
        .detach();
        this
    }

    /// 有回复正在生成，或者智能体任务还没结束。这时重启会中断它们。
    fn is_busy(&self, cx: &App) -> bool {
        self.chats.values().any(|chat| chat.read(cx).is_running())
            || self
                .agents
                .values()
                .any(|agent| agent.read(cx).is_running())
            || self.works.read(cx).would_lose_work()
    }

    fn studio(&self, kind: WorkKind) -> &Entity<Studio> {
        match kind {
            WorkKind::Image => &self.images,
            WorkKind::Video => &self.videos,
        }
    }

    fn show_studio(&mut self, kind: WorkKind, window: &mut Window, cx: &mut Context<Self>) {
        // 已经在这一页时，再点一次回到最外面。
        let again = self.page == Page::Studio(kind);
        self.page = Page::Studio(kind);
        self.studio(kind).clone().update(cx, |studio, cx| {
            if again {
                studio.close(window, cx);
            }
            studio.focus_input(window, cx);
        });
        cx.notify();
    }

    fn open_work(&mut self, kind: WorkKind, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.page = Page::Studio(kind);
        self.studio(kind)
            .clone()
            .update(cx, |studio, cx| studio.open(id, window, cx));
        cx.notify();
    }

    /// 做好时人在别的页面，就提醒一下，点了直接打开。
    fn on_work_done(
        &mut self,
        works: &Entity<Works>,
        event: &WorksEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let WorksEvent::Done(id) = event;
        let Some(work) = works.read(cx).get(id).cloned() else {
            return;
        };
        if self.page == Page::Studio(work.kind) {
            return;
        }
        let title = match work.kind {
            WorkKind::Image => tr("图片做好了", "Your picture is ready"),
            WorkKind::Video => tr("视频做好了", "Your video is ready"),
        };
        let this = cx.weak_entity();
        let note = Notification::success(work.title)
            .title(title)
            .on_click(move |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.open_work(work.kind, &work.id, window, cx)
                });
            });
        window.push_notification(note, cx);
    }

    /// 有没发出去的内容，重启后就没有了。
    fn has_draft(&self, cx: &App) -> bool {
        self.chats.values().any(|chat| chat.read(cx).has_draft(cx))
            || self
                .agents
                .values()
                .any(|agent| agent.read(cx).has_draft(cx))
            || [&self.images, &self.videos]
                .into_iter()
                .any(|studio| studio.read(cx).has_draft(cx))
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
                        "没发送的内容、打开的终端和侧边聊天，重启后都会丢失。",
                        "Unsent messages, open terminals and side chats will be lost.",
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
            || self.settings.read(cx).is_installing(cx)
            || self.has_draft(cx)
            || self.page == Page::Settings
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
        for studio in [&self.images, &self.videos] {
            studio.update(cx, |studio, cx| studio.language_changed(window, cx));
        }
        cx.notify();
    }

    /// 聊天输入框里的模型选择。选中后所有会话都换过去。
    fn model_menu(models: &SharedModels, cx: &mut Context<Self>) -> ModelMenu {
        let (choose, settings) = (cx.weak_entity(), cx.weak_entity());
        let drawing = cx.weak_entity();
        ModelMenu {
            models: models.clone(),
            choose: Rc::new(move |provider, model, window, cx| {
                let _ = choose.update(cx, |this, cx| {
                    this.settings.update(cx, |settings, cx| {
                        settings.choose(provider, model, window, cx)
                    });
                    cx.notify();
                });
            }),
            choose_drawing: Rc::new(move |provider, model, _, cx| {
                let _ = drawing.update(cx, |this, cx| {
                    this.settings
                        .update(cx, |settings, _| settings.choose_drawing(provider, model));
                    cx.notify();
                });
            }),
            open_settings: Rc::new(move |_, cx| {
                let _ = settings.update(cx, |this, cx| {
                    this.page = Page::Settings;
                    cx.notify();
                });
            }),
        }
    }

    fn load_sessions(&self, cx: &mut Context<Self>) {
        let records = self.store.agent_records();
        let sessions = self.store.sessions();
        let (places, projects) = (self.store.places(), self.store.projects());
        let collapsed = self.store.setting(sidebar::COLLAPSED);
        let (closed, sort) = (
            self.store.setting(sidebar::CLOSED),
            self.store.setting(sidebar::SORT),
        );
        cx.spawn(async move |this, cx| {
            let records = records.await;
            let places = places.await.ok().and_then(Result::ok);
            let projects = projects.await.ok().and_then(Result::ok);
            let collapsed = collapsed.await.ok().and_then(Result::ok).flatten();
            let closed = closed.await.ok().and_then(Result::ok).flatten();
            let sort = sort.await.ok().and_then(Result::ok).flatten();
            let Ok(result) = sessions.await else { return };
            let _ = this.update(cx, |this, cx| {
                for (id, place) in places.unwrap_or_default() {
                    this.sidebar.places.entry(id).or_insert(place);
                }
                this.sidebar.projects = projects.unwrap_or_default();
                this.sidebar.collapsed = collapsed.as_deref() == Some("true");
                this.sidebar.closed = closed
                    .iter()
                    .flat_map(|keys| keys.lines())
                    .map(Into::into)
                    .collect();
                this.sidebar.by_name = sort.as_deref() == Some(sidebar::BY_NAME);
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
        let (this, id) = (this.clone(), session.id.clone());
        let title = tr("重命名对话", "Rename chat");
        Self::ask_name(title, session.title.clone(), window, cx, move |name, cx| {
            let _ = this.update(cx, |this, cx| this.rename(&id, name, cx));
        });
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
            self.plan_project(None, cx);
            return;
        }
        self.show_chat(uuid::Uuid::new_v4().to_string(), Vec::new(), window, cx);
    }

    /// 还没发消息的当前对话要放进哪个项目，发出第一条消息时归进去。
    fn plan_project(&mut self, key: Option<String>, cx: &mut Context<Self>) {
        let project = key.as_ref().map(|key| {
            let known = self.project_choices(cx).into_iter().find(|p| p.key == *key);
            known.unwrap_or_else(|| folder_project(Path::new(key)))
        });
        match key {
            Some(key) => self.planned.insert(self.active.clone(), key),
            None => self.planned.remove(&self.active),
        };
        if let Some(chat) = self.chats.get(&self.active) {
            chat.update(cx, |chat, cx| chat.set_project(project, cx));
        }
    }

    /// 最近用的是哪一个，文件夹里还没有人干过活时由它来做。
    fn last_kind(&self, folder: &str) -> AgentKind {
        let records = self.sessions.iter();
        let records: Vec<_> = records
            .filter_map(|session| self.agent_records.get(&session.id))
            .collect();
        let here = records.iter().find(|record| record.cwd == folder);
        here.or_else(|| records.first())
            .and_then(|record| AgentKind::from_key(&record.agent))
            .unwrap_or(AgentKind::Claude)
    }

    /// 新对话页上选了项目。普通聊天看不到电脑上的文件，选文件夹就改由能干活的来做。
    fn choose_place(
        &mut self,
        chat: &Entity<ChatView>,
        project: Option<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let folder = project.as_ref().filter(|project| is_folder(project));
        let kind = folder.map(|project| self.last_kind(&project.key));
        self.plan_project(project.map(|project| project.key), cx);
        if let Some(kind) = kind {
            chat.update(cx, |chat, cx| chat.switch_to(kind, window, cx));
        }
    }

    /// 项目是文件夹时，用上次在那里的 Claude Code 或 Codex；否则新建聊天。
    fn new_in_project(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        if Path::new(key).is_absolute() {
            let kind = self.last_kind(key);
            // 文件夹在创建时确定，所以不用之前开着的空任务。
            let empty = self.unused(self.agents.keys());
            if let Some(id) = empty.filter(|id| !self.agents[id].read(cx).has_draft(cx)) {
                self.agents.remove(&id);
            }
            let id = uuid::Uuid::new_v4().to_string();
            self.show_agent(id, None, Some(key.into()), window, cx);
            self.agents[&self.active].update(cx, |agent, cx| agent.set_kind(kind, cx));
        } else {
            self.new_chat(window, cx);
        }
        self.plan_project(Some(key.into()), cx);
    }

    /// 改由 Claude Code 或 Codex 来做，带上已经输入的内容。
    fn switch_to_agent(
        &mut self,
        kind: AgentKind,
        text: String,
        attachments: Vec<Attachment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self
            .planned
            .remove(&self.active)
            .or_else(|| self.project_of(&self.active));
        // 项目是文件夹时，直接在那里开始。
        let folder = project.as_ref().filter(|key| Path::new(key).is_absolute());
        // 之前开着的空任务可能有没发的内容，不要盖掉。
        let unused = self.unused(self.agents.keys());
        if folder.is_some() || unused.is_some_and(|id| self.agents[&id].read(cx).has_draft(cx)) {
            let id = uuid::Uuid::new_v4().to_string();
            self.show_agent(id, None, folder.map(PathBuf::from), window, cx);
        } else {
            self.new_agent(window, cx);
        }
        self.agents[&self.active].update(cx, |agent, cx| {
            agent.set_kind(kind, cx);
            agent.set_draft(text, attachments, window, cx);
        });
        self.planned
            .extend(project.map(|key| (self.active.clone(), key)));
    }

    /// 改回普通聊天。
    fn switch_to_chat(
        &mut self,
        text: String,
        attachments: Vec<Attachment>,
        files: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 普通聊天看不到文件，不留在文件夹里，免得让人误会。
        let project = self.planned.remove(&self.active);
        let project = project.filter(|key| !Path::new(key).is_absolute());
        self.new_chat(window, cx);
        self.chats[&self.active].update(cx, |chat, cx| {
            chat.set_draft(text, attachments, window, cx);
            chat.add_files(files, cx);
        });
        self.plan_project(project, cx);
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
        self.show_agent(uuid::Uuid::new_v4().to_string(), None, None, window, cx);
    }

    fn show_agent(
        &mut self,
        id: String,
        restored: Option<Restored>,
        folder: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 第一个是默认的工作文件夹。
        let mut recent: Vec<PathBuf> = folder.into_iter().collect();
        let records = self.sessions.iter();
        for record in records.filter_map(|session| self.agent_records.get(&session.id)) {
            let path = PathBuf::from(&record.cwd);
            if !recent.contains(&path) {
                recent.push(path);
            }
        }
        let (host, store) = (self.agent_host.clone(), self.store.clone());
        let agent =
            cx.new(|cx| AgentView::new(id.clone(), host, store, recent, restored, window, cx));
        let key = id.clone();
        cx.subscribe_in(&agent, window, move |this, _, event, window, cx| {
            this.on_agent_event(&key, event, window, cx)
        })
        .detach();
        self.agents.insert(id.clone(), agent);
        self.activate(id, window, cx);
    }

    fn on_agent_event(
        &mut self,
        id: &str,
        event: &AgentEventKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            AgentEventKind::Sent(session) => self.move_to_top(session, cx),
            AgentEventKind::SwitchToChat {
                text,
                attachments,
                files,
            } => {
                let (attachments, files) = (attachments.clone(), files.clone());
                self.switch_to_chat(text.clone(), attachments, files, window, cx)
            }
            AgentEventKind::HandOff { kind, folder, text } => {
                // 原来的会话不动，在同一个文件夹里开新的。
                let empty = self.unused(self.agents.keys());
                if let Some(id) = empty.filter(|id| !self.agents[id].read(cx).has_draft(cx)) {
                    self.agents.remove(&id);
                }
                let id = uuid::Uuid::new_v4().to_string();
                self.show_agent(id, None, folder.clone(), window, cx);
                self.agents[&self.active].update(cx, |agent, cx| {
                    agent.set_kind(*kind, cx);
                    agent.set_draft(text.clone(), Vec::new(), window, cx);
                });
            }
            AgentEventKind::Record(record) => {
                self.agent_records.insert(id.into(), record.clone());
            }
            AgentEventKind::Approval => {}
            // 按新的文件夹归类；放进了自己建的项目的不变。
            AgentEventKind::FolderChanged => {
                if self
                    .planned
                    .get(id)
                    .is_some_and(|key| Path::new(key).is_absolute())
                {
                    self.planned.remove(id);
                }
            }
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
        let models = Self::model_menu(&self.models, cx);
        let downloads = Downloads::shared(&self.agent_host, &self.store, cx);
        let this = cx.weak_entity();
        let projects: Projects = Rc::new(move |cx| {
            let this = this.upgrade();
            this.map_or_else(Vec::new, |this| this.read(cx).project_choices(cx))
        });
        let chat = cx.new(|cx| {
            ChatView::new(id.clone(), messages, backend, store, window, cx)
                .with_models(models)
                .with_projects(projects, downloads, cx)
        });
        cx.subscribe_in(&chat, window, Self::on_chat_event).detach();
        self.chats.insert(id.clone(), chat);
        self.activate(id, window, cx);
    }

    fn activate(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.active = id;
        self.page = Page::Session;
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
                        this.show_agent(id, Some(restored), None, window, cx);
                    }
                    Err(error) => this.open_failed(&error, cx),
                }
            });
        })
        .detach();
    }

    /// 已有的会话只移到最前，保留用户改过的名字。
    fn move_to_top(&mut self, session: &SessionSummary, cx: &mut Context<Self>) {
        let known = self.sessions.iter().position(|s| s.id == session.id);
        let entry = known.map(|index| self.sessions.remove(index));
        self.sessions
            .insert(0, entry.unwrap_or_else(|| session.clone()));
        let place = self.sidebar.places.entry(session.id.clone()).or_default();
        place.used = Some(sidebar::now());
        if let Some(key) = self.planned.remove(&session.id) {
            self.change_place(&session.id, |place| place.project = Some(key), cx);
        }
        // 归档的对话又用起来了，放回列表。
        if self
            .sidebar
            .places
            .get(&session.id)
            .is_some_and(|p| p.archived)
        {
            self.change_place(&session.id, |place| place.archived = false, cx);
        }
    }

    fn save_failed(&mut self, error: &str) {
        let title = tr("对话没有保存成功", "The chat was not saved");
        self.notice = Some(format!("{title}: {error}").into());
    }

    /// `drawing` 表示是画图失败的，改画图用的那一家。
    fn use_direct(&self, drawing: bool, window: &mut Window, cx: &mut Context<Self>) {
        let models = self.models.borrow();
        let drawn = models.drawing().filter(|_| drawing);
        let provider = drawn.map_or(models.active, |(provider, _)| provider);
        drop(models);
        self.settings.update(cx, |settings, cx| {
            settings.set_direct(provider, true, window, cx)
        });
    }

    fn on_chat_event(
        &mut self,
        chat: &Entity<ChatView>,
        event: &ChatEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ChatEvent::Sent(session) => self.move_to_top(session, cx),
            ChatEvent::UseDirect { drawing } => {
                self.use_direct(*drawing, window, cx);
                chat.update(cx, |chat, cx| chat.regenerate(cx));
            }
            ChatEvent::Titled { id, from, to } => {
                // 等标题时用户可能已经自己改过名字。
                if self
                    .sessions
                    .iter()
                    .any(|s| s.id == *id && s.title == *from)
                {
                    self.rename(id, to.clone(), cx);
                }
            }
            ChatEvent::SwitchToAgent {
                kind,
                text,
                attachments,
            } => self.switch_to_agent(*kind, text.clone(), attachments.clone(), window, cx),
            ChatEvent::ChoosePlace(project) => self.choose_place(chat, project.clone(), window, cx),
            ChatEvent::SaveFailed(error) => self.save_failed(error),
            ChatEvent::Drawn {
                picture,
                prompt,
                model,
                open,
            } => {
                let (title, open) = (title_of(prompt), *open);
                let kept = self.works.update(cx, |works, cx| {
                    works.keep(picture.clone(), title, prompt.clone(), model.clone(), cx)
                });
                cx.spawn_in(window, async move |this, cx| {
                    let id = kept.await;
                    if open {
                        let _ = this.update_in(cx, |this, window, cx| {
                            this.open_work(WorkKind::Image, &id, window, cx)
                        });
                    }
                })
                .detach();
            }
        }
        cx.notify();
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sidebar = self.render_sidebar(cx);
        let content = match (self.chats.get(&self.active), self.agents.get(&self.active)) {
            _ if self.page == Page::Settings => self.settings.clone().into_any_element(),
            _ if let Page::Studio(kind) = self.page => self.studio(kind).clone().into_any_element(),
            (Some(chat), _) => chat.clone().into_any_element(),
            (None, Some(agent)) => agent.clone().into_any_element(),
            (None, None) => self.settings.clone().into_any_element(),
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
                    .child(div().flex_1().min_h_0().child(content)),
            )
            .child(side_panel::hide_covered_pages())
    }
}

#[cfg(test)]
mod tests {
    use std::{rc::Rc, time::Duration};

    use gpui_kit::{AnyWindowHandle, AppContext as _, SharedString, component::WindowExt as _};
    use gpui_kit::{Entity, TestAppContext, WindowHandle, base::Root, test::TestWindowExt as _};
    use nova_core::{DemoBackend, Message};
    use nova_store::{AgentRecord, Project, SessionSummary, Store};

    use super::{ChatEvent, Page, Workspace, folder_project};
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
    fn chooses_where_a_new_chat_goes(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let store = Store::in_memory().unwrap();
        let (window, workspace) = open(store, cx);
        let choose = |project: Option<Project>, cx: &mut TestAppContext| {
            workspace.update(cx, |this, cx| {
                this.chats[&this.active].update(cx, |_, cx| {
                    cx.emit(ChatEvent::ChoosePlace(project));
                })
            });
            cx.run_until_parked();
        };
        let group = Project {
            key: "编号".into(),
            name: "论文".into(),
        };
        // 自己建的项目只是分组，仍然是聊天。
        choose(Some(group), cx);
        workspace.read_with(cx, |this, _| {
            assert_eq!(this.planned[&this.active], "编号");
            assert!(this.agents.is_empty());
        });
        choose(None, cx);
        workspace.read_with(cx, |this, _| assert!(this.planned.is_empty()));
        // 聊天看不到文件，选了文件夹就换成能干活的。
        let folder = std::env::temp_dir();
        choose(Some(folder_project(&folder)), cx);
        workspace.read_with(cx, |this, _| {
            assert!(this.agents.contains_key(&this.active));
            assert_eq!(this.planned[&this.active], folder.to_string_lossy());
        });
        // 再点“新建”是一个哪里都不属于的新对话。
        cx.update_window(window.into(), |_, window, cx| {
            workspace.update(cx, |this, cx| {
                this.new_chat(window, cx);
                assert!(!this.planned.contains_key(&this.active));
            })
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
            view.read_with(cx, |view, _| {
                view.page == Page::Settings && view.sessions.len() == 1
            })
        });

        click(window.into(), "session-a", cx);
        wait(cx, |cx| view.read_with(cx, |view, _| view.active == "a"));
        view.read_with(cx, |view, _| assert!(view.page != Page::Settings));

        click(window.into(), "new-chat", cx);
        let fresh = view.read_with(cx, |view, _| view.active.clone());
        assert_ne!(fresh, "a");
        click(window.into(), "new-chat", cx);
        view.read_with(cx, |view, _| {
            assert_eq!(view.active, fresh, "空会话不重复新建")
        });
    }

    /// 设置收在左下角的菜单里，侧边栏收起后也能打开，键盘也能用。
    #[gpui_kit::test]
    fn opens_settings_from_the_account_menu(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (window, view) = open(Store::in_memory().unwrap(), cx);
        wait(cx, |cx| {
            view.read_with(cx, |view, _| view.page == Page::Settings)
        });
        for collapsed in [false, true] {
            view.update(cx, |view, cx| {
                view.sidebar.collapsed = collapsed;
                view.page = Page::Session;
                cx.notify();
            });
            click(window.into(), "account", cx);
            cx.run_until_parked();
            view.read_with(cx, |view, _| assert!(view.page != Page::Settings));
            cx.simulate_keystrokes(window.into(), "down enter");
            view.read_with(cx, |view, _| assert!(view.page == Page::Settings));
        }
    }

    /// 有回复在生成时不重启，结束后才真的去更新。
    #[gpui_kit::test]
    fn does_not_restart_to_update_while_replying(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let store = Store::in_memory().unwrap();
        cx.update(|cx| crate::update::tests::init_ready(store.clone(), cx));
        let (window, view) = open(store, cx);
        wait(cx, |cx| {
            view.read_with(cx, |view, _| view.page == Page::Settings)
        });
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

        click(window.into(), "session-a", cx);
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

        let chat = view.read_with(cx, |view, _| view.chats[&view.active].clone());
        chat.update(cx, |_, cx| {
            cx.emit(crate::chat_view::ChatEvent::SwitchToAgent {
                kind: nova_agents::AgentKind::Codex,
                text: "草稿".into(),
                attachments: Vec::new(),
            })
        });
        cx.run_until_parked();
        view.read_with(cx, |view, cx| {
            assert!(
                view.agents[&view.active].read(cx).has_draft(cx),
                "输入的内容要带过来"
            )
        });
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
        click(
            window.into(),
            SharedString::from(format!("session-{id}")),
            cx,
        );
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

    #[gpui_kit::test]
    fn sorts_sessions_into_projects(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let store = Store::in_memory().unwrap();
        for id in ["chat", "other", "task"] {
            drop(store.create_session(SessionSummary {
                id: id.into(),
                title: id.into(),
            }));
        }
        drop(store.save_agent_record(
            "task",
            AgentRecord {
                agent: "codex".into(),
                cwd: "/work/site".into(),
                remote: None,
                baseline: None,
            },
        ));
        let (window, view) = open(store.clone(), cx);
        wait(cx, |cx| {
            view.read_with(cx, |view, _| view.sessions.len() == 3)
        });
        // 项目名，里面的会话；最近；置顶；归档。
        let layout = |view: &Entity<Workspace>, cx: &mut TestAppContext| {
            view.read_with(cx, |view, cx| {
                let s = view.sections(cx);
                let projects: Vec<_> = s
                    .projects
                    .into_iter()
                    .map(|(p, ids)| (p.name, ids))
                    .collect();
                (projects, s.recent, s.pinned, s.archived)
            })
        };
        let ids = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        assert_eq!(
            layout(&view, cx),
            (
                vec![("site".into(), ids(&["task"]))],
                ids(&["other", "chat"]),
                ids(&[]),
                ids(&[])
            )
        );
        view.update(cx, |view, cx| {
            view.change_place(
                "chat",
                |place| place.project = Some("/work/site".into()),
                cx,
            );
            view.change_place("other", |place| place.archived = true, cx);
            view.change_place("task", |place| place.pinned = true, cx);
        });
        let expected = (
            vec![("site".to_string(), ids(&["chat"]))],
            ids(&[]),
            ids(&["task"]),
            ids(&["other"]),
        );
        assert_eq!(layout(&view, cx), expected);
        click(window.into(), "collapse-sidebar", cx);
        // 重新打开后还在原来的位置，侧边栏也还是收起的。
        let (window, view) = open(store.clone(), cx);
        wait(cx, |cx| {
            view.read_with(cx, |view, _| view.sessions.len() == 3)
        });
        assert_eq!(layout(&view, cx), expected);
        click(window.into(), "expand-sidebar", cx);

        view.update(cx, |view, cx| view.remove_project("/work/site", cx));
        assert_eq!(
            layout(&view, cx),
            (vec![], ids(&["chat"]), ids(&["task"]), ids(&["other"]))
        );

        // 多选有“取消”按钮，也能用 Esc 退出。
        for escape in [true, false] {
            view.update(cx, |view, cx| view.select_several(true, cx));
            cx.run_until_parked();
            match escape {
                true => cx.simulate_keystrokes(window.into(), "escape"),
                false => click(window.into(), "selected-cancel", cx),
            }
            view.read_with(cx, |view, _| assert!(view.sidebar.selected.is_none()));
        }

        // 收起的分区和排序方式重新打开后还在；选中的会话一起移动。
        click(window.into(), "@recent", cx);
        view.update(cx, |view, cx| view.select_several(true, cx));
        click(window.into(), "session-task", cx);
        view.update(cx, |view, cx| {
            assert_eq!(view.sidebar.selected, Some(vec!["task".into()]));
            view.change_selected(|place| place.archived = true, cx);
            assert!(view.sidebar.selected.is_none());
            assert_eq!(view.sections(cx).archived, ids(&["task", "other"]));
            view.set_by_name(true, cx);
            view.change_place("other", |place| place.archived = false, cx);
            assert_eq!(view.sections(cx).recent, ids(&["chat", "other"]));
        });
        let (_, view) = open(store.clone(), cx);
        wait(cx, |cx| {
            view.read_with(cx, |view, _| view.sessions.len() == 3)
        });
        view.read_with(cx, |view, cx| {
            assert_eq!(view.sidebar.closed, ["@recent"]);
            assert_eq!(view.sections(cx).recent, ids(&["chat", "other"]));
        });
    }
}
