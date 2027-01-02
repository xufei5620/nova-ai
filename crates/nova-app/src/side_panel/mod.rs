//! 右侧栏。外框、标签页和文件由 Nova 统一做，不分是哪一家 AI；
//! 会话只通过 [`Source`] 提供自己有的内容，没有的标签就不出现。

mod files;
mod preview;
mod progress;
mod terminal;
mod web;

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    rc::Rc,
};

use gpui_kit::{
    component::{
        ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        resizable::{h_resizable, resizable_panel},
    },
    prelude::*,
    *,
};
use nova_core::{Backend, tr};
use nova_store::Store;
use serde::{Deserialize, Serialize};

use self::{
    files::{FilesEvent, FilesView, file_icon, relative},
    preview::{FilePreview, PreviewEvent},
    terminal::{Terminal, TerminalEvent},
    web::WebEvent,
};
use crate::{
    agent::ChangesView,
    chat_view::{ChatEvent, ChatView},
    figure_view::FigureView,
    model_menu::ModelMenu,
};

pub use progress::{Progress, Step, StepState, plan_steps};
pub use web::{WebPage, hide_covered_pages};

pub fn init(cx: &mut App) {
    terminal::init(cx);
}

type ReadProgress = Rc<dyn Fn(&App) -> Progress>;

/// 主对话的近况，写成一段给 AI 看的文字。
pub type Recap = Rc<dyn Fn(&App) -> String>;

type UseDirect = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// 侧边聊天用的模型，所有会话共用。
pub struct SideChats {
    pub backend: Rc<dyn Backend>,
    pub models: ModelMenu,
    /// 系统代理用不了时改为直连。参数表示是不是画图时失败的。
    pub use_direct: UseDirect,
}

impl Global for SideChats {}

/// 窗口比这窄时放不下两栏，右侧栏盖住对话。
const SIDE_BY_SIDE: Pixels = px(1000.);
/// 对话至少留这么宽，输入框底部的按钮才放得下。
const MIN_CONVERSATION: Pixels = px(380.);
const MIN_WIDTH: Pixels = px(300.);
const WIDTH_KEY: &str = "panel-width";

/// 各个会话共用的宽度。
struct Width(Pixels);

impl Global for Width {}

/// 会话提供给右侧栏的内容。新接入的 AI 只要有通用的对话记录就能填好。
#[derive(Clone, Default)]
pub struct Source {
    pub progress: Option<ReadProgress>,
    pub changes: Option<Entity<ChangesView>>,
    /// 有它才能开侧边聊天。
    pub recap: Option<Recap>,
    /// 打开时的工作文件夹。
    pub folder: Option<PathBuf>,
    /// 没有固定的工作文件夹，可以由用户选一个来看。
    pub pickable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Page {
    /// 刚点“+”，还没选看什么。
    Start,
    Progress,
    Changes,
    Files,
    File(PathBuf),
    /// 后面几种可以同时开好几个，用编号区分。
    Terminal(u32),
    Chat(u32),
    Web(u32),
    /// 对话里的一张图，编号由对话定。
    Figure(u32),
}

/// 存下来的样子，下次打开这个会话时恢复。
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct Saved {
    open: bool,
    pages: Vec<Page>,
    active: usize,
    /// 聊天里选过的文件夹。有工作文件夹的会话不用它。
    folder: Option<PathBuf>,
    /// 各个网页标签的地址。
    #[serde(default)]
    webs: BTreeMap<u32, String>,
}

pub struct SidePanel {
    store: Store,
    session: String,
    source: Source,
    open: bool,
    /// 占满整个内容区。
    full: bool,
    pages: Vec<Page>,
    active: usize,
    files: Entity<FilesView>,
    previews: HashMap<PathBuf, Entity<FilePreview>>,
    terminals: HashMap<u32, Entity<Terminal>>,
    chats: HashMap<u32, Entity<ChatView>>,
    /// 显示到时才真正打开网页。
    webs: HashMap<u32, Entity<WebPage>>,
    addresses: BTreeMap<u32, String>,
    figures: HashMap<u32, Entity<FigureView>>,
    window: AnyWindowHandle,
    tabs_scroll: ScrollHandle,
    /// 会话已经存下来了。没发过消息的会话不留记录。
    keep: bool,
    _subscription: Subscription,
}

/// 居中的一句说明。
pub fn hint(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    div()
        .size_full()
        .p_6()
        .flex()
        .items_center()
        .justify_center()
        .text_center()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(div().w_full().max_w(px(360.)).child(text.into()))
        .into_any_element()
}

impl SidePanel {
    pub fn new(
        session: String,
        store: Store,
        source: Source,
        restored: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (folder, pickable) = (source.folder.clone(), source.pickable);
        let files = cx.new(|cx| FilesView::new(folder, pickable, window, cx));
        let subscription = cx.subscribe(&files, |this, _, event, cx| match event {
            FilesEvent::Open(path) => this.show(Page::File(path.clone()), cx),
            FilesEvent::Picked => this.save(cx),
        });
        let this = Self {
            store,
            session,
            source,
            open: false,
            full: false,
            pages: Vec::new(),
            active: 0,
            files,
            previews: HashMap::new(),
            terminals: HashMap::new(),
            chats: HashMap::new(),
            webs: HashMap::new(),
            addresses: BTreeMap::new(),
            figures: HashMap::new(),
            window: window.window_handle(),
            tabs_scroll: ScrollHandle::new(),
            keep: restored,
            _subscription: subscription,
        };
        this.load_width(cx);
        if restored {
            this.restore(cx);
        }
        this
    }

