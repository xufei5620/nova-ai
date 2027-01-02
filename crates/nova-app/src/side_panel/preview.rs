//! 看一个文件：代码、文字、Markdown 和图片直接显示，其余交给系统里的程序。

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use crate::links::SafeLinks as _;
use gpui_kit::{
    component::{
        ActiveTheme as _, Icon, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Editor, EditorState},
        text::{TextView, TextViewState},
    },
    prelude::*,
    *,
};
use nova_core::{Attachment, AttachmentContent, AttachmentError, ImageKind, MAX_IMAGE_BYTES, tr};

/// 双击也只会打开查看的文件类型。其余的可能是程序或脚本，只让用户在文件夹里看到它。
const SAFE_TO_OPEN: [&str; 24] = [
    "html", "htm", "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "csv", "txt", "md",
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "mp3", "mp4", "wav", "webm",
];

fn extension(path: &Path) -> String {
    let extension = path.extension().unwrap_or_default();
    extension.to_string_lossy().to_lowercase()
}

fn is_web_page(path: &Path) -> bool {
    matches!(extension(path).as_str(), "html" | "htm")
}

enum Loaded {
    Text(Arc<str>),
    Image(Arc<Image>),
    /// 为什么不能直接看。
    Unavailable(String),
}

/// 文件有没有变过：修改时间和大小。
type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let data = fs::metadata(path).ok()?;
    Some((data.modified().ok()?, data.len()))
}

/// 在后台线程上调用。
fn read(path: &Path) -> Loaded {
    let Ok(data) = fs::metadata(path) else {
        return Loaded::Unavailable(
            tr(
                "文件已经不在了，可能被删除或改名。",
                "This file is gone. It may have been deleted or renamed.",
            )
            .into(),
        );
    };
    let too_large = || {
        Loaded::Unavailable(
            tr(
                "文件太大，不能在这里看。",
                "This file is too large to show here.",
            )
            .into(),
        )
    };
    if !data.is_file() || data.len() > MAX_IMAGE_BYTES as u64 {
        return too_large();
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            return Loaded::Unavailable(format!(
                "{}: {error}",
                tr("读不出这个文件", "Cannot read this file")
            ));
        }
    };
    if bytes.starts_with(b"BM") && extension(path) == "bmp" {
        return Loaded::Image(Arc::new(Image::from_bytes(ImageFormat::Bmp, bytes)));
    }
    match Attachment::from_bytes("", bytes).map(|attachment| attachment.content) {
        Ok(AttachmentContent::Text(text) | AttachmentContent::Figure(text)) => Loaded::Text(text),
        Ok(AttachmentContent::Image(kind, data)) => {
            let format = match kind {
                ImageKind::Png => ImageFormat::Png,
                ImageKind::Jpeg => ImageFormat::Jpeg,
                ImageKind::Gif => ImageFormat::Gif,
                ImageKind::Webp => ImageFormat::Webp,
            };
            Loaded::Image(Arc::new(Image::from_bytes(format, data.to_vec())))
        }
        Err(AttachmentError::TooLarge) => too_large(),
        Ok(AttachmentContent::Document(_)) | Err(AttachmentError::Unsupported) => {
            Loaded::Unavailable(
                tr(
                    "这种文件不能在这里看。",
                    "This kind of file cannot be shown here.",
                )
                .into(),
            )
        }
    }
}

enum Shown {
    Loading,
    Code(Entity<EditorState>),
    Markdown(Entity<TextViewState>),
    Image(Arc<Image>),
    Unavailable(SharedString),
}

pub enum PreviewEvent {
    /// 把这个网页文件显示出来。
    ShowPage(String),
}

impl EventEmitter<PreviewEvent> for FilePreview {}

pub struct FilePreview {
    path: PathBuf,
    /// 标题栏里显示的相对路径。
    name: SharedString,
    stamp: Stamp,
    text: Arc<str>,
    shown: Shown,
    /// Markdown 和 SVG 可以切换成看原文。
    source: bool,
    window: AnyWindowHandle,
}

impl FilePreview {
    pub fn new(
        path: PathBuf,
        name: String,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let this = Self {
            path,
            name: name.into(),
            stamp: None,
            text: "".into(),
            shown: Shown::Loading,
            source: false,
            window,
        };
        this.load(cx);
        this
    }

    fn has_source(&self) -> bool {
        !self.text.is_empty() && matches!(extension(&self.path).as_str(), "md" | "markdown" | "svg")
    }

