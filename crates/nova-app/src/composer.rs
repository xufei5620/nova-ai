//! 聊天和 Claude Code、Codex 共用的输入框外观。

use std::path::Path;

use gpui_kit::{
    component::{
        ActiveTheme as _, Icon, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        menu::{DropdownMenu as _, PopupMenuItem},
    },
    prelude::*,
    *,
};
use nova_agents::AgentKind;
use nova_core::tr;
use nova_store::Project;

use crate::agent::{brand_icon, menu_item};

/// 圆角外框：上面是附件和文字，下面一排小按钮，`left` 靠左，`right` 靠右。
/// 里面的 `Textarea` 要用 `.appearance(false)` 去掉自己的边框。
/// `place` 是新对话才有的一条，选在哪个项目里做，见 [`place_picker`]。
pub fn composer(
    place: Option<AnyElement>,
    attachments: Option<AnyElement>,
    input: impl IntoElement,
    left: Vec<AnyElement>,
    right: Vec<AnyElement>,
    cx: &App,
) -> Div {
    let place = place.map(|place| {
        div()
            .mx_4()
            .px_2()
            .py_1()
            .flex()
            .rounded_t_xl()
            .bg(cx.theme().muted)
            .child(place)
    });
    let input = div()
        .w_full()
        .p_2()
        .flex()
        .flex_col()
        .gap_1()
        .rounded_2xl()
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().background)
        .shadow_sm()
        .children(attachments)
        .child(div().w_full().child(input))
        .child(
            div()
                .flex()
                // 右边只有发送按钮时，它留在原位，左边的自己换行。
                .when(right.len() > 1, |this| this.flex_wrap())
                .items_end()
                .justify_between()
                .gap_1()
                .child(
                    div()
                        .min_w_0()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .children(left),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_1()
                        .children(right),
                ),
        );
    div().w_full().children(place).child(input)
}

/// 新对话在哪里做。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaceChoice {
    /// 侧边栏里的项目，或者用过的文件夹。
    Project(Project),
    /// 打开系统的选择框，挑一个文件夹。
    PickFolder,
    /// 不放进任何项目。
    Nowhere,
}

/// 项目是电脑上的文件夹，不只是分组。
pub fn is_folder(project: &Project) -> bool {
    Path::new(&project.key).is_absolute()
}

/// 用过的文件夹，名字取最后一段。
pub fn folder_project(path: &Path) -> Project {
    let key = path.to_string_lossy().into_owned();
    let name = path.file_name().map(|name| name.to_string_lossy().into());
    Project {
        name: name.unwrap_or_else(|| key.clone()),
        key,
    }
}

/// 选项目或文件夹。打开菜单时才用 `projects` 取列表。`optional` 表示可以不选。
pub fn place_picker(
    current: Option<Project>,
    optional: bool,
    projects: impl Fn(&App) -> Vec<Project> + 'static,
    choose: impl Fn(PlaceChoice, &mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    let label = match &current {
        Some(project) => project.name.clone(),
        None => tr("选择项目", "Choose a project").into(),
    };
    Button::new("place")
        .ghost()
        .small()
        .icon(IconName::Folder)
        .label(label)
        .tooltip(match &current {
            Some(project) if is_folder(project) => project.key.clone(),
            _ => tr("选择在哪里做", "Choose where to work").into(),
        })
        .dropdown_caret(true)
        .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, cx| {
            let mut menu = menu.scrollable(true).max_h(px(360.));
            // 放在最上面：项目多的时候，放在底下要翻到头才看得到。
            let pick = choose.clone();
            menu = menu.item(
                PopupMenuItem::new(tr("选择文件夹…", "Choose a folder…"))
                    .icon(Icon::new(gpui_kit::assets::IconName::FolderPlus))
                    .on_click(move |_, window, cx| pick(PlaceChoice::PickFolder, window, cx)),
            );
            if optional && current.is_some() {
                let clear = choose.clone();
                menu = menu.item(
                    PopupMenuItem::new(tr("不放进项目", "No project"))
                        .icon(IconName::Close)
                        .on_click(move |_, window, cx| clear(PlaceChoice::Nowhere, window, cx)),
                );
            }
            let projects = projects(cx);
            if !projects.is_empty() {
                menu = menu.separator();
            }
            for project in projects {
                let hint = if is_folder(&project) {
                    project.key.clone()
                } else {
                    String::new()
                };
                let (choose, chosen) = (choose.clone(), project.clone());
                let checked = current.as_ref().is_some_and(|now| now.key == project.key);
                menu = menu.item(menu_item(project.name, hint).checked(checked).on_click(
                    move |_, window, cx| choose(PlaceChoice::Project(chosen.clone()), window, cx),
                ));
            }
            menu
        })
        .into_any_element()
}

/// 由谁来回答或干活。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Worker {
    Chat,
    Agent(AgentKind),
    /// 几个 AI 分工。
    Team,
}

impl Worker {
    fn all() -> impl Iterator<Item = Self> {
        [Self::Chat]
            .into_iter()
            .chain(AgentKind::ALL.into_iter().map(Self::Agent))
            .chain([Self::Team])
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Chat => tr("聊天", "Chat"),
            Self::Agent(kind) => kind.label(),
            Self::Team => tr("几个 AI 分工", "A team of AIs"),
        }
    }

    fn icon(self) -> Icon {
        match self {
            Self::Chat => Icon::new(gpui_kit::assets::IconName::MessageCircle),
            Self::Agent(kind) => brand_icon(kind),
            Self::Team => Icon::new(gpui_kit::assets::IconName::Users),
        }
    }
}

/// 选择由谁来做。开始之后再换，会开一个新会话。
pub fn worker_picker(
    current: Worker,
    choose: impl Fn(Worker, &mut Window, &mut App) + Clone + 'static,
) -> impl IntoElement {
    Button::new("worker")
        .ghost()
        .small()
        .icon(current.icon())
        .label(current.label())
        .tooltip(tr("选择由谁来做", "Choose who does the work"))
        .dropdown_caret(true)
        .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
            Worker::all().fold(menu, |menu, worker| {
                let choose = choose.clone();
                menu.item(
                    PopupMenuItem::new(worker.label())
                        .icon(worker.icon())
                        .checked(worker == current)
                        .on_click(move |_, window, cx| choose(worker, window, cx)),
                )
            })
        })
}

/// 输入框里的发送按钮。
pub fn send_button(id: &'static str) -> Button {
    Button::new(id)
        .primary()
        .small()
        .icon(IconName::ArrowUp)
        .tooltip(tr(
            "发送（Enter），换行按 Shift+Enter",
            "Send (Enter). Shift+Enter adds a line",
        ))
}

/// 输入框里的停止按钮，出现在发送按钮原来的位置。双击发送时，第二下不算要停止。
pub fn stop_button(
    id: &'static str,
    stop: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    Button::new(id)
        .on_click(move |event, window, cx| {
            if event.click_count() < 2 {
                stop(event, window, cx);
            }
        })
        .small()
        .icon(Icon::new(gpui_kit::assets::IconName::Square))
        .tooltip(tr("停止", "Stop"))
}
