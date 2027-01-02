//! 画示意图和数据图。加了论文就按论文画并核对出处，加了表格就画数据图，都没有就按描述画。

use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{InputEvent, Textarea, TextareaState},
        spinner::Spinner,
    },
    prelude::*,
    *,
};
use nova_core::{Attachment, AttachmentContent, Backend, DocumentKind, Message, tr};
use nova_documents::Control;
use nova_figure::{Figure, Fonts, Issue, Reply, Table, choose_chart, draw_chart, generate};
use nova_research::draw_diagram;

use super::files::split_pages;
use crate::{
    attachments::{ImageCache, Source},
    figure_view::needs_data,
    figures,
    model::{ModelBackend, SharedModels},
};

/// 画好的图，写成一问一答，放进新对话。
#[derive(Clone)]
pub struct Drawn {
    pub title: String,
    pub request: Message,
    pub reply: Message,
}

pub enum FormEvent {
    Drawn(Drawn),
}

impl EventEmitter<FormEvent> for FigureForm {}

pub struct FigureForm {
    backend: Rc<dyn Backend>,
    request: Entity<TextareaState>,
    file: Option<Attachment>,
    images: ImageCache,
    /// 正在读的文件。
    reading: Option<(String, Task<()>)>,
    /// 丢弃即取消。
    drawing: Option<Task<()>>,
    error: Option<SharedString>,
    _subscription: Subscription,
}

fn hint() -> &'static str {
    tr(
        "想画什么图？例如：画出这篇论文的方法流程",
        "What should it show? For example: the method of this paper",
    )
}

impl FigureForm {
    pub fn language_changed(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.request
            .update(cx, |input, cx| input.set_placeholder(hint(), window, cx));
        cx.notify();
    }

