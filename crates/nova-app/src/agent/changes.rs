use std::sync::Arc;

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _,
        WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        diff::{
            Diff, DiffAnnotation, DiffFile, DiffLinePosition, DiffLineRange, DiffMode, DiffSide,
            DiffState,
        },
        input::{Textarea, TextareaState},
    },
    prelude::*,
    *,
};
use nova_agents::{FileChange, History, Snapshot, SnapshotError, Undone, file_patch};
use nova_core::tr;

use super::view::exceptions;

pub enum ChangesEvent {
    /// 用户接受了现有改动，以后从这里开始对比。
    Accepted(String),
    /// 撤回或恢复了一些文件。
    Undone,
    /// 用户写完批注，要发给智能体。
    Comments(String),
}

struct Comment {
    range: DiffLineRange,
    text: String,
}

/// 改动从哪里来。
#[derive(Clone)]
enum Source {
    /// 用户的文件夹：只列智能体做的改动，撤回时留下用户自己改的。
    Folder(Arc<History>),
    /// 只有智能体会动的副本，和起点直接对比。
    Copy(Arc<Snapshot>, String),
}

/// 刚撤回或恢复的结果，撤回的可以找回来。
struct Recent {
    /// 恢复之后剩下的说明没有按钮。
    undo: Option<Undone>,
    lines: Vec<String>,
}

/// 审阅智能体做的改动：按文件查看、撤回、逐行批注。
pub struct ChangesView {
    source: Option<Source>,
    current: Option<String>,
    diff: Entity<DiffState>,
    mode: DiffMode,
    /// 智能体正在工作，此时不能撤回或接受，免得互相覆盖。
    busy: bool,
    /// 只有智能体报告的改动，不能撤回。
    partial: bool,
    /// 放进用户文件夹之前的结果：撤回就是不要这个文件，没有“接受”。
    pending: bool,
    message: Option<SharedString>,
    recent: Option<Recent>,
    comments: Vec<Comment>,
    draft: Option<(DiffLineRange, Entity<TextareaState>)>,
    refresh: Option<Task<()>>,
}

impl EventEmitter<ChangesEvent> for ChangesView {}

