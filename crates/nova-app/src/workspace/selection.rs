//! 一次整理多个会话：移到项目、归档或删除。

use gpui_kit::{
    assets::IconName as Lucide,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        menu::{DropdownMenu as _, PopupMenuItem},
    },
    prelude::*,
    *,
};
use nova_core::tr;
use nova_store::Place;

use super::Workspace;

impl Workspace {
    /// 进入或退出多选。
    pub(super) fn select_several(&mut self, selecting: bool, cx: &mut Context<Self>) {
        self.sidebar.selected = selecting.then(Vec::new);
        cx.notify();
    }

    /// 不管光标在哪里都能用的按键：Esc 退出多选和搜索，Ctrl+K 搜索，Ctrl+N 新建。
    /// 开着对话框时不管；在终端里，Ctrl 开头的键留给终端。
    pub(super) fn watch_keys(&self, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        cx.intercept_keystrokes(move |event, window, cx| {
            if window.has_active_dialog(cx) {
                return;
            }
            let Keystroke { modifiers, key, .. } = &event.keystroke;
            let in_terminal = event.context_stack.iter().any(|c| c.contains("Terminal"));
            let _ = this.update(cx, |this, cx| match key.as_str() {
                "escape" if this.sidebar.selected.is_some() => this.select_several(false, cx),
                "escape" if this.search.focus_handle(cx).is_focused(window) => {
                    this.toggle_search(window, cx);
                    this.focus_chat(window, cx);
                }
                "k" if *modifiers == Modifiers::control() && !in_terminal => {
                    cx.stop_propagation();
                    this.open_search(window, cx);
                }
                "n" if *modifiers == Modifiers::control() && !in_terminal => {
                    cx.stop_propagation();
                    this.new_chat(window, cx);
                }
                _ => {}
            });
        })
        .detach();
    }

    /// 改变选中会话的位置，然后退出选择。
    pub(super) fn change_selected(&mut self, change: impl Fn(&mut Place), cx: &mut Context<Self>) {
        for id in self.sidebar.selected.take().unwrap_or_default() {
            self.change_place(&id, &change, cx);
        }
        cx.notify();
    }

    fn delete_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for id in self.sidebar.selected.take().unwrap_or_default() {
            self.delete(&id, window, cx);
        }
        cx.notify();
    }

    /// 选择多个会话时，侧边栏底部的操作。
    pub(super) fn render_selection(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let count = self.sidebar.selected.as_ref()?.len();
        let (this, projects) = (cx.weak_entity(), self.project_choices(cx));
        let moving = Button::new("selected-move")
            .ghost()
            .small()
            .icon(Lucide::FolderInput)
            .tooltip(tr("移到项目", "Move to project"))
            .disabled(count == 0)
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
                let out = (tr("不放进项目", "No project").into(), String::new());
                let named = projects.iter().map(|p| (p.name.clone(), p.key.clone()));
                let menu = menu.scrollable(true).max_h(px(360.));
                named.chain([out]).fold(menu, |menu, (name, key)| {
                    let this = this.clone();
                    menu.item(PopupMenuItem::new(name).on_click(move |_, _, cx| {
                        let into = |place: &mut Place| {
                            place.project = Some(key.clone());
                            place.archived = false;
                        };
                        let _ = this.update(cx, |this, cx| this.change_selected(into, cx));
                    }))
                })
            });
        let archive = Button::new("selected-archive")
            .ghost()
            .small()
            .icon(Lucide::Archive)
            .tooltip(tr("归档", "Archive"))
            .disabled(count == 0)
            .on_click(cx.listener(|this, _, _, cx| {
                this.change_selected(|place| place.archived = true, cx)
            }));
        let this = cx.weak_entity();
        let delete = Button::new("selected-delete")
            .ghost()
            .small()
            .icon(Lucide::Trash)
            .tooltip(tr("删除", "Delete"))
            .disabled(count == 0)
            .on_click(move |_, window, cx| Self::confirm_delete_selected(&this, count, window, cx));
        let cancel = Button::new("selected-cancel")
            .outline()
            .small()
            .label(tr("取消", "Cancel"))
            .tooltip(tr("退出选择，也可以按 Esc", "Stop selecting, or press Esc"))
            .on_click(cx.listener(|this, _, _, cx| this.select_several(false, cx)));
        let title = match count {
            0 => tr("点对话来选", "Pick chats").to_string(),
            _ => format!("{} {count}", tr("已选", "Selected")),
        };
        Some(
            div()
                .pl_3()
                .pr_1()
                .py_1()
                .flex()
                .items_center()
                .rounded_md()
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().background)
                .text_sm()
                .child(div().flex_1().min_w_0().truncate().child(title))
                .child(moving)
                .child(archive)
                .child(delete)
                .child(div().ml_1().child(cancel))
                .into_any_element(),
        )
    }

    fn confirm_delete_selected(
        this: &WeakEntity<Self>,
        count: usize,
        window: &mut Window,
        cx: &mut App,
    ) {
        let this = this.clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title(format!(
                    "{} {count} {}",
                    tr("删除选中的", "Delete"),
                    tr("个对话？", "chats?")
                ))
                .description(tr(
                    "会被永久删除，无法恢复。只是想收起来的话，可以用归档。",
                    "They will be permanently deleted. To only put them away, archive them.",
                ))
                .show_cancel(true)
                .cancel_text(tr("取消", "Cancel"))
                .ok_text(tr("删除", "Delete"))
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| this.delete_selected(window, cx));
                    true
                })
        });
    }
}
