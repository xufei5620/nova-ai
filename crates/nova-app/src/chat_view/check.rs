//! 回复下面的检查结果：原句和页码对不对，以及另外查了一遍查出什么。

use gpui_kit::{
    component::{
        ActiveTheme as _, Icon, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        spinner::Spinner,
    },
    prelude::*,
    *,
};
use nova_bots::{Checked, Problem, Quotes, WrongQuote};
use nova_core::tr;

use super::ChatView;

fn frame(cx: &App) -> Div {
    div()
        .mt_2()
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
        .rounded_lg()
        .border_1()
        .border_color(cx.theme().border)
        .text_sm()
}

fn title(icon: AnyElement, text: String) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(icon)
        .child(div().flex_1().min_w_0().child(SharedString::from(text)))
}

fn good(cx: &App) -> AnyElement {
    Icon::new(IconName::Check)
        .small()
        .text_color(cx.theme().success)
        .into_any_element()
}

fn bad(cx: &App) -> AnyElement {
    Icon::new(IconName::TriangleAlert)
        .small()
        .text_color(cx.theme().warning)
        .into_any_element()
}

/// 程序核对原句的结果。
pub(super) fn render_quotes(quotes: &Quotes, cx: &App) -> AnyElement {
    let wrong = quotes.wrong.len();
    let all = (quotes.right + wrong).to_string();
    if wrong == 0 {
        let text = tr(
            "{n} 处原句都在文件里找到了，页码也对",
            "All {n} quotes were found in the file on the pages given",
        );
        return frame(cx)
            .child(title(good(cx), text.replace("{n}", &all)))
            .into_any_element();
    }
    let text = tr(
        "{n} 处原句里有 {bad} 处对不上，用之前请先看一下原文",
        "{bad} of {n} quotes do not match the file. Check the original before using them",
    );
    let text = text
        .replace("{n}", &all)
        .replace("{bad}", &wrong.to_string());
    let rows = quotes.wrong.iter().map(|quote| {
        let WrongQuote { text, page, found } = quote;
        let reason = match found {
            Some(found) if *found > 0 => tr(
                "写的是第 {page} 页，实际在第 {found} 页",
                "Said to be on page {page}, but it is on page {found}",
            )
            .replace("{found}", &found.to_string()),
            // 文件没有分页，句子是对的。
            Some(_) => tr(
                "原文里有这句，但这个文件没有页码",
                "The sentence is there, but this file has no page numbers",
            )
            .into(),
            None => tr("文件里找不到这句话", "This sentence is not in the file").into(),
        };
        div()
            .pl_6()
            .child(SharedString::from(format!("“{text}”")))
            .child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(
                        reason.replace("{page}", &page.to_string()),
                    )),
            )
    });
    frame(cx)
        .child(title(bad(cx), text))
        .children(rows)
        .into_any_element()
}

/// 让 bot 按查出来的问题改。写成用户自己会说的话。
fn request(problems: &[Problem]) -> String {
    let lines = problems.iter().enumerate().map(|(index, one)| {
        let claim = match one.claim.trim() {
            "" => String::new(),
            claim => format!("“{claim}” "),
        };
        format!("{}. {claim}{}", index + 1, one.problem)
    });
    format!(
        "{}\n{}",
        tr(
            "检查时发现下面这些问题。请先核对说得对不对，对的就改，给我改好的完整版本：",
            "A check found these problems. See whether each is right, fix those that are, and give me the complete corrected version:",
        ),
        lines.collect::<Vec<_>>().join("\n")
    )
}

impl ChatView {
    pub(super) fn render_checked(
        &self,
        index: usize,
        checked: Checked,
        streaming: bool,
        last: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let by = |text: &str| text.replace("{by}", &checked.by);
        if checked.running {
            let (icon, text) = match streaming {
                true => (
                    Spinner::new().small().into_any_element(),
                    tr("正在独立查一遍（{by}）…", "Checking independently ({by})…"),
                ),
                false => (
                    Icon::new(IconName::Minus).small().into_any_element(),
                    tr("没有查完就停下了", "Stopped before the check finished"),
                ),
            };
            return frame(cx).child(title(icon, by(text))).into_any_element();
        }
        if let Some(reason) = &checked.failed {
            let text = tr("这次没有查成", "The check did not work this time");
            return frame(cx)
                .child(title(bad(cx), format!("{text}: {reason}")))
                .into_any_element();
        }
        if checked.problems.is_empty() {
            let text = tr(
                "独立查过一遍，没有发现问题（{by}）",
                "Checked independently, no problems found ({by})",
            );
            return frame(cx)
                .child(title(good(cx), by(text)))
                .into_any_element();
        }
        let text = tr(
            "独立查了一遍，有 {n} 处要注意（{by}）",
            "An independent check found {n} things to look at ({by})",
        );
        let text = by(text).replace("{n}", &checked.problems.len().to_string());
        let muted = cx.theme().muted_foreground;
        let rows = checked.problems.iter().map(|one| {
            let source = match one.page {
                Some(page) => {
                    tr("原文第 {page} 页：", "Page {page}: ").replace("{page}", &page.to_string())
                }
                None => tr("依据：", "Based on: ").into(),
            };
            div()
                .pl_6()
                .flex()
                .flex_col()
                .gap_1()
                .when(!one.claim.trim().is_empty(), |this| {
                    this.child(
                        div()
                            .text_color(muted)
                            .child(SharedString::from(format!("“{}”", one.claim.trim()))),
                    )
                })
                .child(SharedString::from(one.problem.clone()))
                .when(!one.evidence.trim().is_empty(), |this| {
                    this.child(div().text_color(muted).child(SharedString::from(format!(
                        "{source}{}",
                        one.evidence.trim()
                    ))))
                })
        });
        let request = request(&checked.problems);
        frame(cx)
            .child(title(bad(cx), text))
            .children(rows)
            .when(last && !streaming, |this| {
                this.child(
                    div().pl_6().flex().child(
                        Button::new(("fix-problems", index))
                            .small()
                            .primary()
                            .label(tr("按这些改一遍", "Fix these"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.send_text(&request, window, cx);
                            })),
                    ),
                )
            })
            .into_any_element()
    }
}