    fn key(&self) -> String {
        format!("panel-{}", self.session)
    }

    fn load_width(&self, cx: &mut Context<Self>) {
        if cx.has_global::<Width>() {
            return;
        }
        cx.set_global(Width(px(420.)));
        let saved = self.store.setting(WIDTH_KEY);
        cx.spawn(async move |_, cx| {
            let saved = saved.await.ok().and_then(Result::ok).flatten();
            if let Some(width) = saved.and_then(|width| width.parse::<f32>().ok()) {
                cx.update(|cx| cx.set_global(Width(px(width).max(MIN_WIDTH))));
            }
        })
        .detach();
    }

    fn restore(&self, cx: &mut Context<Self>) {
        let saved = self.store.setting(&self.key());
        cx.spawn(async move |this, cx| {
            let saved = saved.await.ok().and_then(Result::ok).flatten();
            let Some(saved) = saved.and_then(|text| serde_json::from_str::<Saved>(&text).ok())
            else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                // 读取期间用户可能已经打开了。
                if this.open || !this.pages.is_empty() {
                    return;
                }
                if this.source.pickable {
                    this.files
                        .update(cx, |files, cx| files.set_folder(saved.folder, cx));
                }
                this.pages = saved.pages;
                this.addresses = saved.webs;
                this.pages.retain(|page| this.source.offers(page));
                this.active = saved.active.min(this.pages.len().saturating_sub(1));
                this.open = saved.open && !this.pages.is_empty();
                this.tabs_scroll.scroll_to_item(this.active);
                this.refresh(cx);
            });
        })
        .detach();
    }

    /// 会话发出了第一条消息，从现在起记住右侧栏的样子。
    pub fn keep(&mut self, cx: &mut Context<Self>) {
        if !self.keep {
            self.keep = true;
            self.save(cx);
        }
    }

    fn save(&self, cx: &App) {
        if !self.keep {
            return;
        }
        let folder = self.files.read(cx).folder().map(Into::into);
        // 终端和侧边聊天关掉程序就没有了，图从对话里再打开，不用记。
        let lasting =
            |page: &&Page| !matches!(page, Page::Terminal(_) | Page::Chat(_) | Page::Figure(_));
        let pages: Vec<_> = self.pages.iter().filter(lasting).cloned().collect();
        let before = self.pages.iter().take(self.active).filter(lasting).count();
        let saved = Saved {
            open: self.open && !pages.is_empty(),
            active: before.min(pages.len().saturating_sub(1)),
            pages,
            folder: folder.filter(|_| self.source.pickable),
            webs: self.addresses.clone(),
        };
        // 路径里有无法用文字表示的字符时存不下来，下次从头开始就行。
        if let Ok(text) = serde_json::to_string(&saved) {
            drop(self.store.set_setting(&self.key(), text));
        }
    }

    pub fn language_changed(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.files
            .update(cx, |files, cx| files.language_changed(window, cx));
        for chat in self.chats.values() {
            chat.update(cx, |chat, cx| chat.language_changed(window, cx));
        }
        for web in self.webs.values() {
            web.update(cx, |web, cx| web.language_changed(window, cx));
        }
        for figure in self.figures.values() {
            figure.update(cx, |figure, cx| figure.language_changed(window, cx));
        }
        cx.notify();
    }

    /// 打开一张图。已经开着的直接切过去，返回 `false` 时要先用 [`add_figure`](Self::add_figure)。
    pub fn show_figure(&mut self, id: u32, cx: &mut Context<Self>) -> bool {
        let known = self.figures.contains_key(&id);
        if known {
            self.show(Page::Figure(id), cx);
        }
        known
    }

    #[cfg(test)]
    pub fn figure(&self, id: u32) -> Option<Entity<FigureView>> {
        self.figures.get(&id).cloned()
    }

    pub fn add_figure(&mut self, id: u32, figure: Entity<FigureView>, cx: &mut Context<Self>) {
        self.figures.insert(id, figure);
        self.show(Page::Figure(id), cx);
    }

    /// 编号从 `first` 起的图已经不在对话里了。
    pub fn close_figures(&mut self, first: u32, cx: &mut Context<Self>) {
        let gone: Vec<_> = self
            .figures
            .keys()
            .copied()
            .filter(|id| *id >= first)
            .collect();
        for id in gone {
            self.close_page(&Page::Figure(id), cx);
        }
    }

    /// 有终端或侧边聊天开着，关掉程序就没有了。
    pub fn has_unsaved(&self, cx: &App) -> bool {
        let used = |chat: &ChatView| !chat.is_empty() || chat.has_draft(cx);
        !self.terminals.is_empty()
            || self.chats.values().any(|chat| used(chat.read(cx)))
            // AI 正在改的图，这时重启会白花钱。
            || self.figures.values().any(|figure| figure.read(cx).is_asking())
    }

    fn shows(&self, page: &Page) -> bool {
        self.open && self.pages.get(self.active) == Some(page)
    }

    pub fn shows_changes(&self) -> bool {
        self.shows(&Page::Changes)
    }

    pub fn shows_progress(&self) -> bool {
        self.shows(&Page::Progress)
    }

    pub fn set_folder(&mut self, folder: Option<PathBuf>, cx: &mut Context<Self>) {
        self.files
            .update(cx, |files, cx| files.set_folder(folder, cx));
        self.refresh(cx);
    }

    /// 文件可能变了：重新读看得见的内容。
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        match self.pages.get(self.active) {
            Some(Page::Files) => self.files.update(cx, |files, cx| files.refresh(cx)),
            Some(Page::Changes) => {
                if let Some(changes) = &self.source.changes {
                    changes.update(cx, |changes, cx| changes.refresh(cx));
                }
            }
            Some(Page::File(path)) => {
                let path = path.clone();
                self.preview(path, cx)
                    .update(cx, |preview, cx| preview.load(cx));
            }
            _ => {}
        }
        cx.notify();
    }

    fn preview(&mut self, path: PathBuf, cx: &mut Context<Self>) -> Entity<FilePreview> {
        let name = match self.files.read(cx).folder() {
            Some(folder) => relative(&path, folder),
            None => path.display().to_string(),
        };
        if let Some(preview) = self.previews.get(&path) {
            return preview.clone();
        }
        let window = self.window;
        let preview = cx.new(|cx| FilePreview::new(path.clone(), name, window, cx));
        cx.subscribe(&preview, |this, _, event, cx| match event {
            PreviewEvent::ShowPage(url) => this.show_url(url.clone(), cx),
        })
        .detach();
        self.previews.insert(path, preview.clone());
        preview
    }

    /// 已经开着这个网页时直接切过去。
    fn show_url(&mut self, url: String, cx: &mut Context<Self>) {
        let known = self.addresses.iter().find(|(_, known)| **known == url);
        let id = known.map(|(id, _)| *id).unwrap_or_else(|| self.next_id());
        self.addresses.insert(id, url);
        self.show(Page::Web(id), cx);
    }

    fn next_id(&self) -> u32 {
        let ids = self.pages.iter().filter_map(|page| match page {
            Page::Terminal(id) | Page::Chat(id) | Page::Web(id) => Some(*id),
            _ => None,
        });
        ids.max().map_or(0, |id| id + 1)
    }

    /// 从起始页打开一项。可以开好几个的，每次都开新的。
    fn open_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.next_id();
        match page {
            Page::Terminal(_) => {
                let folder = self.files.read(cx).folder().map(Into::into);
                let terminal = cx.new(|cx| Terminal::new(folder, cx));
                cx.subscribe(&terminal, move |this, _, event, cx| match event {
                    TerminalEvent::Closed => this.close_page(&Page::Terminal(id), cx),
                })
                .detach();
                terminal.update(cx, |terminal, cx| terminal.focus(window, cx));
                self.terminals.insert(id, terminal);
                self.show(Page::Terminal(id), cx);
            }
            Page::Chat(_) => {
                let Some(chat) = self.new_chat(window, cx) else {
                    return;
                };
                chat.update(cx, |chat, cx| chat.focus_input(window, cx));
                self.chats.insert(id, chat);
                self.show(Page::Chat(id), cx);
            }
            Page::Web(_) => self.show(Page::Web(id), cx),
            page => self.show(page, cx),
        }
    }

    fn new_chat(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Entity<ChatView>> {
        let recap = self.source.recap.clone()?;
        let shared = cx.try_global::<SideChats>()?;
        let (backend, models) = (shared.backend.clone(), shared.models.clone());
        // 只放在内存里，不进对话列表。
        let store = Store::in_memory().ok()?;
        let id = uuid::Uuid::new_v4().to_string();
        let chat = cx.new(|cx| {
            ChatView::new(id, Vec::new(), backend, store, window, cx)
                .with_models(models)
                .beside(recap)
        });
        cx.subscribe_in(&chat, window, |_, chat, event, window, cx| {
            if let ChatEvent::UseDirect { drawing } = event {
                let shared = cx.try_global::<SideChats>();
                if let Some(use_direct) = shared.map(|shared| shared.use_direct.clone()) {
                    use_direct(*drawing, window, cx);
                    chat.update(cx, |chat, cx| chat.regenerate(cx));
                }
            }
        })
        .detach();
        Some(chat)
    }

    fn web(&mut self, id: u32, window: &mut Window, cx: &mut Context<Self>) -> Entity<WebPage> {
        if let Some(web) = self.webs.get(&id) {
            return web.clone();
        }
        let url = self.addresses.get(&id).cloned().unwrap_or_default();
        let web = cx.new(|cx| WebPage::new(url, window, cx));
        cx.subscribe(&web, move |this, web, event, cx| match event {
            WebEvent::Changed => {
                let url = web.read(cx).url().to_string();
                if this.addresses.get(&id) != Some(&url) {
                    this.addresses.insert(id, url);
                    this.save(cx);
                }
                cx.notify();
            }
        })
        .detach();
        self.webs.insert(id, web.clone());
        web
    }

    fn close_page(&mut self, page: &Page, cx: &mut Context<Self>) {
        if let Some(index) = self.pages.iter().position(|known| known == page) {
            self.close(index, cx);
        }
    }

    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        self.open = !self.open;
        self.full = false;
        // 只开着起始页等于还没选，重新看看现在有什么。
        if self.open && self.pages.iter().all(|page| *page == Page::Start) {
            let page = self.source.first(cx);
            self.show(page, cx);
        } else {
            self.refresh(cx);
            self.save(cx);
        }
        cx.notify();
    }

    pub fn open_changes(&mut self, cx: &mut Context<Self>) {
        self.show(Page::Changes, cx);
    }

    /// 打开一页。已经开着的直接切过去；起始页用完就换成选的那一页。
    fn show(&mut self, page: Page, cx: &mut Context<Self>) {
        self.open = true;
        if let Some(index) = self.pages.iter().position(|known| *known == page) {
            self.active = index;
        } else if self.pages.get(self.active) == Some(&Page::Start) {
            self.pages[self.active] = page;
        } else {
            self.active = (self.active + 1).min(self.pages.len());
            self.pages.insert(self.active, page);
        }
        self.activated(cx);
    }

    fn activate(&mut self, index: usize, cx: &mut Context<Self>) {
        self.active = index;
        self.activated(cx);
    }

    fn activated(&mut self, cx: &mut Context<Self>) {
        self.tabs_scroll.scroll_to_item(self.active);
        self.refresh(cx);
        self.save(cx);
        cx.notify();
    }

    /// 关掉最后一个标签时，整个右侧栏收起。
    fn close(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.pages.len() {
            return;
        }
        match self.pages.remove(index) {
            Page::File(path) => drop(self.previews.remove(&path)),
            Page::Terminal(id) => drop(self.terminals.remove(&id)),
            Page::Chat(id) => drop(self.chats.remove(&id)),
            Page::Figure(id) => drop(self.figures.remove(&id)),
            Page::Web(id) => {
                self.webs.remove(&id);
                self.addresses.remove(&id);
            }
            _ => {}
        }
        if self.active > index || self.active == self.pages.len() {
            self.active = self.active.saturating_sub(1);
        }
        if self.pages.is_empty() {
            self.open = false;
            self.full = false;
        }
        self.activated(cx);
    }

    fn label(&self, page: &Page, cx: &App) -> SharedString {
        match page {
            Page::Terminal(_) => tr("终端", "Terminal").into(),
            Page::Chat(_) => tr("侧边聊天", "Side chat").into(),
            Page::Web(id) => {
                let title = self.webs.get(id).and_then(|web| web.read(cx).label());
                let title = title.map(|title| title.to_string());
                title.map_or_else(|| tr("网页", "Web page").into(), Into::into)
            }
            Page::Figure(id) => {
                let figure = self.figures.get(id);
                let title = figure.map(|figure| figure.read(cx).figure().title());
                let title = title.filter(|title| !title.is_empty());
                title.map_or_else(|| tr("图", "Figure").into(), Into::into)
            }
            Page::Start => tr("新标签页", "New tab").into(),
            Page::Progress => tr("进度", "Progress").into(),
            Page::Changes => tr("改动", "Changes").into(),
            Page::Files => tr("文件", "Files").into(),
            Page::File(path) => path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
                .into(),
        }
    }

    fn icon(page: &Page) -> Icon {
        use gpui_kit::assets::IconName;
        match page {
            Page::Start => Icon::new(IconName::Plus),
            Page::Progress => Icon::new(IconName::ListChecks),
            Page::Changes => Icon::new(IconName::FileDiff),
            Page::Files => Icon::new(IconName::Folder),
            Page::File(path) => file_icon(path),
            Page::Terminal(_) => Icon::new(IconName::Terminal),
            Page::Chat(_) => Icon::new(IconName::MessageCircle),
            Page::Web(_) => Icon::new(IconName::Globe),
            Page::Figure(_) => Icon::new(IconName::Shapes),
        }
    }

    fn render_tabs(&self, covers: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = self.pages.iter().enumerate().map(|(index, page)| {
            let active = index == self.active;
            let name = div().max_w(px(140.)).truncate().child(self.label(page, cx));
            div()
                .flex_none()
                .pr_1()
                .flex()
                .items_center()
                .rounded_md()
                .when(active, |tab| tab.bg(cx.theme().secondary))
                .child(
                    Button::new(("tab", index))
                        .ghost()
                        .small()
                        .icon(Self::icon(page))
                        .child(name)
                        .selected(active)
                        .on_click(cx.listener(move |this, _, _, cx| this.activate(index, cx))),
                )
                .child(
                    Button::new(("close-tab", index))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip(tr("关闭标签页", "Close tab"))
                        .on_click(cx.listener(move |this, _, _, cx| this.close(index, cx))),
                )
        });
        let bar = div()
            .id("panel-tabs")
            .track_scroll(&self.tabs_scroll)
            .overflow_x_scroll()
            .flex()
            .gap_1()
            .children(tabs);
        div()
            .px_2()
            .h(px(41.))
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(bar.min_w_0())
            .child(
                Button::new("new-tab")
                    .ghost()
                    .small()
                    .icon(IconName::Plus)
                    .tooltip(tr("新标签页", "New tab"))
                    .on_click(cx.listener(|this, _, _, cx| this.show(Page::Start, cx))),
            )
            .child(div().flex_1())
            .child(
                Button::new("panel-full")
                    .ghost()
                    .small()
                    .icon(if self.full {
                        IconName::Minimize
                    } else {
                        IconName::Maximize
                    })
                    .tooltip(if self.full {
                        tr("恢复大小", "Restore size")
                    } else {
                        tr("占满窗口", "Fill the window")
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.full = !this.full;
                        cx.notify();
                    })),
            )
            .child(
                // 窗口太窄时右侧栏会盖住对话，写明怎么回去。
                Button::new("close-panel")
                    .ghost()
                    .small()
                    .when(covers, |button| {
                        button.label(tr("回到对话", "Back to chat"))
                    })
                    .icon(IconName::PanelRight)
                    .tooltip(tr("收起右侧栏", "Hide the side panel"))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle(cx))),
            )
    }

    /// 起始页：列出这个会话里能打开的东西。
    fn render_start(&self, cx: &mut Context<Self>) -> AnyElement {
        let choices = [
            (
                Page::Progress,
                tr(
                    "做到哪一步了，哪一步在等你",
                    "Which step it is on, and what needs you",
                ),
            ),
            (
                Page::Changes,
                tr(
                    "改了哪些文件，可以逐个查看和撤销",
                    "Review edited files one by one, or undo them",
                ),
            ),
            (
                Page::Files,
                tr(
                    "浏览文件夹，直接看代码、文档和图片",
                    "Browse the folder and view code, documents and images",
                ),
            ),
            (
                Page::Chat(0),
                tr(
                    "临时问一句，不打断主对话",
                    "Ask a quick question without interrupting",
                ),
            ),
            (
                Page::Terminal(0),
                tr("在文件夹里运行命令", "Run commands in the folder"),
            ),
            (
                Page::Web(0),
                tr(
                    "打开网址，或者看正在做的网页",
                    "Open an address or the page you are building",
                ),
            ),
        ];
        let cards = choices
            .into_iter()
            .filter(|(page, _)| self.source.offers(page))
            .filter(|(page, _)| *page != Page::Chat(0) || cx.has_global::<SideChats>())
            .enumerate()
            .map(|(index, (page, about))| {
                let (icon, label) = (Self::icon(&page), self.label(&page, cx));
                let muted = cx.theme().muted_foreground;
                let text = div()
                    .flex_1()
                    .min_w_0()
                    .text_left()
                    .child(label)
                    .child(div().text_xs().text_color(muted).child(about));
                Button::new(("open-page", index))
                    .outline()
                    .w_full()
                    .h(px(60.))
                    .child(
                        div()
                            .w_full()
                            .px_2()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(icon)
                            .child(text),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_page(page.clone(), window, cx)
                    }))
            });
        div()
            .id("panel-start")
            .size_full()
            .overflow_y_scroll()
            .p_6()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .max_w(px(420.))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .children(cards),
            )
            .into_any_element()
    }
}

