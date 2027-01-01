use std::collections::BTreeSet;

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Textarea, TextareaState},
    },
    prelude::*,
    *,
};
use nova_agents::{FieldAnswer, QuestionRequest};
use nova_core::tr;

/// 用户的回答。`None` 表示跳过，由它自己决定。
pub struct Answered(pub u64, pub Option<Vec<FieldAnswer>>);

/// Claude Code 或 Codex 问用户的问题：点选项，也可以自己写。
pub struct QuestionCard {
    request: QuestionRequest,
    selected: Vec<BTreeSet<usize>>,
    inputs: Vec<Option<Entity<TextareaState>>>,
}

impl EventEmitter<Answered> for QuestionCard {}

impl QuestionCard {
    pub fn new(request: QuestionRequest, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let inputs = request
            .fields
            .iter()
            .map(|field| {
                field.free_text.then(|| {
                    let placeholder = if field.choices.is_empty() {
                        tr("写下你的回答", "Type your answer")
                    } else {
                        tr("或者自己写", "Or type your own")
                    };
                    cx.new(|cx| {
                        TextareaState::new(window, cx)
                            .auto_grow(1, 4)
                            .placeholder(placeholder)
                    })
                })
            })
            .collect();
        Self {
            selected: vec![BTreeSet::new(); request.fields.len()],
            request,
            inputs,
        }
    }

    pub fn key(&self) -> u64 {
        self.request.key
    }

    fn answers(&self, cx: &App) -> Vec<FieldAnswer> {
        self.request
            .fields
            .iter()
            .enumerate()
            .map(|(index, field)| FieldAnswer {
                selected: self.selected[index]
                    .iter()
                    .map(|choice| field.choices[*choice].value.clone())
                    .collect(),
                text: self.inputs[index]
                    .as_ref()
                    .map(|input| input.read(cx).value().to_string())
                    .unwrap_or_default(),
            })
            .collect()
    }

    fn choose(&mut self, field: usize, choice: usize, cx: &mut Context<Self>) {
        let selected = &mut self.selected[field];
        if !selected.remove(&choice) {
            if !self.request.fields[field].multiple {
                selected.clear();
            }
            selected.insert(choice);
        }
        // 只有一个单选题时，点了就是回答，不用再点一次。
        let only = &self.request.fields[0];
        if self.request.fields.len() == 1 && !only.multiple && !self.selected[0].is_empty() {
            cx.emit(Answered(self.key(), Some(self.answers(cx))));
        }
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        cx.emit(Answered(self.key(), Some(self.answers(cx))));
    }
}

impl Render for QuestionCard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let fields = &self.request.fields;
        // 问题写在字段里时，开头只是一句套话。
        let titled = fields.len() > 1 || fields[0].title.chars().count() > 12;
        let heading = if titled {
            tr("需要你回答几个问题", "A few questions for you").to_string()
        } else {
            self.request.message.clone()
        };
        let rows: Vec<_> = fields
            .iter()
            .enumerate()
            .map(|(index, field)| {
                let choices = field.choices.iter().enumerate().map(|(at, choice)| {
                    let selected = self.selected[index].contains(&at);
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Button::new(SharedString::from(format!("answer-{index}-{at}")))
                                .small()
                                .label(choice.label.clone())
                                .selected(selected)
                                .when(selected, |button| button.icon(IconName::Check))
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.choose(index, at, cx)),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .text_color(muted)
                                .child(SharedString::from(choice.description.clone())),
                        )
                });
                let hint = [field.title.as_str(), field.description.as_str()];
                let hint = hint.iter().filter(|text| titled && !text.is_empty());
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(hint.enumerate().map(|(line, text)| {
                        div()
                            .when(line > 0, |this| this.text_sm().text_color(muted))
                            .child(SharedString::from(text.to_string()))
                    }))
                    .children(field.multiple.then(|| {
                        div()
                            .text_sm()
                            .text_color(muted)
                            .child(tr("可以选几个", "Choose one or more"))
                    }))
                    .children(choices.collect::<Vec<_>>())
                    .children(self.inputs[index].as_ref().map(|input| {
                        Textarea::new(input).aria_label(tr("自己写的回答", "Your own answer"))
                    }))
            })
            .collect();
        let empty = self.answers(cx).iter().all(FieldAnswer::is_empty);
        div()
            .id("question-card")
            .max_h(px(420.))
            .overflow_y_scroll()
            .p_3()
            .flex()
            .flex_col()
            .gap_3()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().primary)
            .child(SharedString::from(heading))
            .children(rows)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("send-answer")
                            .primary()
                            .small()
                            .label(tr("回答", "Answer"))
                            .disabled(empty)
                            .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                    )
                    .child(
                        Button::new("skip-question")
                            .ghost()
                            .small()
                            .label(tr("跳过，让它自己决定", "Skip and let it decide"))
                            .on_click(
                                cx.listener(|this, _, _, cx| cx.emit(Answered(this.key(), None))),
                            ),
                    ),
            )
    }
}
