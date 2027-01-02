//! “科研”页面：看懂一篇论文、检查我的论文。先做能用的入口，样子以后再统一设计。

mod figure;
mod files;
mod paper;
mod prices;

use crate::choice::Choice as _;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::links::SafeLinks as _;
use futures_util::StreamExt as _;
use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        text::{TextView, TextViewState},
    },
    prelude::*,
    *,
};
use nova_core::{Attachment, tr};
use nova_harness::{Document, Estimate, Paper, Skill as _, Status, Step};
use nova_research::{Manuscript, Pack, Report};

use self::{
    figure::{FigureForm, FormEvent},
    files::Loaded,
    paper::{Choice, Finished, Update},
};
use crate::model::SharedModels;

pub use figure::Drawn;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Feature {
    Paper,
    Manuscript,
    Figure,
}

/// 首页上的一张卡片。要加新功能，在 [`CARDS`] 里加一项。
struct Card {
    id: &'static str,
    icon: IconName,
    title: (&'static str, &'static str),
    text: (&'static str, &'static str),
    feature: Feature,
}

const CARDS: [Card; 3] = [
    Card {
        id: "research-paper",
        icon: IconName::BookOpen,
        title: ("看懂一篇论文", "Understand a paper"),
        text: (
            "AI 讲给你听，每句话都标出原文出处，写完再独立核对一遍，最后给你一张验收单。",
            "An AI explains it with a source for every point, a second pass checks it, and you get a receipt.",
        ),
        feature: Feature::Paper,
    },
    Card {
        id: "research-manuscript",
        icon: IconName::CircleCheck,
        title: ("检查我的论文", "Check my manuscript"),
        text: (
            "核对正文引用和参考文献表、图表编号、参考文献格式。不用 AI，不联网，不花钱，论文不离开这台电脑。",
            "Checks citations against the reference list, figure numbering and reference format. No AI, no network, no cost: the file stays on this computer.",
        ),
        feature: Feature::Manuscript,
    },
    Card {
        id: "research-figure",
        icon: IconName::Frame,
        title: ("画示意图和数据图", "Draw a figure"),
        text: (
            "按论文画流程图，每一处都能看到原文出处；按表格画数据图，数字由程序从表格里取。图里每个部分都能点开改，可以导出。",
            "Draws a diagram from a paper, with the source sentence behind each part, or a chart whose numbers come straight from your table. Every part can be edited and exported.",
        ),
        feature: Feature::Figure,
    },
];

/// 开始前要用户定的事。
struct Ask {
    name: String,
    document: Arc<Document>,
    notes: Vec<String>,
    choices: Vec<Choice>,
    writer: usize,
    checker: usize,
    answers: Vec<usize>,
    estimate: Result<Estimate, String>,
}

impl Ask {
    fn refresh(&mut self) {
        self.estimate = paper::estimate(
            &self.document,
            &self.choices[self.writer],
            &self.choices[self.checker],
            &self.answers,
        );
    }
}

struct Done {
    name: String,
    finished: Finished,
    /// 收进了哪个对话。
    chat: (String, Drawn),
    light: String,
    explanation: Entity<TextViewState>,
    receipt: Entity<TextViewState>,
    /// 保存的结果，成功或失败的说明。
    saved: Option<String>,
}

struct Checked {
    name: String,
    manuscript: Manuscript,
    /// 用户选的规范。没选时自动判断。
    pack: Option<Pack>,
    report: Report,
    shown: Entity<TextViewState>,
    notes: Vec<String>,
    /// 存到了哪里，或者为什么没存上。
    saved: Option<String>,
}

enum Screen {
    Home,
    Reading(String),
    Failed(String),
    Ask(Box<Ask>),
    Running {
        name: String,
        step: Option<Step>,
        /// 设成 true 就不再发新的提问。
        stopped: Arc<AtomicBool>,
    },
    Done(Box<Done>),
    Checked(Box<Checked>),
    Figure(Entity<FigureForm>),
}