impl ChangesView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            source: None,
            current: None,
            diff: cx.new(|cx| DiffState::new([], cx)),
            mode: DiffMode::Unified,
            busy: false,
            partial: false,
            pending: false,
            message: None,
            recent: None,
            comments: Vec::new(),
            draft: None,
            refresh: None,
        }
    }

    /// 用来看还没有放进用户文件夹的结果。
    pub fn pending(mut self) -> Self {
        self.pending = true;
        self
    }

    /// 看用户文件夹里的改动。
    pub fn track_history(&mut self, history: Arc<History>, cx: &mut Context<Self>) {
        self.source = Some(Source::Folder(history));
        self.current = None;
        self.refresh(cx);
    }

    pub fn track(&mut self, snapshot: Arc<Snapshot>, baseline: String, cx: &mut Context<Self>) {
        self.source = Some(Source::Copy(snapshot, baseline));
        // 起点变了，内容没变也要重新对比。
        self.current = None;
        self.refresh(cx);
    }

    pub fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        self.busy = busy;
        if busy {
            self.recent = None;
        }
        cx.notify();
    }

    pub fn file_count(&self, cx: &App) -> usize {
        self.diff.read(cx).files().len()
    }

    /// 改过的文件，相对工作文件夹的路径。
    pub fn paths(&self, cx: &App) -> Vec<String> {
        let files = self.diff.read(cx).files();
        files.iter().map(|file| file.path().to_string()).collect()
    }

    /// 增加和删除的行数。
    pub fn line_count(&self, cx: &App) -> (usize, usize) {
        let files = self.diff.read(cx).files();
        files.iter().fold((0, 0), |(added, removed), file| {
            (added + file.additions(), removed + file.deletions())
        })
    }

    /// 没能记录文件夹时，退而显示它自己报告过的修改。
    pub fn show_reported(
        &mut self,
        reason: &SnapshotError,
        changes: &[FileChange],
        cwd: &std::path::Path,
        cx: &mut Context<Self>,
    ) {
        // 同一个文件改过多次时只留最后一次，前面几次的对比对不上当前内容。
        let latest = changes.iter().enumerate().filter(|(index, change)| {
            changes[index + 1..]
                .iter()
                .all(|later| later.path != change.path)
        });
        let files = latest
            .filter_map(|(_, change)| file_patch(change, cwd))
            .filter_map(|patch| DiffFile::parse(&patch).ok())
            .flatten()
            .collect::<Vec<_>>();
        self.partial = true;
        self.message = Some(
            format!(
                "{reason}{}",
                tr(
                    "。下面只有它自己报告的文件修改，不含命令造成的改动，也不能撤回。",
                    ". Only the edits it reported are listed. Changes made by commands are missing, and edits cannot be undone here."
                )
            )
            .into(),
        );
        self.diff.update(cx, |diff, cx| diff.set_files(files, cx));
        cx.notify();
    }

    /// 重新对比文件夹和起点。
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(source) = self.source.clone() else {
            return;
        };
        self.refresh = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let (current, patch) = match source {
                        Source::Folder(history) => history.review()?,
                        Source::Copy(snapshot, baseline) => {
                            let current = snapshot.take()?;
                            let patch = snapshot.diff(&baseline, &current)?;
                            (current, patch)
                        }
                    };
                    let files = DiffFile::parse(&patch)
                        .map_err(|error| SnapshotError(error.to_string()))?;
                    Ok::<_, SnapshotError>((current, files))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok((current, files)) => {
                        this.message = None;
                        this.partial = false;
                        // 文件没变，哪些算智能体改的也可能变了。
                        let folder = matches!(this.source, Some(Source::Folder(_)));
                        if this.current.as_ref() != Some(&current) || folder {
                            this.current = Some(current);
                            this.set_files(files, cx);
                        }
                    }
                    Err(error) => this.message = Some(error.to_string().into()),
                }
                cx.notify();
            });
        }));
    }

    fn set_files(&mut self, files: Vec<DiffFile>, cx: &mut Context<Self>) {
        self.diff.update(cx, |diff, cx| diff.set_files(files, cx));
        // 批注的那一行已经不在了，就没有可以指的位置。
        let diff = self.diff.read(cx);
        self.comments.retain(|c| diff.has_line(&anchor(&c.range)));
        if let Some((range, _)) = &self.draft
            && !diff.has_line(&anchor(range))
        {
            self.draft = None;
        }
    }

    pub fn show_file(&mut self, path: &str, cx: &mut Context<Self>) {
        self.diff
            .update(cx, |diff, cx| diff.scroll_to_file(path, cx));
    }

    fn accept(&mut self, cx: &mut Context<Self>) {
        let Some(current) = self.current.clone().filter(|_| !self.busy) else {
            return;
        };
        self.comments.clear();
        self.draft = None;
        self.recent = None;
        self.diff.update(cx, |diff, cx| diff.set_files([], cx));
        cx.emit(ChangesEvent::Accepted(current));
        // 看过之后又有新改动时，重新对比会把它们列出来。
        self.current = None;
        if let Some(Source::Folder(history)) = self.source.clone() {
            let accepted = cx.background_spawn(async move { history.accept() });
            cx.spawn(async move |this, cx| {
                let result = accepted.await;
                let _ = this.update(cx, |this, cx| match result {
                    Ok(()) => this.refresh(cx),
                    Err(error) => this.failed(error, cx),
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn failed(&mut self, error: SnapshotError, cx: &mut Context<Self>) {
        self.message = Some(format!("{}: {error}", tr("没有成功", "That did not work")).into());
        cx.notify();
    }

    /// `force` 表示用户后来改过的也恢复。
    fn undo(&mut self, paths: Vec<String>, force: bool, cx: &mut Context<Self>) {
        // 确认框打开期间智能体可能又开始工作。
        let Some(source) = self.source.clone().filter(|_| !self.busy) else {
            return;
        };
        self.change(cx, move || match source {
            Source::Folder(history) => {
                let undone = history.undo_files(&paths, force)?;
                let (kept, lost) = (&undone.result.kept, &undone.result.lost);
                let done = format!(
                    "{}{}{}",
                    tr("已撤回 ", "Undid "),
                    undone.result.files.len(),
                    tr(" 个文件的改动。", " files.")
                );
                let mut lines = vec![done];
                lines.extend(exceptions(kept, lost));
                Ok(Some(Recent {
                    undo: Some(undone),
                    lines,
                }))
            }
            Source::Copy(snapshot, baseline) => {
                for path in &paths {
                    snapshot.restore(&baseline, path)?;
                }
                Ok(None)
            }
        });
    }

    fn redo(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(Source::Folder(history)) = self.source.clone().filter(|_| !self.busy) else {
            return;
        };
        self.change(cx, move || {
            let result = history.redo(id)?;
            let lines = exceptions(&result.kept, &result.lost);
            Ok((!lines.is_empty()).then_some(Recent { undo: None, lines }))
        });
    }

    fn change(
        &mut self,
        cx: &mut Context<Self>,
        work: impl FnOnce() -> Result<Option<Recent>, SnapshotError> + Send + 'static,
    ) {
        self.recent = None;
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { work() }).await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(recent) => {
                    this.recent = recent;
                    this.refresh(cx);
                    cx.emit(ChangesEvent::Undone);
                }
                Err(error) => this.failed(error, cx),
            });
        })
        .detach();
    }

    /// 刚撤回了什么，以及找回来的按钮。
    fn render_recent(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let recent = self.recent.as_ref()?;
        let redo = recent
            .undo
            .as_ref()
            .filter(|undone| !undone.result.files.is_empty())
            .map(|undone| {
                let id = undone.id;
                Button::new("redo-files")
                    .small()
                    .label(tr("恢复撤回的改动", "Bring the changes back"))
                    .disabled(self.busy)
                    .on_click(cx.listener(move |this, _, _, cx| this.redo(id, cx)))
            });
        let kept = recent.undo.as_ref().map(|undone| &undone.result.kept);
        let force = kept.filter(|kept| !kept.is_empty()).cloned().map(|kept| {
            Button::new("force-files")
                .ghost()
                .small()
                .label(tr("这些也撤回", "Undo these too"))
                .disabled(self.busy)
                .on_click(cx.listener(move |this, _, _, cx| this.undo(kept.clone(), true, cx)))
        });
        Some(
            div()
                .px_3()
                .py_2()
                .flex()
                .flex_col()
                .gap_1()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .children(recent.lines.clone())
                .child(div().flex().gap_2().children(redo).children(force))
                .into_any_element(),
        )
    }

    fn confirm_undo(
        this: &WeakEntity<Self>,
        paths: Vec<String>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(this) = this.upgrade() else {
            return;
        };
        let pending = this.read(cx).pending;
        let explanation = if pending {
            tr(
                " 会恢复到开始时的内容。",
                " will go back to the original content.",
            )
        } else {
            tr(
                " 会恢复到它动手之前的内容。你在它做完之后自己改的会留着，撤回之后也可以再恢复。",
                " will go back to how they were before it started. Edits you made after it finished are kept, and you can bring the changes back afterwards.",
            )
        };
        let this = this.downgrade();
        let subject = match paths.as_slice() {
            [path] => path.clone(),
            paths => format!("{} {}", paths.len(), tr("个文件", "files")),
        };
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (this, paths) = (this.clone(), paths.clone());
            alert
                .title(tr("撤回这些改动？", "Undo these changes?"))
                .description(format!("{subject}{explanation}"))
                .show_cancel(true)
                .cancel_text(tr("取消", "Cancel"))
                .ok_text(tr("撤回改动", "Undo"))
                // 副本里的撤回找不回来。
                .ok_variant(if pending {
                    ButtonVariant::Danger
                } else {
                    ButtonVariant::Primary
                })
                .on_ok(move |_, _, cx| {
                    let _ = this.update(cx, |this, cx| this.undo(paths.clone(), false, cx));
                    true
                })
        });
    }

    fn start_comment(&mut self, range: DiffLineRange, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .placeholder(tr("希望怎么改？", "What should change?"))
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.draft = Some((range, input));
        cx.notify();
    }

    fn save_comment(&mut self, cx: &mut Context<Self>) {
        let Some((range, input)) = self.draft.take() else {
            return;
        };
        let text = input.read(cx).value().trim().to_string();
        if !text.is_empty() {
            self.comments.push(Comment { range, text });
        }
        cx.notify();
    }

    /// 有写了还没发给智能体的批注。
    pub fn has_comments(&self) -> bool {
        !self.comments.is_empty()
    }

    fn send_comments(&mut self, cx: &mut Context<Self>) {
        if self.comments.is_empty() || self.busy {
            return;
        }
        let mut message = tr(
            "请按下面的批注修改：",
            "Please address these review comments:",
        )
        .to_string();
        for comment in std::mem::take(&mut self.comments) {
            message.push_str(&format!("\n\n{}", self.describe(&comment, cx)));
        }
        cx.emit(ChangesEvent::Comments(message));
        cx.notify();
    }

    /// 批注连同所指的代码，智能体不用再猜是哪一行。
    fn describe(&self, comment: &Comment, cx: &App) -> String {
        let range = &comment.range;
        let side = match range.side() {
            DiffSide::Original => tr("（修改前）", " (before)"),
            DiffSide::Modified => "",
        };
        let lines = if range.start() == range.end() {
            range.start().to_string()
        } else {
            format!("{}-{}", range.start(), range.end())
        };
        let code: String = self
            .diff
            .read(cx)
            .files()
            .iter()
            .filter(|file| file.path() == range.path())
            .flat_map(|file| file.source_lines())
            .filter(|(at, _)| {
                at.side() == range.side() && (range.start()..=range.end()).contains(&at.line())
            })
            .map(|(_, text)| format!("> {}\n", text.trim_end()))
            .collect();
        format!("{}:{lines}{side}\n{code}\n{}", range.path(), comment.text)
    }

    fn render_annotations(&self) -> Vec<DiffAnnotation> {
        let mut items: Vec<_> = self
            .comments
            .iter()
            .enumerate()
            .map(|(index, comment)| {
                DiffAnnotation::line(("comment", index), anchor(&comment.range)).full_width()
            })
            .collect();
        if let Some((range, _)) = &self.draft {
            items.push(DiffAnnotation::line("draft", anchor(range)).full_width());
        }
        items
    }

    fn render_annotation(&self, id: &ElementId, cx: &mut Context<Self>) -> AnyElement {
        let card = div()
            .m_2()
            .p_2()
            .max_w(px(560.))
            .flex()
            .flex_col()
            .gap_2()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .font_family(cx.theme().font_family.clone())
            .text_sm();
        let saved = self
            .comments
            .iter()
            .enumerate()
            .find(|(index, _)| *id == ElementId::from(("comment", *index)));
        if let Some((index, comment)) = saved {
            return card
                .flex_row()
                .justify_between()
                .child(SharedString::from(comment.text.clone()))
                .child(
                    Button::new(("remove-comment", index))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip(tr("删除批注", "Delete comment"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.comments.remove(index);
                            cx.notify();
                        })),
                )
                .into_any_element();
        }
        let Some((_, input)) = &self.draft else {
            return div().into_any_element();
        };
        card.child(Textarea::new(input).aria_label(tr("批注", "Comment")))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("save-comment")
                            .primary()
                            .small()
                            .label(tr("添加批注", "Add comment"))
                            .on_click(cx.listener(|this, _, _, cx| this.save_comment(cx))),
                    )
                    .child(
                        Button::new("cancel-comment")
                            .ghost()
                            .small()
                            .label(tr("取消", "Cancel"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.draft = None;
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let files = self.diff.read(cx).files();
        let (added, removed) = self.line_count(cx);
        let paths: Vec<_> = files.iter().map(|file| file.path().to_string()).collect();
        let locked = self.busy || self.partial || paths.is_empty();
        let split = self.mode == DiffMode::Split;
        let this = cx.weak_entity();
        div()
            .p_2()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_1()
                    .px_1()
                    .text_sm()
                    .whitespace_nowrap()
                    .child(format!(
                        "{} {}  +{added} −{removed}",
                        paths.len(),
                        tr("个文件", "files")
                    )),
            )
            .children((!self.comments.is_empty()).then(|| {
                Button::new("send-comments")
                    .primary()
                    .small()
                    .label(format!(
                        "{} ({})",
                        tr("发送批注", "Send comments"),
                        self.comments.len()
                    ))
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, _, cx| this.send_comments(cx)))
            }))
            .child(
                Button::new("split-diff")
                    .ghost()
                    .small()
                    .label(tr("并排", "Split"))
                    .selected(split)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.mode = if split {
                            DiffMode::Unified
                        } else {
                            DiffMode::Split
                        };
                        let mode = this.mode;
                        this.diff.update(cx, |diff, cx| diff.set_mode(mode, cx));
                        cx.notify();
                    })),
            )
            .child(
                Button::new("undo-all")
                    .ghost()
                    .small()
                    .label(tr("全部撤回", "Undo all"))
                    .disabled(locked)
                    .on_click(move |_, window, cx| {
                        Self::confirm_undo(&this, paths.clone(), window, cx)
                    }),
            )
            .children((!self.pending).then(|| {
                Button::new("accept-all")
                    .small()
                    .label(tr("全部接受", "Accept all"))
                    .tooltip(tr(
                        "保留改动，以后只显示新的改动",
                        "Keep these changes and list only newer ones from now on",
                    ))
                    .disabled(locked)
                    .on_click(cx.listener(|this, _, _, cx| this.accept(cx)))
            }))
    }
}

