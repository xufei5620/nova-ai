//! 回复下面的邮件草稿：看、改、发送。只有这里的按钮能把信发出去。

use gpui_kit::{
    assets::IconName as Lucide,
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        clipboard::Clipboard,
        dialog::{DialogAction, DialogFooter},
        input::{Input, InputState, Textarea, TextareaState},
    },
    prelude::*,
    *,
};
use nova_core::{NoteKind, tr};
use nova_mail::Draft;

use super::{ChatEvent, ChatView};

/// 一封草稿在哪里：第几条消息，以及卡片的编号。
pub(super) type Place = (usize, String);

/// 发送中，或者没发出去的原因。
pub(super) enum Sending {
    Busy,
    Failed(SharedString),
}

fn people(text: &str) -> Vec<String> {
    let parts = text.split([',', ';', '，', '；', '\n']);
    let parts = parts.map(|part| part.trim().to_string());
    parts.filter(|part| !part.is_empty()).collect()
}

impl ChatView {
    fn draft_at(&self, place: &Place) -> Option<Draft> {
        let notes = &self.session.messages().get(place.0)?.notes;
        match &notes.iter().find(|note| note.id == place.1)?.kind {
            NoteKind::Card { data, .. } => serde_json::from_str(data).ok(),
            _ => None,
        }
    }

    fn set_draft_at(&mut self, place: &Place, draft: &Draft, cx: &mut Context<Self>) {
        let data = serde_json::to_string(draft).unwrap_or_default();
        if self.session.update_card(place.0, &place.1, data) {
            self.save(place.0, cx);
            self.remeasure(place.0, cx);
        }
        cx.notify();
    }

