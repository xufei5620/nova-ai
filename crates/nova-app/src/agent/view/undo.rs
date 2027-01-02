//! 每一轮结束后写明改了几个文件，可以一键撤回，撤回了也能找回来。

use nova_agents::{History, Preview};

use super::*;

/// 对话里的一轮改过哪些文件。同一条消息出错后接着做的合在一起算。
struct Round {
    /// 那条消息的位置。
    key: usize,
    files: usize,
    /// 其中单独撤回过几个。
    reverted: usize,
    /// 已经撤回时，是哪一次撤回。
    undone: Option<usize>,
    kept: Vec<String>,
    lost: Vec<String>,
    /// 之后还有几轮改过文件，会一起撤回。
    later: usize,
}

/// 说明里列出前几个文件。
pub(in crate::agent) fn names(paths: &[String]) -> String {
    const SHOWN: usize = 5;
    let shown = paths.iter().take(SHOWN).cloned().collect::<Vec<_>>();
    let shown = shown.join(tr("、", ", "));
    match paths.len() {
        ..=SHOWN => shown,
        count => format!(
            "{shown} {} {count} {}",
            tr("等", "and others,"),
            tr("个文件", "files in total")
        ),
    }
}

/// 没有动的和恢复不了的文件，要说清楚。
pub(in crate::agent) fn exceptions(kept: &[String], lost: &[String]) -> Vec<String> {
    let mut lines = Vec::new();
    if !kept.is_empty() {
        lines.push(format!(
            "{}{}",
            tr(
                "你后来改过同样的地方，所以没有动：",
                "Left alone because you changed the same lines later: "
            ),
            names(kept)
        ));
    }
    if !lost.is_empty() {
        lines.push(format!(
            "{}{}",
            tr(
                "没有备份，恢复不了（文件太大、被项目忽略，或不在这个文件夹里）：",
                "No backup, so not restored (too large, ignored by the project, or outside this folder): "
            ),
            names(lost)
        ));
    }
    lines
}

/// 用户撤回或恢复过的文件，要在消息后面告诉智能体，免得它以为还是原来的内容。
fn moved_note(files: &[String]) -> String {
    format!(
        "\n\n{}{}{}",
        tr(
            "（我撤回或恢复过你改的这些文件，请以文件现在的内容为准：",
            "(I undid or restored your changes to these files. Go by what they contain now: "
        ),
        names(files),
        tr("）", ")")
    )
}

impl AgentView {
    /// 打开旧会话时接着用以前的记录。
    pub(super) fn open_history(&mut self, cx: &mut Context<Self>) {
        let Some(snapshot) = self.snapshot() else {
            return;
        };
        let history = Arc::new(History::open(snapshot, self.baseline.as_deref()));
        self.turns = history.turns();
        self.history = Some(history.clone());
        self.changes
            .update(cx, |changes, cx| changes.track_history(history, cx));
    }

    /// 动手之前记下文件夹的内容，审阅和撤回时才有对比的起点。`tell` 表示同时返回要告诉
    /// 它的话：哪些文件被撤回过。
    pub(super) fn begin_round(
        &mut self,
        tell: bool,
        cx: &mut Context<Self>,
    ) -> Task<Option<String>> {
        if self.history.is_none() {
            self.open_history(cx);
        }
        let Some(history) = self.history.clone() else {
            return Task::ready(None);
        };
        let key = self.log.turn_start();
        let begun = cx.background_spawn(async move {
            let moved = match tell {
                true => history.take_moved().unwrap_or_default(),
                false => Vec::new(),
            };
            (history.begin(key), history.turns(), moved)
        });
        cx.spawn(async move |this, cx| {
            let (result, turns, moved) = begun.await;
            let _ = this.update(cx, |this, cx| {
                this.turns = turns;
                match result {
                    Ok(tree) => {
                        this.changes_error = None;
                        if this.baseline.is_none() {
                            this.baseline = Some(tree);
                            this.save_record(cx);
                        }
                    }
                    Err(error) => this.changes_error = Some(error),
                }
            });
            (!moved.is_empty()).then(|| moved_note(&moved))
        })
    }

