//! 消息中心：公告，以及发给自己的消息。

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
    },
    prelude::*,
    *,
};
use jiff::{Timestamp, tz::TimeZone};
use nova_core::tr;
use nova_providers::{InboxItem, Level};

use crate::account::Account;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Announcements,
    Mine,
}

pub struct MessagesView {
    account: Entity<Account>,
    tab: Tab,
}

/// 用户所在时区的时间。
fn time(at: i64) -> String {
    Timestamp::from_second(at)
        .map(|at| {
            at.to_zoned_datetime(TimeZone::system())
                .strftime("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

impl MessagesView {
    pub fn new(account: Entity<Account>, cx: &mut Context<Self>) -> Self {
        cx.observe(&account, |_, _, cx| cx.notify()).detach();
        Self {
            account,
            tab: Tab::default(),
        }
    }

    /// 打开时先看有没读内容的那一栏，并查一次新消息。
    pub fn open(&mut self, cx: &mut Context<Self>) {
        let unread = |tab| self.unread(tab, cx) > 0;
        self.tab = match !unread(Tab::Announcements) && unread(Tab::Mine) {
            true => Tab::Mine,
            false => Tab::Announcements,
        };
        self.account.update(cx, |account, cx| account.poll(cx));
        cx.notify();
    }

    fn items<'a>(&self, tab: Tab, cx: &'a App) -> impl Iterator<Item = &'a InboxItem> {
        let inbox = self.account.read(cx).inbox().iter();
        inbox.filter(move |item| item.is_announcement() == (tab == Tab::Announcements))
    }

    fn unread(&self, tab: Tab, cx: &App) -> usize {
        match self.account.read(cx).email() {
            Some(_) => self.items(tab, cx).filter(|item| !item.read).count(),
            None => 0,
        }
    }

    fn mark_read(&self, ids: Vec<String>, cx: &mut Context<Self>) {
        self.account
            .update(cx, |account, cx| account.mark_read(ids, cx));
    }

    fn render_item(&self, item: &InboxItem, signed_in: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, border, info) = (theme.muted_foreground, theme.border, theme.info);
        let level = match item.level {
            Level::Info => None,
            Level::Important => Some((tr("重要", "Important"), theme.warning)),
            Level::Urgent => Some((tr("紧急", "Urgent"), theme.danger)),
        };
        let unread = signed_in && !item.read;
        // 只认 https，别的链接不显示。
        let link = item.link.clone().filter(|url| url.starts_with("https://"));
        div()
            .p_4()
            .flex()
            .flex_col()
            .gap_2()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .children(unread.then(|| div().flex_none().size_2().rounded_full().bg(info)))
                    .children(level.map(|(label, color)| {
                        div().flex_none().text_xs().text_color(color).child(label)
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_semibold()
                            .child(SharedString::from(item.title.clone())),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(muted)
                            .child(time(item.at)),
                    ),
            )
            .child(div().child(SharedString::from(item.body.clone())))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .children(link.map(|url| {
                        Button::new(SharedString::from(format!("open-{}", item.id)))
                            .label(tr("查看详情", "Read more"))
                            .tooltip(url.clone())
                            .on_click(move |_, _, cx| cx.open_url(&url))
                    }))
                    .children(unread.then(|| {
                        let id = item.id.clone();
                        Button::new(SharedString::from(format!("read-{}", item.id)))
                            .ghost()
                            .label(tr("标为已读", "Mark as read"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.mark_read(vec![id.clone()], cx)
                            }))
                    })),
            )
            .into_any_element()
    }
}

impl Render for MessagesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let account = self.account.read(cx);
        let signed_in = account.email().is_some();
        let unread: Vec<String> = match signed_in {
            true => account
                .inbox()
                .iter()
                .filter(|item| !item.read)
                .map(|item| item.id.clone())
                .collect(),
            false => Vec::new(),
        };
        let items: Vec<InboxItem> = self.items(self.tab, cx).cloned().collect();
        let empty = match (self.tab, signed_in) {
            (Tab::Announcements, _) => tr("现在没有公告", "No announcements right now"),
            (Tab::Mine, true) => tr("没有发给你的消息", "No messages for you"),
            (Tab::Mine, false) => tr(
                "登录后，这里会显示余额提醒等发给你的消息",
                "Once you sign in, messages for you, such as balance reminders, appear here",
            ),
        };
        let tabs = [
            (Tab::Announcements, tr("公告", "Announcements")),
            (Tab::Mine, tr("我的消息", "My messages")),
        ]
        .map(|(tab, label)| {
            let label: SharedString = match self.unread(tab, cx) {
                0 => label.into(),
                count => format!("{label} ({count})").into(),
            };
            Button::new(("messages-tab", tab as usize))
                .label(label)
                .selected(tab == self.tab)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.tab = tab;
                    cx.notify();
                }))
        });
        let content = div()
            .p_8()
            .max_w(px(720.))
            .flex()
            .flex_col()
            .gap_4()
            .child(div().text_xl().child(tr("消息", "Messages")))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .children(tabs)
                    .child(div().flex_1())
                    .child(
                        Button::new("read-all")
                            .ghost()
                            .label(tr("全部标为已读", "Mark all as read"))
                            .disabled(unread.is_empty())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.mark_read(unread.clone(), cx)
                            })),
                    ),
            )
            .children(
                items
                    .is_empty()
                    .then(|| div().py_8().text_color(muted).child(empty)),
            )
            .children(
                items
                    .iter()
                    .map(|item| self.render_item(item, signed_in, cx))
                    .collect::<Vec<_>>(),
            );
        div()
            .id("messages-scroll")
            .size_full()
            .overflow_y_scroll()
            .child(content)
    }
}