impl Source {
    fn offers(&self, page: &Page) -> bool {
        match page {
            Page::Progress => self.progress.is_some(),
            Page::Changes => self.changes.is_some(),
            Page::Chat(_) => self.recap.is_some(),
            _ => true,
        }
    }

    /// 第一次打开时看什么：有改动先看改动，正在干活看进度，否则让用户选。
    fn first(&self, cx: &App) -> Page {
        if let Some(changes) = &self.changes
            && changes.read(cx).file_count(cx) > 0
        {
            return Page::Changes;
        }
        match &self.progress {
            Some(progress) if progress(cx).running => Page::Progress,
            _ => Page::Start,
        }
    }
}

impl Render for SidePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = || div().into_any_element();
        let body = match self.pages.get(self.active) {
            None | Some(Page::Start) => self.render_start(cx),
            Some(Page::Progress) => {
                let progress = self.source.progress.as_ref();
                progress::render(progress.map(|read| read(cx)).unwrap_or_default(), cx)
            }
            Some(Page::Changes) => match &self.source.changes {
                Some(changes) => changes.clone().into_any_element(),
                None => empty(),
            },
            Some(Page::Files) => {
                let changed = self.source.changes.as_ref();
                let changed = changed.map(|changes| changes.read(cx).paths(cx));
                self.files.update(cx, |files, cx| {
                    files.set_changed(changed.unwrap_or_default(), cx)
                });
                self.files.clone().into_any_element()
            }
            Some(Page::File(path)) => {
                let path = path.clone();
                self.preview(path, cx).into_any_element()
            }
            Some(Page::Terminal(id)) => match self.terminals.get(id) {
                Some(terminal) => terminal.clone().into_any_element(),
                None => empty(),
            },
            Some(Page::Chat(id)) => match self.chats.get(id) {
                Some(chat) => chat.clone().into_any_element(),
                None => empty(),
            },
            Some(Page::Figure(id)) => match self.figures.get(id) {
                Some(figure) => figure.clone().into_any_element(),
                None => empty(),
            },
            Some(Page::Web(id)) => {
                let id = *id;
                self.web(id, window, cx).into_any_element()
            }
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .child(self.render_tabs(window.viewport_size().width < SIDE_BY_SIDE, cx))
            .child(div().flex_1().min_h_0().child(body))
    }
}