    pub(super) fn send_mail(&mut self, place: Place, cx: &mut Context<Self>) {
        let draft = self.draft_at(&place).filter(|draft| draft.sent.is_none());
        let (Some(draft), Some((bots, _))) = (draft, &self.bot) else {
            return;
        };
        if matches!(self.mail.get(&place), Some(Sending::Busy)) {
            return;
        }
        let Some(mailbox) = bots.read(cx).mailbox(&draft.account) else {
            let reason = tr(
                "这个邮箱已经断开，请先重新连接",
                "This mailbox is disconnected. Connect it again first",
            );
            self.mail.insert(place, Sending::Failed(reason.into()));
            cx.notify();
            return;
        };
        self.mail.insert(place.clone(), Sending::Busy);
        self.remeasure(place.0, cx);
        cx.notify();
        // 留住这个对话：发到一半切走了，也要记下已经发出，免得再发一遍。
        let this = cx.entity();
        cx.spawn(async move |_, cx| {
            let letter = draft.clone();
            let send = nova_providers::runtime().spawn(async move {
                nova_mail::send(&mailbox.account, &mailbox.password, &letter).await
            });
            let result = send.await.unwrap_or_else(|e| Err(e.to_string()));
            this.update(cx, |this, cx| {
                // 发的时候用户可能重新生成了回复，同一个位置已经是另一封。
                if this.draft_at(&place).as_ref() != Some(&draft) {
                    this.mail.remove(&place);
                    return;
                }
                match result {
                    Ok(()) => {
                        this.mail.remove(&place);
                        let now = jiff::ZonedDateTime::now();
                        let sent = Some(now.strftime("%Y-%m-%d %H:%M").to_string());
                        this.set_draft_at(&place, &Draft { sent, ..draft }, cx);
                    }
                    Err(reason) => {
                        this.mail
                            .insert(place.clone(), Sending::Failed(reason.into()));
                        this.remeasure(place.0, cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn edit_mail(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.draft_at(&place) else {
            return;
        };
        let to = cx.new(|cx| InputState::new(window, cx).default_value(draft.to.join(", ")));
        let subject = cx.new(|cx| InputState::new(window, cx).default_value(draft.subject.clone()));
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(8, 18)
                .default_value(draft.body.clone())
        });
        let this = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let (this, place, draft) = (this.clone(), place.clone(), draft.clone());
            let inputs = (to.clone(), subject.clone(), body.clone());
            let field = |label: &'static str, input: AnyElement| {
                div().flex().flex_col().gap_1().child(label).child(input)
            };
            dialog
                .title(tr("修改邮件", "Edit mail"))
                .w(px(640.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(field(
                            tr("收件人", "To"),
                            Input::new(&to)
                                .id("mail-to")
                                .aria_label(tr("收件人", "To"))
                                .into_any_element(),
                        ))
                        .child(field(
                            tr("标题", "Subject"),
                            Input::new(&subject)
                                .id("mail-subject")
                                .aria_label(tr("标题", "Subject"))
                                .into_any_element(),
                        ))
                        .child(field(
                            tr("正文", "Text"),
                            Textarea::new(&body)
                                .aria_label(tr("正文", "Text"))
                                .into_any_element(),
                        )),
                )
                .footer(
                    DialogFooter::new().child(
                        DialogAction::new().child(
                            Button::new("mail-save")
                                .primary()
                                .label(tr("保存修改", "Save changes")),
                        ),
                    ),
                )
                .on_ok(move |_, _, cx| {
                    let (to, subject, body) = &inputs;
                    let to = people(&to.read(cx).value());
                    let draft = Draft {
                        // 换了收件人，原来的提醒就不对了。
                        warning: match to == draft.to {
                            true => draft.warning.clone(),
                            false => String::new(),
                        },
                        to,
                        subject: subject.read(cx).value().trim().to_string(),
                        body: body.read(cx).value().to_string(),
                        ..draft.clone()
                    };
                    let _ = this.update(cx, |this, cx| {
                        // 对话框开着的时候可能已经点了发送。
                        let sent = this.draft_at(&place).is_none_or(|now| now.sent.is_some());
                        if !sent && !matches!(this.mail.get(&place), Some(Sending::Busy)) {
                            this.mail.remove(&place);
                            this.set_draft_at(&place, &draft, cx);
                        }
                    });
                    true
                })
        });
    }

    pub(super) fn render_mail(
        &self,
        id: usize,
        place: Place,
        draft: Draft,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let state = self.mail.get(&place);
        let busy = matches!(state, Some(Sending::Busy));
        let error = match state {
            Some(Sending::Failed(reason)) => Some(reason.clone()),
            _ => draft.bad_address().map(|bad| {
                let text = tr("收件地址不对", "Not a valid address");
                format!("{text}: {bad}").into()
            }),
        };
        let row = |label: &'static str, text: String| {
            div()
                .flex()
                .gap_2()
                .text_sm()
                .child(div().flex_none().w(px(56.)).text_color(muted).child(label))
                .child(div().flex_1().min_w_0().child(SharedString::from(text)))
        };
        let ready = !busy && !draft.to.is_empty() && draft.bad_address().is_none();
        let actions = match &draft.sent {
            Some(sent) => div()
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .child(
                    Icon::new(IconName::Check)
                        .small()
                        .text_color(cx.theme().success),
                )
                .child(format!("{} {sent}", tr("已发送", "Sent"))),
            None => {
                let (send, edit) = (place.clone(), place.clone());
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new(("mail-send", id))
                            .small()
                            .primary()
                            .icon(Lucide::Send)
                            .label(tr("发送", "Send"))
                            .loading(busy)
                            .disabled(!ready)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.send_mail(send.clone(), cx)),
                            ),
                    )
                    .child(
                        Button::new(("mail-edit", id))
                            .small()
                            .label(tr("修改", "Edit"))
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.edit_mail(edit.clone(), window, cx)
                            })),
                    )
                    .child(Clipboard::new(("mail-copy", id)).value(draft.body.clone()))
            }
        };
        div()
            .mt_2()
            .p_3()
            .flex()
            .flex_col()
            .gap_1()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .child(row(tr("发件人", "From"), draft.account.clone()))
            .child(row(tr("收件人", "To"), draft.to.join(", ")))
            .child(row(tr("标题", "Subject"), draft.subject.clone()))
            .child(
                div()
                    .my_2()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(SharedString::from(draft.body.clone())),
            )
            .when(!draft.warning.is_empty() && draft.sent.is_none(), |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().warning)
                        .child(SharedString::from(draft.warning.clone())),
                )
            })
            .children(error.map(|error| div().text_sm().text_color(cx.theme().danger).child(error)))
            .child(actions)
            .into_any_element()
    }

    /// 还没有连接邮箱。
    pub(super) fn render_connect_mail(&self, id: usize, cx: &mut Context<Self>) -> AnyElement {
        let connected = self
            .bot
            .as_ref()
            .is_some_and(|(bots, _)| !bots.read(cx).mailboxes().is_empty());
        let text = match connected {
            true => tr(
                "邮箱已经连接，再说一次就行。",
                "Your mailbox is connected. Just ask again.",
            ),
            false => tr(
                "先连接邮箱，bot 才能看信。",
                "Connect a mailbox first so the bot can read mail.",
            ),
        };
        div()
            .mt_2()
            .p_3()
            .flex()
            .items_center()
            .gap_3()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .child(Icon::new(Lucide::Mail))
            .child(div().flex_1().child(text))
            .when(!connected, |this| {
                this.child(
                    Button::new(("connect-mail", id))
                        .small()
                        .primary()
                        .label(tr("连接邮箱", "Connect mailbox"))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(ChatEvent::ConnectMail))),
                )
            })
            .into_any_element()
    }
}