/// 做好的东西放进一个对话，以后能找到，也能接着问。
pub enum Made {
    /// 画好的图，马上打开。
    Figure(Drawn),
    /// 论文讲解。做完先收进左边的列表，用户点了“接着提问”才打开。
    Paper {
        id: String,
        drawn: Drawn,
        open: bool,
    },
}

impl EventEmitter<Made> for ResearchView {}

pub struct ResearchView {
    models: SharedModels,
    screen: Screen,
    /// 正在看的论文，可以接着按它画图。
    paper: Option<PathBuf>,
    /// 每换一次页面加一，过时的后台结果靠它丢掉。
    turn: u64,
}

const LIGHTS: [char; 3] = ['🟢', '🟡', '⚪'];

/// 把验收单开头的那盏灯拆出来单独画，其余照原样显示。
fn split_light(receipt: &str) -> (String, String) {
    let mut light = String::new();
    let mut rest = String::new();
    for line in receipt.lines() {
        if line.starts_with(LIGHTS) {
            light = line.trim_start_matches(LIGHTS).trim().into();
        } else if !line.starts_with("# ") {
            rest.push_str(line);
            rest.push('\n');
        }
    }
    (light, rest)
}

/// 大约要几分钟。试过的论文里，15 页约一分半，75 页约两分半。
fn minutes(pages: usize) -> usize {
    1 + pages.div_ceil(40)
}

fn numbers(pages: &[usize]) -> String {
    let pages: Vec<_> = pages.iter().map(usize::to_string).collect();
    pages.join(", ")
}

impl ResearchView {
    pub fn language_changed(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Screen::Figure(form) = &self.screen {
            form.update(cx, |form, cx| form.language_changed(window, cx));
        }
        cx.notify();
    }

    pub fn new(models: SharedModels) -> Self {
        Self {
            models,
            screen: Screen::Home,
            paper: None,
            turn: 0,
        }
    }

    /// 正在读文件，或者 AI 正在写。这时重启会白花钱。
    pub fn is_running(&self, cx: &App) -> bool {
        match &self.screen {
            Screen::Reading(_) | Screen::Running { .. } => true,
            Screen::Figure(form) => form.read(cx).is_running(),
            _ => false,
        }
    }

    #[cfg(test)]
    pub fn pretend_to_run(&mut self) {
        self.screen = Screen::Reading("a.pdf".into());
    }