/// 打开右侧栏的按钮。有改动时写上改了几个文件。
pub fn toggle_button(panel: &Entity<SidePanel>, cx: &App) -> Option<Button> {
    let this = panel.read(cx);
    if this.open {
        return None;
    }
    let changes = this.source.changes.as_ref();
    let count = changes.map_or(0, |changes| changes.read(cx).file_count(cx));
    let panel = panel.clone();
    Some(
        Button::new("toggle-panel")
            .ghost()
            .small()
            .icon(IconName::PanelRight)
            .when(count > 0, |button| {
                button.label(format!("{} ({count})", tr("改动", "Changes")))
            })
            .tooltip(tr("打开右侧栏", "Show the side panel"))
            .on_click(move |_, _, cx| {
                panel.update(cx, |panel, cx| panel.toggle(cx));
            }),
    )
}

/// 把对话和右侧栏摆在一起。
pub fn layout(
    conversation: impl IntoElement,
    panel: &Entity<SidePanel>,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let this = panel.read(cx);
    if !this.open {
        return conversation.into_any_element();
    }
    if this.full || window.viewport_size().width < SIDE_BY_SIDE {
        return panel.clone().into_any_element();
    }
    let store = this.store.clone();
    let width = cx.try_global::<Width>().map_or(px(420.), |width| width.0);
    h_resizable("side-panel")
        .child(
            resizable_panel()
                .size_range(MIN_CONVERSATION..Pixels::MAX)
                .child(conversation),
        )
        .child(
            resizable_panel()
                .size(width)
                .size_range(MIN_WIDTH..Pixels::MAX)
                .child(panel.clone()),
        )
        .on_resize(move |state, _, cx| {
            if let Some(width) = state.read(cx).sizes().get(1).copied() {
                cx.set_global(Width(width));
                drop(store.set_setting(WIDTH_KEY, f32::from(width).to_string()));
            }
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path, time::Duration};

    use gpui_kit::{
        AppContext as _, Entity, TestAppContext, WindowHandle, base::Root, test::TestWindowExt as _,
    };
    use nova_store::{SessionSummary, Store};

    use super::{Page, SidePanel, Source, files::FilesEvent};

    fn open(
        store: &Store,
        folder: &Path,
        restored: bool,
        cx: &mut TestAppContext,
    ) -> (WindowHandle<Root>, Entity<SidePanel>) {
        cx.executor().allow_parking();
        let (store, folder) = (store.clone(), Some(folder.to_path_buf()));
        let mut panel = None;
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| {
                let source = Source {
                    folder,
                    ..Default::default()
                };
                SidePanel::new("s".into(), store, source, restored, window, cx)
            });
            panel = Some(view.clone());
            Root::new(view, window, cx)
        });
        (window, panel.unwrap())
    }

    fn settle(cx: &mut TestAppContext) {
        for _ in 0..20 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[gpui_kit::test]
    fn tabs_open_close_and_come_back(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let folder = std::env::temp_dir().join(format!("nova-panel-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let file = folder.join("说明.md");
        fs::write(&file, "# 你好").unwrap();
        let store = Store::in_memory().unwrap();
        drop(store.create_session(SessionSummary {
            id: "s".into(),
            title: "s".into(),
        }));

        let (window, panel) = open(&store, &folder, false, cx);
        panel.update(cx, |panel, cx| panel.toggle(cx));
        // 没有进度和改动的会话，起始页只列出文件。
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("open-page", 0usize), cx);
        })
        .unwrap();
        settle(cx);
        panel.update(cx, |panel, cx| {
            assert_eq!(panel.pages, [Page::Files]);
            panel
                .files
                .update(cx, |_, cx| cx.emit(FilesEvent::Open(file.clone())));
        });
        settle(cx);
        cx.update_window(window.into(), |_, window, cx| window.render_frame(cx))
            .unwrap();
        panel.update(cx, |panel, cx| {
            let pages = [Page::Files, Page::File(file.clone())];
            assert_eq!((panel.active, &panel.pages[..]), (1, &pages[..]));
            panel.keep(cx);
        });

        // 重新打开会话时和离开时一样。
        let (window, again) = open(&store, &folder, true, cx);
        settle(cx);
        again.read_with(cx, |panel, _| {
            assert!(panel.open);
            assert_eq!((panel.active, panel.pages.len()), (1, 2));
        });
        for left in [1, 0] {
            cx.update_window(window.into(), |_, window, cx| {
                window.render_frame(cx);
                window.click(("close-tab", left), cx);
            })
            .unwrap();
            again.read_with(cx, |panel, _| assert_eq!(panel.pages.len(), left));
        }
        again.read_with(cx, |panel, _| assert!(!panel.open, "没有标签就收起"));

        let key = again.read_with(cx, |panel, _| panel.key());
        let saved = || {
            futures_executor::block_on(store.setting(&key))
                .unwrap()
                .unwrap()
        };
        assert!(saved().is_some());
        drop(store.delete_session("s"));
        assert_eq!(saved(), None, "删除会话时一起删掉");
        fs::remove_dir_all(&folder).unwrap();
    }
}