    /// 文件变过才重新读，没变时保持用户看到的位置。
    pub fn load(&self, cx: &mut Context<Self>) {
        let (path, known) = (self.path.clone(), self.stamp);
        let loading = matches!(self.shown, Shown::Loading);
        let window = self.window;
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn(async move {
                    let stamp = stamp(&path);
                    (loading || stamp != known).then(|| (stamp, read(&path)))
                })
                .await;
            let Some((stamp, loaded)) = loaded else {
                return;
            };
            let _ = window.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.stamp = stamp;
                    match loaded {
                        Loaded::Text(text) => {
                            this.text = text;
                            this.show_text(window, cx);
                        }
                        Loaded::Image(image) => this.shown = Shown::Image(image),
                        Loaded::Unavailable(reason) => {
                            this.shown = Shown::Unavailable(reason.into())
                        }
                    }
                    cx.notify();
                })
            });
        })
        .detach();
    }

    fn show_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text.to_string();
        let kind = extension(&self.path);
        match kind.as_str() {
            "md" | "markdown" if !self.source => {
                if let Shown::Markdown(state) = &self.shown {
                    state.update(cx, |state, cx| state.set_text(&text, cx));
                } else {
                    self.shown = Shown::Markdown(cx.new(|cx| TextViewState::markdown(&text, cx)));
                }
            }
            "svg" if !self.source => {
                let image = Image::from_bytes(ImageFormat::Svg, text.into_bytes());
                self.shown = Shown::Image(Arc::new(image));
            }
            _ => {
                if let Shown::Code(state) = &self.shown {
                    state.update(cx, |state, cx| state.set_value(text, window, cx));
                } else {
                    self.shown = Shown::Code(cx.new(|cx| {
                        EditorState::new(window, cx)
                            .language(kind)
                            .soft_wrap(true)
                            .default_value(text)
                    }));
                }
            }
        }
    }
}

impl Render for FilePreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (open, reveal) = (self.path.clone(), self.path.clone());
        let exists = self.stamp.is_some();
        let safe = exists && SAFE_TO_OPEN.contains(&extension(&self.path).as_str());
        let web = is_web_page(&self.path);
        let open = safe.then(|| {
            let button = Button::new("open-file").small().on_click(move |_, _, cx| {
                cx.open_with_system(&open);
            });
            if web {
                button
                    .when(!cfg!(windows), |button| button.primary())
                    .label(tr("用浏览器打开", "Open in browser"))
            } else {
                button
                    .ghost()
                    .icon(Icon::new(gpui_kit::assets::IconName::ExternalLink))
                    .tooltip(tr("用默认程序打开", "Open with the default app"))
            }
        });
        // 网页能显示在右侧栏里的系统，优先在这里看。
        let page = (cfg!(windows) && web && exists)
            .then(|| url::Url::from_file_path(&self.path).ok())
            .flatten();
        let show = page.map(|page| {
            Button::new("show-page")
                .primary()
                .small()
                .label(tr("预览网页", "Preview page"))
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(PreviewEvent::ShowPage(page.clone().into()));
                }))
        });
        let source = self.has_source().then(|| {
            Button::new("toggle-source")
                .ghost()
                .small()
                .label(tr("原文", "Source"))
                .selected(self.source)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.source = !this.source;
                    this.show_text(window, cx);
                    cx.notify();
                }))
        });
        let header = div()
            .px_3()
            .py_1()
            .flex()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(self.name.clone()),
            )
            .children(source)
            .children(show)
            .children(open)
            .children(exists.then(|| {
                Button::new("reveal-file")
                    .ghost()
                    .small()
                    .icon(Icon::new(gpui_kit::assets::IconName::FolderOpen))
                    .tooltip(tr("在文件夹里显示", "Show in folder"))
                    .on_click(move |_, _, cx| cx.reveal_path(&reveal))
            }));
        let body = match &self.shown {
            Shown::Loading => div().into_any_element(),
            Shown::Code(state) => Editor::new(state)
                .readonly(true)
                .appearance(false)
                .h(relative(1.))
                .aria_label(self.name.clone())
                .into_any_element(),
            Shown::Markdown(state) => div()
                .id("markdown-preview")
                .size_full()
                .overflow_y_scroll()
                .p_4()
                .child(TextView::new(state).safe_links().selectable(true))
                .into_any_element(),
            Shown::Image(image) => div()
                .size_full()
                .p_4()
                .child(
                    img(image.clone())
                        .size_full()
                        .object_fit(ObjectFit::ScaleDown),
                )
                .into_any_element(),
            Shown::Unavailable(reason) => super::hint(reason.clone(), cx),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use super::{Loaded, SAFE_TO_OPEN, extension, read};

    #[test]
    fn reads_what_it_can_and_explains_the_rest() {
        let root = std::env::temp_dir().join(format!("nova-preview-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let load = |name: &str, bytes: &[u8]| {
            fs::write(root.join(name), bytes).unwrap();
            read(&root.join(name))
        };
        assert!(matches!(load("a.txt", b"hi"), Loaded::Text(text) if &*text == "hi"));
        assert!(matches!(load("空.txt", b""), Loaded::Text(text) if text.is_empty()));
        assert!(matches!(load("a.exe", b"MZ\0\x01"), Loaded::Unavailable(_)));
        assert!(matches!(load("a", b"\x89PNG"), Loaded::Image(_)), "看内容");
        assert!(matches!(read(&root), Loaded::Unavailable(_)), "文件夹");
        assert!(matches!(read(&root.join("x")), Loaded::Unavailable(_)));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn never_runs_programs() {
        for name in ["a.exe", "a.BAT", "a.ps1", "a.js", "a.lnk", "a.docm", "a"] {
            let extension = extension(Path::new(name));
            assert!(!SAFE_TO_OPEN.contains(&extension.as_str()), "{name}");
        }
    }
}