    /// 回到开头。正在做的和填到一半的留着。
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.screen,
            Screen::Done(_) | Screen::Checked(_) | Screen::Failed(_) | Screen::Ask(_)
        ) {
            self.show(Screen::Home, cx);
        }
    }

    fn show(&mut self, screen: Screen, cx: &mut Context<Self>) {
        self.turn += 1;
        self.screen = screen;
        cx.notify();
    }

    /// 画图的页面。`file` 是已经选好的论文或表格。
    fn draw(&mut self, file: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let models = self.models.clone();
        let form = cx.new(|cx| FigureForm::new(models, file, window, cx));
        cx.subscribe(&form, |this, _, event, cx| match event {
            FormEvent::Drawn(drawn) => {
                this.show(Screen::Home, cx);
                cx.emit(Made::Figure(drawn.clone()));
            }
        })
        .detach();
        self.show(Screen::Figure(form), cx);
    }

    fn pick(&mut self, feature: Feature, cx: &mut Context<Self>) {
        if feature == Feature::Paper && self.models.borrow().ready.is_empty() {
            let message = tr(
                "请先在设置里填写 API 密钥，再回来这里。",
                "Add an API key in Settings first, then come back here.",
            );
            return self.show(Screen::Failed(message.into()), cx);
        }
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| this.read(feature, path, cx));
            }
        })
        .detach();
    }

    fn read(&mut self, feature: Feature, path: PathBuf, cx: &mut Context<Self>) {
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into(),
        );
        self.paper = (feature == Feature::Paper).then(|| path.clone());
        self.show(Screen::Reading(name), cx);
        let turn = self.turn;
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { files::read(&path) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.turn != turn {
                    return;
                }
                let screen = match result {
                    Ok(loaded) => match feature {
                        Feature::Paper => this.ask(loaded),
                        // 画图有自己的页面，不走这里。
                        Feature::Manuscript | Feature::Figure => Self::check(loaded, cx),
                    },
                    Err(error) => Screen::Failed(error),
                };
                this.show(screen, cx);
            });
        })
        .detach();
    }

    fn ask(&self, loaded: Loaded) -> Screen {
        if !loaded.paged {
            let message = tr(
                "“看懂一篇论文”现在只读 PDF 和扫描件，因为出处要写到第几页。Word 文件可以先另存为 PDF。",
                "Understanding a paper needs a PDF or a scan for now, because sources are given by page. Save the Word file as PDF first.",
            );
            return Screen::Failed(message.into());
        }
        let document = match loaded.document() {
            Ok(document) => Arc::new(document),
            Err(error) => return Screen::Failed(error),
        };
        let mut notes = vec![
            tr(
                "已读出 {n} 页，还没有花钱。",
                "Read {n} pages. Nothing has been spent yet.",
            )
            .replace("{n}", &document.pages.len().to_string()),
        ];
        if loaded.recognized > 0 {
            notes.push(
                tr(
                    "其中 {n} 页是扫描的，文字是在这台电脑上认出来的，可能有个别错字。",
                    "{n} pages are scans. Their text was recognized on this computer and may have a few mistakes.",
                )
                .replace("{n}", &loaded.recognized.to_string()),
            );
        }
        let garbled = document.garbled_pages();
        if !garbled.is_empty() {
            notes.push(
                tr(
                    "这些页读出来是乱码：{pages}",
                    "These pages came out garbled: {pages}",
                )
                .replace("{pages}", &numbers(&garbled)),
            );
        }
        notes.extend(loaded.notice.clone());
        let choices = paper::choices(&self.models.borrow());
        if choices.is_empty() {
            let message = tr(
                "请先在设置里填写 API 密钥，再回来这里。",
                "Add an API key in Settings first, then come back here.",
            );
            return Screen::Failed(message.into());
        }
        let mut ask = Ask {
            name: loaded.name,
            document,
            notes,
            checker: paper::cheapest(&choices),
            choices,
            writer: 0,
            answers: vec![0; Paper.questions().len()],
            estimate: Err(String::new()),
        };
        ask.refresh();
        Screen::Ask(Box::new(ask))
    }

    fn check(loaded: Loaded, cx: &mut Context<Self>) -> Screen {
        let manuscript = if loaded.paged {
            Manuscript::from_pages(&loaded.pages)
        } else {
            Manuscript::from_text(&loaded.text())
        };
        let mut notes = Vec::new();
        if loaded.recognized > 0 {
            notes.push(
                tr(
                    "其中 {n} 页是扫描的，文字是认出来的，可能有个别错字，结果请对照原文看。",
                    "{n} pages are scans. Their text was recognized and may have mistakes, so compare the findings with the file.",
                )
                .replace("{n}", &loaded.recognized.to_string()),
            );
        }
        notes.extend(loaded.notice);
        let report = nova_research::check(&manuscript, None);
        let shown = cx.new(|cx| TextViewState::markdown(&report.to_markdown(), cx));
        Screen::Checked(Box::new(Checked {
            name: loaded.name,
            manuscript,
            pack: None,
            report,
            shown,
            notes,
            saved: None,
        }))
    }

    fn set_pack(&mut self, pack: Pack, cx: &mut Context<Self>) {
        if let Screen::Checked(checked) = &mut self.screen {
            checked.pack = Some(pack);
            checked.report = nova_research::check(&checked.manuscript, Some(pack));
            let text = checked.report.to_markdown();
            checked.shown = cx.new(|cx| TextViewState::markdown(&text, cx));
            cx.notify();
        }
    }

    fn change(&mut self, change: impl FnOnce(&mut Ask), cx: &mut Context<Self>) {
        if let Screen::Ask(ask) = &mut self.screen {
            change(ask);
            ask.refresh();
            cx.notify();
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let Screen::Ask(ask) = &self.screen else {
            return;
        };
        let Ok(estimate) = ask.estimate.clone() else {
            return;
        };
        let name = ask.name.clone();
        let paper = paper::attachment(&ask.name, &ask.document);
        let (mut updates, stopped) = paper::start(
            ask.document.clone(),
            ask.choices[ask.writer].clone(),
            ask.choices[ask.checker].clone(),
            ask.answers.clone(),
            estimate,
        );
        let running = Screen::Running {
            name: name.clone(),
            step: None,
            stopped,
        };
        self.show(running, cx);
        let turn = self.turn;
        cx.spawn(async move |this, cx| {
            let mut finished = false;
            while let Some(update) = updates.next().await {
                finished |= matches!(update, Update::Done(_));
                let (name, paper) = (name.clone(), paper.clone());
                let current = this.update(cx, |this, cx| {
                    if this.turn == turn {
                        this.progress(name, paper, update, cx);
                    }
                    this.turn == turn
                });
                if !current.unwrap_or(false) {
                    return;
                }
            }
            if !finished {
                let _ = this.update(cx, |this, cx| {
                    let message = tr(
                        "中途出错停下了，请再试一次。",
                        "It stopped unexpectedly. Try again.",
                    );
                    this.show(Screen::Failed(message.into()), cx);
                });
            }
        })
        .detach();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Screen::Running { stopped, .. } = &self.screen {
            stopped.store(true, Ordering::Relaxed);
        }
        self.show(Screen::Home, cx);
    }

    fn progress(
        &mut self,
        name: String,
        paper: Attachment,
        update: Update,
        cx: &mut Context<Self>,
    ) {
        match update {
            Update::Step(next) => {
                if let Screen::Running { step, .. } = &mut self.screen {
                    *step = Some(next);
                }
                cx.notify();
            }
            Update::Done(Ok(finished)) => {
                let (light, rest) = split_light(&finished.receipt);
                let chat = paper::chat(&finished, paper);
                let id = uuid::Uuid::new_v4().to_string();
                cx.emit(Made::Paper {
                    id: id.clone(),
                    drawn: chat.clone(),
                    open: false,
                });
                let done = Done {
                    name,
                    light,
                    explanation: cx.new(|cx| TextViewState::markdown(&finished.explanation, cx)),
                    receipt: cx.new(|cx| TextViewState::markdown(&rest, cx)),
                    finished,
                    chat: (id, chat),
                    saved: None,
                };
                self.show(Screen::Done(Box::new(done)), cx);
            }
            Update::Done(Err(error)) => self.show(Screen::Failed(error), cx),
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(folder) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let Screen::Done(done) = &mut this.screen else {
                    return;
                };
                let stem = done
                    .name
                    .rsplit_once('.')
                    .map_or(done.name.as_str(), |(stem, _)| stem);
                let write = |kind: &str, text: &str| {
                    std::fs::write(folder.join(format!("{stem} {kind}.md")), text)
                };
                let result = write(tr("讲解", "explained"), &done.finished.explanation)
                    .and_then(|()| write(tr("验收单", "receipt"), &done.finished.receipt));
                done.saved = Some(match result {
                    Ok(()) => tr("已保存到 {folder}", "Saved to {folder}")
                        .replace("{folder}", &folder.display().to_string()),
                    Err(error) => format!("{}: {error}", tr("保存失败", "Could not save")),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn save_check(&mut self, cx: &mut Context<Self>) {
        let Screen::Checked(checked) = &self.screen else {
            return;
        };
        let stem = std::path::Path::new(&checked.name).file_stem();
        let stem = stem.unwrap_or_default().to_string_lossy();
        let name = format!("{stem} {}.md", tr("检查结果", "findings"));
        let text = checked.report.to_markdown();
        let folder = dirs::document_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_default();
        let picked = cx.prompt_for_new_path(&folder, Some(&name));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = picked.await else {
                return;
            };
            let path = crate::save_path::with_extension(path, "md");
            let result = std::fs::write(&path, text);
            let _ = this.update(cx, |this, cx| {
                if let Screen::Checked(checked) = &mut this.screen {
                    checked.saved = Some(match result {
                        Ok(()) => tr("已保存到 {file}", "Saved to {file}")
                            .replace("{file}", &path.display().to_string()),
                        Err(error) => format!("{}: {error}", tr("保存失败", "Could not save")),
                    });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn render_home(&self, cx: &mut Context<Self>) -> Div {
        let cards = CARDS.iter().map(|card| {
            let feature = card.feature;
            div()
                .id(card.id)
                .p_4()
                .flex()
                .gap_3()
                .rounded_lg()
                .border_1()
                .border_color(cx.theme().border)
                .cursor_pointer()
                .hover(|style| style.bg(cx.theme().secondary))
                .on_click(cx.listener(move |this, _, window, cx| match feature {
                    Feature::Figure => this.draw(None, window, cx),
                    _ => this.pick(feature, cx),
                }))
                .drag_over::<ExternalPaths>(|style, _, _, cx| style.bg(cx.theme().accent))
                .on_drop(cx.listener(move |this, files: &ExternalPaths, window, cx| {
                    let Some(path) = files.paths().first().cloned() else {
                        return;
                    };
                    match feature {
                        Feature::Figure => this.draw(Some(path), window, cx),
                        _ => this.read(feature, path, cx),
                    }
                }))
                .child(Icon::new(card.icon.clone()).mt_1())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().font_semibold().child(tr(card.title.0, card.title.1)))
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr(card.text.0, card.text.1)),
                        ),
                )
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_xl().child(tr("科研", "Research")))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr(
                        "点一件事再选文件，或者把文件拖到卡片上。支持 PDF、扫描件和 Word，画图还支持表格。",
                        "Click a task and pick a file, or drop a file on a card. PDF, scans and Word are supported, and tables for figures.",
                    )),
            )
            .children(cards)
    }

    fn back(&self, cx: &mut Context<Self>) -> Button {
        Button::new("research-back")
            .ghost()
            .small()
            .icon(IconName::ArrowLeft)
            .label(tr("科研", "Research"))
            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
    }

    fn render_ask(&self, ask: &Ask, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let row = || div().flex().flex_wrap().gap_2();
        let questions = Paper
            .questions()
            .into_iter()
            .enumerate()
            .map(|(index, question)| {
                let options = question
                    .options
                    .into_iter()
                    .enumerate()
                    .map(|(option, label)| {
                        Button::new(("research-answer", index * 10 + option))
                            .label(label)
                            .picked(ask.answers[index] == option, cx)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.change(|ask| ask.answers[index] = option, cx)
                            }))
                    });
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(question.text)
                    .child(row().children(options))
            });
        let models = |id: &'static str, picked: usize, writer: bool| {
            row().children(ask.choices.iter().enumerate().map(|(index, choice)| {
                Button::new((id, index))
                    .icon(choice.provider.icon())
                    .label(choice.label())
                    .picked(index == picked, cx)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let set = |ask: &mut Ask| {
                            if writer {
                                ask.writer = index;
                            } else {
                                ask.checker = index;
                            }
                        };
                        this.change(set, cx)
                    }))
            }))
        };
        let cost = match &ask.estimate {
            Ok(_) => tr(
                "{n} 页的论文大约要 {minutes} 分钟。会消耗上面所选模型的额度，具体以平台账单为准；论文内容会发给它们。",
                "A paper of {n} pages takes about {minutes} min. It uses the quota of the models chosen above, and the paper is sent to them.",
            )
            .replace("{n}", &ask.document.pages.len().to_string())
            .replace("{minutes}", &minutes(ask.document.pages.len()).to_string()),
            Err(reason) => reason.clone(),
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(div().text_xl().child(SharedString::from(ask.name.clone())))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .text_sm()
                    .text_color(muted)
                    .children(ask.notes.iter().cloned().map(SharedString::from)),
            )
            .children(questions)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(tr("谁来讲解？", "Who explains?"))
                    .child(models("research-writer", ask.writer, true)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(tr("谁来独立核对？", "Who checks it independently?"))
                    .child(models("research-checker", ask.checker, false))
                    .child(div().text_sm().text_color(muted).child(tr(
                        "核对时看不到讲解是谁写的，只拿每句话对照原文。可以选同一个，也可以换一家。",
                        "The checker only compares each point with the paper. It can be the same model or another one.",
                    ))),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(if ask.estimate.is_ok() {
                        muted
                    } else {
                        cx.theme().danger
                    })
                    .child(cost),
            )
            .child(
                div().flex().child(
                    Button::new("research-start")
                        .primary()
                        .label(tr("开始", "Start"))
                        .disabled(ask.estimate.is_err())
                        .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                ),
            )
    }

    fn render_running(&self, name: &str, step: Option<Step>, cx: &mut Context<Self>) -> Div {
        let steps = [
            (Step::Explaining, tr("写讲解", "Writing the explanation")),
            (
                Step::Locating,
                tr("在原文里找出处", "Finding each source in the paper"),
            ),
            (Step::Checking, tr("独立核对", "Checking independently")),
            (Step::Fixing, tr("对照原文改", "Fixing against the paper")),
        ];
        let at = steps.iter().position(|(known, _)| Some(*known) == step);
        let list = steps.into_iter().enumerate().map(|(index, (_, label))| {
            let (mark, color) = match at {
                Some(at) if index < at => ("✓", cx.theme().success),
                Some(at) if index == at => ("●", cx.theme().info),
                _ => ("○", cx.theme().muted_foreground),
            };
            div()
                .flex()
                .gap_2()
                .child(div().text_color(color).child(mark))
                .child(label)
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_xl().child(SharedString::from(name.to_owned())))
            .children(list)
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr(
                        "可以切到别的对话，这里会继续。取消后不再发新的提问，已经发出去的那一次仍会计入额度。",
                        "You can switch to a chat; this keeps going. Cancelling sends no further requests, but the one already sent still counts.",
                    )),
            )
            .child(
                div().flex().child(
                    Button::new("research-cancel")
                        .label(tr("取消", "Cancel"))
                        .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                ),
            )
    }

    fn render_done(&self, done: &Done, cx: &mut Context<Self>) -> Div {
        let color = match done.finished.status {
            Status::Clear => cx.theme().success,
            Status::Disputed => cx.theme().warning,
            Status::Incomplete => cx.theme().muted_foreground,
        };
        let receipt = div()
            .p_4()
            .flex()
            .flex_col()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().size_3().rounded_full().bg(color))
                    .child(
                        div()
                            .font_semibold()
                            .child(SharedString::from(done.light.clone())),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .child(TextView::new(&done.receipt).safe_links().selectable(true)),
            );
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(div().text_xl().child(SharedString::from(done.name.clone())))
            .child(div().font_semibold().child(tr("验收单", "Receipt")))
            .child(receipt)
            .child(
                // 以后的按钮加在这一行。
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("research-ask")
                            .primary()
                            .label(tr("接着提问", "Ask about it"))
                            .tooltip(tr(
                                "讲解已收进左边的列表，打开就能接着问",
                                "It is in the list on the left. Open it to ask more",
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Screen::Done(done) = &this.screen {
                                    let (id, drawn) = done.chat.clone();
                                    cx.emit(Made::Paper {
                                        id,
                                        drawn,
                                        open: true,
                                    });
                                }
                            })),
                    )
                    .child(
                        Button::new("research-save")
                            .label(tr("保存讲解和验收单", "Save both as files"))
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                    )
                    .children(self.paper.clone().map(|paper| {
                        Button::new("research-draw")
                            .label(tr("画方法流程图", "Draw the method as a diagram"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.draw(Some(paper.clone()), window, cx)
                            }))
                    }))
                    .children(done.saved.clone().map(|saved| {
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(saved))
                    })),
            )
            .child(
                TextView::new(&done.explanation)
                    .safe_links()
                    .selectable(true),
            )
    }

    fn render_checked(&self, checked: &Checked, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let packs = Pack::ALL.into_iter().enumerate().map(|(index, pack)| {
            Button::new(("research-pack", index))
                .label(pack.name())
                .picked(checked.report.pack == pack, cx)
                .on_click(cx.listener(move |this, _, _, cx| this.set_pack(pack, cx)))
        });
        let found = if checked.report.references == 0 && checked.report.issues.is_empty() {
            tr(
                "没认出参考文献，引用没有核对。",
                "No references were recognised, so citations were not checked.",
            )
            .to_string()
        } else if checked.report.issues.is_empty() {
            tr("没有发现问题。", "No problems found.").to_string()
        } else {
            tr("发现 {n} 处要看一眼。", "{n} places need a look.")
                .replace("{n}", &checked.report.issues.len().to_string())
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(div().text_xl().child(SharedString::from(checked.name.clone())))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .text_sm()
                    .text_color(muted)
                    .child(tr(
                        "这次检查没有用 AI，没有联网，文件没有离开这台电脑，也没有改动。",
                        "This check used no AI and no network. The file stayed on this computer and was not changed.",
                    ))
                    .children(checked.notes.iter().cloned().map(SharedString::from)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(if checked.pack.is_some() {
                        tr("参考文献规范", "Reference style")
                    } else {
                        tr("参考文献规范（自动判断的，可以改）", "Reference style (detected; you can change it)")
                    })
                    .child(div().flex().flex_wrap().gap_2().children(packs)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().font_semibold().child(SharedString::from(found)))
                    .child(
                        Button::new("research-save-check")
                            .small()
                            .label(tr("保存检查结果", "Save the findings"))
                            .on_click(cx.listener(|this, _, _, cx| this.save_check(cx))),
                    ),
            )
            .children(checked.saved.clone().map(|saved| {
                div().text_sm().text_color(muted).child(SharedString::from(saved))
            }))
            .child(TextView::new(&checked.shown).safe_links().selectable(true))
    }
}

