//! 聊天和 Claude Code、Codex 共用的输入框外观。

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

use crate::agent::brand_icon;

/// 圆角外框：上面是附件和文字，下面一排小按钮，`left` 靠左，`right` 靠右。
/// 里面的 `Textarea` 要用 `.appearance(false)` 去掉自己的边框。
pub fn composer(
    attachments: Option<AnyElement>,
    input: impl IntoElement,
    left: Vec<AnyElement>,
    right: Vec<AnyElement>,
    cx: &App,
) -> Div {
    div()
        .w_full()
        .p_2()
        .flex()
        .flex_col()
        .gap_1()
        .rounded_xl()
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().background)
        .shadow_sm()
        .children(attachments)
        .child(div().w_full().child(input))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_1()
                .child(div().flex().items_center().gap_1().children(left))
                .child(div().flex().items_center().gap_1().children(right)),
        )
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
        .tooltip(tr("发送", "Send"))
}

/// 输入框里的停止按钮。
pub fn stop_button(id: &'static str) -> Button {
    Button::new(id)
        .small()
        .icon(Icon::new(gpui_kit::assets::IconName::Square))
        .tooltip(tr("停止", "Stop"))
}