/// 批注显示在所选范围的最后一行下面。
fn anchor(range: &DiffLineRange) -> DiffLinePosition {
    DiffLinePosition::new(range.path().clone(), range.end_side(), range.end())
}

impl Render for ChangesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self.diff.read(cx).files().is_empty();
        let header = self.render_header(cx).into_any_element();
        let annotations = self.render_annotations();
        let (comment_view, annotation_view, undo_view) =
            (cx.entity(), cx.entity(), cx.weak_entity());
        let locked = self.busy || self.partial;
        div()
            .size_full()
            .min_w_0()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .child(header)
            .children(self.message.clone().map(|message| {
                div()
                    .px_3()
                    .py_2()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(message)
            }))
            .children(self.render_recent(cx))
            .child(if empty {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr("没有待审阅的改动", "No changes to review"))
                    .into_any_element()
            } else {
                Diff::new(&self.diff)
                    .flex_1()
                    .min_h_0()
                    .annotations(annotations)
                    .render_annotation(move |annotation, _, cx| {
                        annotation_view
                            .update(cx, |this, cx| this.render_annotation(annotation.id(), cx))
                    })
                    .render_header_suffix(move |file, _, _| {
                        let (this, path) = (undo_view.clone(), file.path().to_string());
                        Button::new(SharedString::from(format!("undo-{path}")))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Undo)
                            .tooltip(tr("撤回这个文件的改动", "Undo changes to this file"))
                            .disabled(locked)
                            .on_click(move |_, window, cx| {
                                Self::confirm_undo(&this, vec![path.clone()], window, cx)
                            })
                    })
                    .on_add_annotation(move |range, window, cx| {
                        comment_view
                            .update(cx, |this, cx| this.start_comment(range.clone(), window, cx))
                    })
                    .into_any_element()
            })
    }
}