    pub fn new(
        models: SharedModels,
        file: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let request = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 8)
                .submit_on_enter(true)
                .placeholder(hint())
                .default_value(match &file {
                    Some(path) if !is_sheet(path) => {
                        tr("画出这篇论文的方法流程", "Draw the method of this paper")
                    }
                    _ => "",
                })
        });
        let subscription = cx.subscribe_in(&request, window, |this, _, event, _, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                this.draw(cx);
            }
            cx.notify();
        });
        request.update(cx, |request, cx| request.focus(window, cx));
        let mut this = Self {
            backend: Rc::new(ModelBackend::new(models)),
            request,
            file: None,
            images: ImageCache::default(),
            reading: None,
            drawing: None,
            error: None,
            _subscription: subscription,
        };
        if let Some(file) = file {
            this.read(file, cx);
        }
        this
    }

    pub fn is_running(&self) -> bool {
        self.drawing.is_some() || self.reading.is_some()
    }

    fn pick(&mut self, cx: &mut Context<Self>) {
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
                let _ = this.update(cx, |this, cx| this.read(path, cx));
            }
        })
        .detach();
    }

    fn read(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.error = None;
        self.file = None;
        let source = Source::File(path);
        let name = source.name();
        let load = cx.background_spawn(async move { source.load(Control::default()) });
        let task = cx.spawn(async move |this, cx| {
            let loaded = load.await;
            let _ = this.update(cx, |this, cx| {
                this.reading = None;
                match loaded {
                    Ok(file) if matches!(file.content, AttachmentContent::Image(..)) => {
                        this.error = Some(
                            tr(
                                "还不能照着图片画，请用文字描述，或添加论文、表格",
                                "Images cannot be used yet. Describe the figure, or add a paper or table",
                            )
                            .into(),
                        );
                    }
                    Ok(file) => this.file = Some(file),
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            });
        });
        self.reading = Some((name, task));
        cx.notify();
    }

    fn draw(&mut self, cx: &mut Context<Self>) {
        let request = self.request.read(cx).value().trim().to_string();
        if self.drawing.is_some()
            || self.reading.is_some()
            || (request.is_empty() && self.file.is_none())
        {
            return;
        }
        let Some(model) = self.backend.model() else {
            self.error = Some(
                tr(
                    "请先在设置里填写 API 密钥，再回来这里。",
                    "Add an API key in Settings first, then come back here.",
                )
                .into(),
            );
            cx.notify();
            return;
        };
        self.error = None;
        let (backend, file) = (self.backend.clone(), self.file.clone());
        self.drawing = Some(cx.spawn(async move |this, cx| {
            let fonts = cx.background_spawn(async { Fonts::system() }).await;
            let result = draw(&*backend, &request, file.as_ref(), &fonts).await;
            let _ = this.update(cx, |this, cx| {
                this.drawing = None;
                match result {
                    Ok((figure, note)) => {
                        let title = match figure.title() {
                            title if title.is_empty() => request.chars().take(30).collect(),
                            title => title,
                        };
                        let request = Message {
                            attachments: file.into_iter().collect(),
                            ..Message::user(request)
                        };
                        let reply = Message {
                            attachments: vec![figures::attachment(&figure)],
                            model: Some(model),
                            ..Message::assistant(note)
                        };
                        cx.emit(FormEvent::Drawn(Drawn {
                            title,
                            request,
                            reply,
                        }));
                    }
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

fn is_sheet(path: &Path) -> bool {
    path.extension().is_some_and(|extension| {
        ["xlsx", "xlsm", "xlsb", "xls", "ods", "csv", "tsv"]
            .iter()
            .any(|sheet| extension.eq_ignore_ascii_case(sheet))
    })
}

/// 返回图和要告诉用户的话。
async fn draw(
    backend: &dyn Backend,
    request: &str,
    file: Option<&Attachment>,
    fonts: &Fonts,
) -> Result<(Figure, String), String> {
    let text = match file.map(|file| &file.content) {
        Some(AttachmentContent::Document(document)) if document.kind == DocumentKind::Sheet => {
            return chart(backend, request, figures::tables(&document.text)).await;
        }
        Some(AttachmentContent::Document(document)) => Some(document.text.as_str()),
        Some(AttachmentContent::Text(text)) => Some(&**text),
        _ => None,
    };
    let Some(text) = text else {
        let reply = generate(backend, request, fonts).await;
        return match reply.map_err(|error| error.to_string())? {
            Reply::Figure(figure, issues) => Ok((
                *figure,
                notes(
                    tr(
                        "图和注释由 AI 按你的描述画，用之前请核对。",
                        "The AI drew this from your description. Check it before use.",
                    )
                    .into(),
                    &issues,
                ),
            )),
            Reply::NeedsData => Err(needs_data().into()),
        };
    };
    let mut pages = split_pages(text);
    if pages.is_empty() {
        pages.push(text.into());
    }
    let document = nova_harness::Document::from_pages(pages).map_err(|error| error.to_string())?;
    let request = match request.is_empty() {
        true => tr("画出这篇论文的方法流程", "Draw the method of this paper"),
        false => request,
    };
    let diagram = draw_diagram(backend, &document, request, fonts)
        .await
        .map_err(|error| error.to_string())?;
    let mut note = tr(
        "图里的 {n} 处都在原文里找到了出处，点开能看到原句。箭头的关系由 AI 归纳，用之前请核对。",
        "All {n} items were found in the paper; click one to see the sentence. The links were inferred by the AI, so check them before use.",
    )
    .replace("{n}", &diagram.sources.len().to_string());
    if !diagram.dropped.is_empty() {
        note.push_str("\n\n");
        note.push_str(tr(
            "这些内容在原文里没找到出处，没有画进去：",
            "Left out because no source was found: ",
        ));
        note.push_str(&diagram.dropped.join(tr("、", ", ")));
    }
    Ok((diagram.figure, notes(note, &diagram.issues)))
}

async fn chart(
    backend: &dyn Backend,
    request: &str,
    tables: Vec<Table>,
) -> Result<(Figure, String), String> {
    let request = match request.is_empty() {
        true => tr(
            "选最能说明这张表的图",
            "Choose the chart that best shows this table",
        ),
        false => request,
    };
    let table = tables
        .into_iter()
        .next()
        .ok_or(tr("表格里没有读出数据", "No data was found in the table"))?;
    let spec = choose_chart(backend, &table, request)
        .await
        .map_err(|error| error.to_string())?;
    let chart = draw_chart(&table, &spec).map_err(|error| error.to_string())?;
    let mut note = tr(
        "数字都由程序从表格里取，点开每一处能看到它从哪几行来。",
        "Every number was taken from the table by the program; click one to see where it came from.",
    )
    .to_string();
    note.extend(figures::told(&chart).map(|told| format!("\n\n{told}")));
    Ok((chart.figure, note))
}

fn notes(mut note: String, issues: &[Issue]) -> String {
    if let Some(issue) = issues.first() {
        note.push_str(&format!("\n\n{}: {issue}", tr("请检查", "Please check")));
    }
    note
}

impl Render for FigureForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let busy = self.drawing.is_some();
        let empty = self.request.read(cx).value().trim().is_empty() && self.file.is_none();
        let file = self.file.as_ref().map(|file| {
            div()
                .flex()
                .items_center()
                .child(self.images.preview(file, true, cx))
                .child(
                    Button::new("figure-remove-file")
                        .ghost()
                        .small()
                        .icon(IconName::Close)
                        .tooltip(tr("移除", "Remove"))
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.file = None;
                            cx.notify();
                        })),
                )
        });
        let waiting = |text: String| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .text_color(muted)
                .child(Spinner::new().small())
                .child(text)
        };
        let reading = self
            .reading
            .as_ref()
            .map(|(name, _)| waiting(format!("{} {name}", tr("正在读", "Reading"))));
        let model = self.backend.model().map(|model| {
            format!(
                "{} {model}",
                tr("由当前的聊天模型画：", "Drawn by your current chat model:")
            )
        });
        div()
            .flex()
            .flex_col()
            .gap_4()
            .drag_over::<ExternalPaths>(|style, _, _, cx| style.bg(cx.theme().accent))
            .on_drop(cx.listener(|this, files: &ExternalPaths, _, cx| {
                if let Some(path) = files.paths().first()
                    && this.drawing.is_none()
                {
                    this.read(path.clone(), cx);
                }
            }))
            .child(
                div()
                    .text_xl()
                    .child(tr("画示意图和数据图", "Draw a figure")),
            )
            .child(div().text_sm().text_color(muted).child(tr(
                "可以添加一份文件：论文（PDF、Word）按原文画，每一处都要在原文里找到出处；表格（Excel、CSV）画成数据图。不加文件就按你的描述画。",
                "You can add one file. A paper (PDF, Word) is drawn from its text, with a source for each part; a table (Excel, CSV) becomes a chart. Without a file, the figure follows your description.",
            )))
            .child(Textarea::new(&self.request).disabled(busy))
            .children(file)
            .children(reading)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("figure-file")
                            .label(tr("添加论文或表格", "Add a paper or table"))
                            .disabled(busy || self.reading.is_some())
                            .on_click(cx.listener(|this, _, _, cx| this.pick(cx))),
                    )
                    .child(match busy {
                        true => Button::new("figure-stop")
                            .label(tr("停止", "Stop"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.drawing = None;
                                cx.notify();
                            })),
                        false => Button::new("figure-draw")
                            .primary()
                            .label(tr("画图", "Draw"))
                            .disabled(empty || self.reading.is_some())
                            .on_click(cx.listener(|this, _, _, cx| this.draw(cx))),
                    }),
            )
            .children(busy.then(|| {
                waiting(
                    tr(
                        "正在画，一般要一两分钟。可以切到别的对话，这里会继续。",
                        "Drawing; this usually takes a minute or two. You can switch to a chat; this keeps going.",
                    )
                    .into(),
                )
            }))
            .children(
                self.error
                    .clone()
                    .map(|error| div().text_color(cx.theme().danger).child(error)),
            )
            .children(model.map(|model| div().text_sm().text_color(muted).child(model)))
    }
}
