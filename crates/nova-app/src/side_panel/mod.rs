//! 右侧栏。外框、标签页和文件由 Nova 统一做，不分是哪一家 AI；
//! 会话只通过 [`Source`] 提供自己有的内容，没有的标签就不出现。

mod files;
mod preview;
mod progress;

use std::{collections::HashMap, path::PathBuf, rc::Rc};

use gpui_kit::{
    component::{
        ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        resizable::{h_resizable, resizable_panel},
    },
    prelude::*,
    *,
};
use nova_core::tr;
use nova_store::Store;
use serde::{Deserialize, Serialize};

use self::{
    files::{FilesEvent, FilesView, file_icon, relative},
    preview::FilePreview,
};
use crate::agent::ChangesView;

pub use progress::{Progress, Step, StepState, plan_steps};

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
    pub progress: Option<Rc<dyn Fn(&App) -> Progress>>,
    pub changes: Option<Entity<ChangesView>>,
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
}

/// 存下来的样子，下次打开这个会话时恢复。
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct Saved {
    open: bool,
    pages: Vec<Page>,
    active: usize,
    /// 聊天里选过的文件夹。有工作文件夹的会话不用它。
    folder: Option<PathBuf>,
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
    pickable: bool,
    previews: HashMap<PathBuf, Entity<FilePreview>>,
    window: AnyWindowHandle,
    tabs_scroll: ScrollHandle,
    /// 会话已经存下来了。没发过消息的会话不留记录。
    keep: bool,
    _subscription: Subscription,
}

/// 居中的一句说明。
fn hint(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    div()
        .size_full()
        .p_6()
        .flex()
        .items_center()
        .justify_center()
        .text_center()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
        .into_any_element()
}

impl SidePanel {
    /// `folder` 是工作文件夹。`pickable` 表示没有固定的工作文件夹，可以由用户选一个来看。
    pub fn new(
        session: String,
        store: Store,
        source: Source,
        folder: Option<PathBuf>,
        pickable: bool,
        restored: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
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
            pickable,
            previews: HashMap::new(),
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
                if this.pickable {
                    this.files
                        .update(cx, |files, cx| files.set_folder(saved.folder, cx));
                }
                this.pages = saved.pages;
                this.pages.retain(|page| this.source.offers(page));
                this.active = saved.active.min(this.pages.len().saturating_sub(1));
                this.open = saved.open && !this.pages.is_empty();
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
        let saved = Saved {
            open: self.open,
            pages: self.pages.clone(),
            active: self.active,
            folder: folder.filter(|_| self.pickable),
        };
        // 路径里有无法用文字表示的字符时存不下来，下次从头开始就行。
        if let Ok(text) = serde_json::to_string(&saved) {
            drop(self.store.set_setting(&self.key(), text));
        }
    }

    pub fn language_changed(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.files
            .update(cx, |files, cx| files.language_changed(window, cx));
        cx.notify();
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
        let window = self.window;
        self.previews
            .entry(path.clone())
            .or_insert_with(|| cx.new(|cx| FilePreview::new(path, name, window, cx)))
            .clone()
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
        if let Page::File(path) = self.pages.remove(index) {
            self.previews.remove(&path);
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

    fn label(page: &Page) -> SharedString {
        match page {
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
        }
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = self.pages.iter().enumerate().map(|(index, page)| {
            let active = index == self.active;
            let name = div().max_w(px(140.)).truncate().child(Self::label(page));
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
                Button::new("close-panel")
                    .ghost()
                    .small()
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
        ];
        let cards = choices
            .into_iter()
            .filter(|(page, _)| self.source.offers(page))
            .enumerate()
            .map(|(index, (page, about))| {
                let (icon, label) = (Self::icon(&page), Self::label(&page));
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
                    .on_click(cx.listener(move |this, _, _, cx| this.show(page.clone(), cx)))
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
            Page::Start | Page::Files | Page::File(_) => true,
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.pages.get(self.active) {
            None | Some(Page::Start) => self.render_start(cx),
            Some(Page::Progress) => {
                let progress = self.source.progress.as_ref();
                progress::render(progress.map(|read| read(cx)).unwrap_or_default(), cx)
            }
            Some(Page::Changes) => match &self.source.changes {
                Some(changes) => changes.clone().into_any_element(),
                None => div().into_any_element(),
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
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .child(self.render_tabs(cx))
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
    use std::{fs, path::PathBuf, time::Duration};

    use gpui_kit::{
        AppContext as _, Entity, TestAppContext, WindowHandle, base::Root, test::TestWindowExt as _,
    };
    use nova_store::{SessionSummary, Store};

    use super::{Page, SidePanel, files::FilesEvent};

    fn open(
        store: &Store,
        folder: &PathBuf,
        restored: bool,
        cx: &mut TestAppContext,
    ) -> (WindowHandle<Root>, Entity<SidePanel>) {
        cx.executor().allow_parking();
        let (store, folder) = (store.clone(), Some(folder.clone()));
        let mut panel = None;
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| {
                let source = Default::default();
                SidePanel::new(
                    "s".into(),
                    store,
                    source,
                    folder,
                    false,
                    restored,
                    window,
                    cx,
                )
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