impl Render for ResearchView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let body = match &self.screen {
            Screen::Home => self.render_home(cx),
            Screen::Reading(name) => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_xl().child(SharedString::from(name.clone())))
                .child(div().text_color(muted).child(tr(
                    "正在读文件。扫描件一页要几秒。",
                    "Reading the file. Scans take a few seconds per page.",
                ))),
            Screen::Failed(message) => div()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .text_color(cx.theme().danger)
                        .child(SharedString::from(message.clone())),
                )
                .child(
                    div().flex().child(
                        Button::new("research-again")
                            .label(tr("返回", "Back"))
                            .on_click(cx.listener(|this, _, _, cx| this.show(Screen::Home, cx))),
                    ),
                ),
            Screen::Ask(ask) => self.render_ask(ask, cx),
            Screen::Running { name, step, .. } => self.render_running(&name.clone(), *step, cx),
            Screen::Done(done) => self.render_done(done, cx),
            Screen::Checked(checked) => self.render_checked(checked, cx),
            Screen::Figure(form) => div().child(form.clone()),
        };
        let back =
            (!matches!(self.screen, Screen::Home)).then(|| div().flex().child(self.back(cx)));
        div()
            .id("research-scroll")
            .size_full()
            .overflow_y_scroll()
            .child(
                div()
                    .p_8()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .w_full()
                    .max_w(px(760.))
                    .mx_auto()
                    .children(back)
                    .child(body),
            )
    }
}