    /// 这一轮做完了，记下改了什么。
    pub(super) fn end_round(&mut self, cx: &mut Context<Self>) {
        let Some(history) = self.history.clone() else {
            self.refresh_changes(cx);
            return;
        };
        self.with_history(
            cx,
            move |this, result: Result<(), SnapshotError>, _| {
                if let Err(error) = result {
                    this.undo_error = Some(error.to_string().into());
                }
            },
            move || history.finish(),
        );
    }

    /// 在后台做完 `work`，再更新每一轮的情况和改动列表。
    fn with_history<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        work: impl FnOnce() -> T + Send + 'static,
    ) {
        let Some(history) = self.history.clone() else {
            return;
        };
        let task = cx.background_spawn(async move { (work(), history.turns()) });
        cx.spawn(async move |this, cx| {
            let (result, turns) = task.await;
            let _ = this.update(cx, |this, cx| {
                this.turns = turns;
                done(this, result, cx);
                this.refresh_changes(cx);
                this.remeasure_all(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// 每一轮结尾的那一行可能出现、消失或变高。
    fn remeasure_all(&self, cx: &mut Context<Self>) {
        let count = self.log.entries().len();
        self.scroller
            .update(cx, |scroller, cx| scroller.remeasure_items(0..count, cx));
    }

    /// 改动面板里撤回过，每一轮的情况也跟着变。
    pub(super) fn history_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(history) = &self.history {
            self.turns = history.turns();
        }
        self.panel.update(cx, |panel, cx| panel.refresh(cx));
        self.remeasure_all(cx);
    }

    /// 第 `index` 项是一轮的最后一项，而且这一轮改过文件。
    fn round_ending_at(&self, index: usize) -> Option<Round> {
        let entries = self.log.entries();
        let starts = |entry: &Entry| matches!(entry, Entry::User { added: false, .. });
        let last = index + 1 == entries.len();
        if self.member.is_some() || (last && self.running) || !(last || starts(&entries[index + 1]))
        {
            return None;
        }
        let key = entries[..=index].iter().rposition(starts)?;
        let changed = |turn: &&nova_agents::Turn| !turn.files.is_empty();
        let own: Vec<_> = self
            .turns
            .iter()
            .filter(|turn| turn.key == Some(key))
            .filter(changed)
            .collect();
        let union = |list: fn(&nova_agents::Turn) -> &Vec<String>| {
            let all: BTreeSet<_> = own.iter().flat_map(|turn| list(turn)).cloned().collect();
            Vec::from_iter(all)
        };
        let later: BTreeSet<_> = self
            .turns
            .iter()
            .filter(|turn| turn.key > Some(key) && turn.undone.is_none())
            .filter(changed)
            .map(|turn| turn.key)
            .collect();
        let (files, left) = (
            union(|turn| &turn.files).len(),
            own.iter().flat_map(|turn| turn.left()),
        );
        let left: BTreeSet<_> = left.collect();
        // 整轮撤回过，或者一个个都撤回了。
        let last = own.last()?;
        let whole = own.iter().all(|turn| turn.undone.is_some());
        let undone = (whole || left.is_empty())
            .then(|| last.undone.or(last.reverted.values().max().copied()))
            .flatten();
        let kept = union(|turn| &turn.kept);
        Some(Round {
            key,
            files,
            reverted: files - left.len(),
            undone,
            kept: kept
                .into_iter()
                .filter(|path| left.contains(path))
                .collect(),
            lost: union(|turn| &turn.lost),
            later: later.len(),
        })
    }

    pub(super) fn render_round(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let round = self.round_ending_at(index)?;
        let busy = self.running || self.undoing;
        let count = format!("{} {}", round.files, tr("个文件", "files"));
        let button = |id: &'static str, label: &str| {
            Button::new((id, round.key))
                .small()
                .label(label.to_string())
                .disabled(busy)
        };
        let key = round.key;
        let (text, action) = match round.undone {
            None => {
                let earlier = round.later > 0;
                let label = if earlier {
                    tr("撤回到这之前", "Go back to before this")
                } else {
                    tr("撤回", "Undo")
                };
                let undo = button("undo-round", label).icon(IconName::Undo).on_click(
                    cx.listener(move |this, _, window, cx| this.ask_undo(key, window, cx)),
                );
                let mut text = format!("{}{count}", tr("这次改了 ", "Changed "));
                if round.reverted > 0 {
                    let (before, after) = (tr("，已撤回 ", ", "), tr(" 个", " already undone"));
                    text.push_str(&format!("{before}{}{after}", round.reverted));
                }
                (text, undo)
            }
            Some(id) => {
                let redo = button("redo-round", tr("恢复撤回的改动", "Bring the changes back"))
                    .on_click(cx.listener(move |this, _, _, cx| this.redo_round(id, cx)));
                let text = format!("{}{count}", tr("已撤回这次改的 ", "Undid changes to "));
                (text, redo)
            }
        };
        // 用户改过的没有动，想恢复也可以。
        let force = (round.undone.is_some() && !round.kept.is_empty()).then(|| {
            button("force-round", tr("这些也撤回", "Undo these too"))
                .ghost()
                .on_click(cx.listener(move |this, _, _, cx| this.undo_round(key, true, cx)))
        });
        let error = self
            .undo_error
            .clone()
            .filter(|_| index + 1 == self.log.entries().len());
        Some(
            Self::row()
                .gap_1()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(text)
                        .child(action)
                        .children(force),
                )
                .children(
                    exceptions(&round.kept, &round.lost)
                        .into_iter()
                        .map(|line| div().text_xs().child(line)),
                )
                .children(error.map(|error| div().text_color(cx.theme().danger).child(error)))
                .into_any_element(),
        )
    }

    /// 从 `key` 开始，它自己说改过的文件，和有没有运行过命令。
    fn reported_since(&self, key: usize) -> (Vec<String>, bool) {
        let cwd = self.cwd.as_deref().unwrap_or(Path::new(""));
        let tools = self.log.entries()[key..]
            .iter()
            .filter_map(|entry| match entry {
                Entry::Tool(tool) if tool.status == ToolStatus::Completed => Some(tool),
                _ => None,
            });
        let (mut paths, mut commands) = (BTreeSet::new(), false);
        for tool in tools {
            commands |= tool.kind == ToolKind::Execute;
            for change in &tool.changes {
                // 新建了又删掉的，没有什么要恢复。
                if change.old.is_some() || Path::new(&change.path).exists() {
                    paths.insert(relative_path(&change.path, cwd));
                }
            }
        }
        (paths.into_iter().collect(), commands)
    }

    /// 先算清楚会恢复哪些、恢复不了哪些，再让用户确认。
    fn ask_undo(&mut self, key: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(history) = self.history.clone().filter(|_| !self.running) else {
            return;
        };
        let later = self.round_later(key);
        let (reported, commands) = self.reported_since(key);
        self.undo_error = None;
        let preview = cx.background_spawn(async move { history.preview(key, &reported) });
        cx.spawn_in(window, async move |this, cx| {
            let preview = preview.await;
            let _ = this.update_in(cx, |this, window, cx| match preview {
                Ok(preview) => {
                    Self::confirm_round(cx.weak_entity(), key, later, preview, commands, window, cx)
                }
                Err(error) => {
                    this.undo_error = Some(error.to_string().into());
                    this.remeasure_all(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn round_later(&self, key: usize) -> usize {
        let later = self.turns.iter().filter(|turn| {
            turn.key > Some(key) && turn.left().next().is_some() && turn.undone.is_none()
        });
        later.map(|turn| turn.key).collect::<BTreeSet<_>>().len()
    }

    fn confirm_round(
        this: WeakEntity<Self>,
        key: usize,
        later: usize,
        preview: Preview,
        commands: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Preview { files, kept, lost } = preview;
        // 每个文件用户都接着改过时，只有明说要恢复才动。
        let force = files.is_empty() && !kept.is_empty();
        let nothing = files.is_empty() && kept.is_empty();
        let mut lines = Vec::new();
        if nothing {
            lines.push(
                tr(
                    "文件已经是它动手之前的样子，没有要恢复的。",
                    "The files already look as they did before it started.",
                )
                .to_string(),
            );
        } else if force {
            lines.push(format!(
                "{}{}",
                tr(
                    "这些文件你后来都改过同样的地方。仍要撤回的话，你在里面的修改也会去掉：",
                    "You later changed the same lines in all of these files. Undoing anyway also removes your edits in them: "
                ),
                names(&kept)
            ));
        } else {
            lines.push(format!(
                "{}{}",
                tr(
                    "会恢复到它动手之前的样子：",
                    "These go back to how they were before it started: "
                ),
                names(&files)
            ));
            if later > 0 {
                lines.push(format!(
                    "{}{later}{}",
                    tr("后面 ", "The "),
                    tr(
                        " 次改动也会一起撤回。",
                        " later rounds of changes are undone too."
                    )
                ));
            }
            lines.push(
                tr(
                    "你在它做完之后自己改的内容会留着。",
                    "Edits you made after it finished are kept.",
                )
                .into(),
            );
        }
        lines.extend(exceptions(if force { &[] } else { &kept }, &lost));
        if commands {
            lines.push(
                tr(
                    "它运行过命令。命令在这个文件夹外面做的事（例如安装软件、上传、提交代码）撤不回。",
                    "It ran commands. What they did outside this folder (installing, uploading, committing) cannot be undone.",
                )
                .into(),
            );
        }
        if !nothing {
            lines.push(
                tr(
                    "撤回之后还可以再恢复。",
                    "You can bring the changes back afterwards.",
                )
                .into(),
            );
        }
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            let body = div().flex().flex_col().gap_2();
            let alert = alert
                .title(tr("撤回改动？", "Undo the changes?"))
                .description(body.children(lines.clone()));
            if nothing {
                return alert.ok_text(tr("知道了", "OK"));
            }
            alert
                .show_cancel(true)
                .cancel_text(tr("取消", "Cancel"))
                .ok_text(if force {
                    tr("仍要撤回", "Undo anyway")
                } else {
                    tr("撤回", "Undo")
                })
                .ok_variant(if force {
                    ButtonVariant::Danger
                } else {
                    ButtonVariant::Primary
                })
                .on_ok(move |_, _, cx| {
                    let _ = this.update(cx, |this, cx| this.undo_round(key, force, cx));
                    true
                })
        });
    }

    fn undo_round(&mut self, key: usize, force: bool, cx: &mut Context<Self>) {
        let work = move |history: &History| {
            // 没有动的文件写在这一轮下面。
            history.undo(key, force).map(|_| Vec::new())
        };
        self.change_files(work, cx);
    }

    fn redo_round(&mut self, id: usize, cx: &mut Context<Self>) {
        let work = move |history: &History| {
            let result = history.redo(id)?;
            Ok(exceptions(&result.kept, &result.lost))
        };
        self.change_files(work, cx);
    }

    /// `work` 返回要告诉用户的话。
    fn change_files(
        &mut self,
        work: impl FnOnce(&History) -> Result<Vec<String>, SnapshotError> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        // 确认框打开期间可能又开始工作。
        let ready = !self.running && !self.undoing;
        let Some(history) = self.history.clone().filter(|_| ready) else {
            return;
        };
        self.undoing = true;
        self.undo_error = None;
        type Done = Result<Vec<String>, SnapshotError>;
        let done = |this: &mut Self, result: Done, _: &mut Context<Self>| {
            this.undoing = false;
            match result {
                Ok(notes) => {
                    this.undo_error = (!notes.is_empty()).then(|| notes.join("\n").into());
                }
                Err(error) => {
                    let failed = tr("没有成功：", "That did not work: ");
                    this.undo_error = Some(format!("{failed}{error}").into());
                }
            }
        };
        self.with_history(cx, done, move || work(&history));
        cx.notify();
    }
}
