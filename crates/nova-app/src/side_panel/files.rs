//! “文件”标签：工作文件夹里有什么。直接读文件夹，不靠 AI 提供。

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use gpui_kit::{
    component::{
        ActiveTheme as _, Icon, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
    },
    prelude::*,
    *,
};
use nova_core::tr;

/// 搜索时最多看这么多个文件，文件夹特别大时不会一直找下去。
const MAX_VISITED: usize = 50_000;
const MAX_FOUND: usize = 200;
/// 停止打字这么久才开始搜索。
const SEARCH_DELAY: Duration = Duration::from_millis(150);

pub enum FilesEvent {
    Open(PathBuf),
    /// 用户选了要看的文件夹。
    Picked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Item {
    path: PathBuf,
    name: String,
    folder: bool,
}

/// 显示出来的一行。
#[derive(Clone)]
struct Row {
    item: Item,
    depth: usize,
}

pub struct FilesView {
    folder: Option<PathBuf>,
    /// 聊天没有工作文件夹，可以自己选一个来看。
    pickable: bool,
    /// 读过的文件夹和里面的内容。
    loaded: HashMap<PathBuf, Result<Vec<Item>, String>>,
    expanded: HashSet<PathBuf>,
    /// 这次会话改过的文件，相对路径。
    changed: Vec<String>,
    search: Entity<InputState>,
    found: Option<Vec<Item>>,
    searching: Option<Task<()>>,
    _subscription: Subscription,
}

impl EventEmitter<FilesEvent> for FilesView {}

fn placeholder() -> &'static str {
    tr("按名字找文件", "Find a file by name")
}

/// 文件夹在前，再按名字排。`.git` 里是版本记录，不给人看。
fn list(folder: &Path) -> Result<Vec<Item>, String> {
    let mut items: Vec<_> = fs::read_dir(folder)
        .map_err(|error| error.to_string())?
        .flatten()
        .filter(|entry| entry.file_name() != ".git")
        .map(|entry| {
            let path = entry.path();
            Item {
                name: entry.file_name().to_string_lossy().into_owned(),
                folder: path.is_dir(),
                path,
            }
        })
        .collect();
    items.sort_by_cached_key(|item| (!item.folder, item.name.to_lowercase()));
    Ok(items)
}

/// 名字或路径里含有 `query` 的文件。`.gitignore` 里排除的不找，多半是自动生成的。
fn find(folder: &Path, query: &str) -> Vec<Item> {
    let query = query.to_lowercase().replace('\\', "/");
    ignore::WalkBuilder::new(folder)
        .hidden(false)
        .require_git(false)
        .filter_entry(|entry| entry.file_name() != ".git")
        .build()
        .flatten()
        .take(MAX_VISITED)
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .filter_map(|entry| {
            let name = relative(entry.path(), folder);
            name.to_lowercase().contains(&query).then(|| Item {
                name,
                folder: false,
                path: entry.into_path(),
            })
        })
        .take(MAX_FOUND)
        .collect()
}

pub fn relative(path: &Path, folder: &Path) -> String {
    nova_agents::relative_path(&path.to_string_lossy(), folder).replace('\\', "/")
}

pub fn file_icon(path: &Path) -> Icon {
    use gpui_kit::assets::IconName;
    let extension = path.extension().unwrap_or_default().to_string_lossy();
    Icon::new(match extension.to_lowercase().as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" => IconName::FileImage,
        "md" | "txt" | "pdf" | "doc" | "docx" | "rtf" => IconName::FileText,
        "html" | "htm" => IconName::Globe,
        "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "css" | "json" | "toml" | "yaml" | "yml"
        | "go" | "java" | "c" | "h" | "cpp" | "cs" | "sql" | "sh" | "ps1" | "xml" => {
            IconName::FileCode
        }
        _ => IconName::File,
    })
}

impl FilesView {
    pub fn new(
        folder: Option<PathBuf>,
        pickable: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder()));
        let subscription = cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.run_search(cx);
            }
        });
        Self {
            folder,
            pickable,
            loaded: HashMap::new(),
            expanded: HashSet::new(),
            changed: Vec::new(),
            search,
            found: None,
            searching: None,
            _subscription: subscription,
        }
    }

    pub fn language_changed(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| {
            search.set_placeholder(placeholder(), window, cx)
        });
    }

    pub fn folder(&self) -> Option<&Path> {
        self.folder.as_deref()
    }

    pub fn set_folder(&mut self, folder: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.folder != folder {
            self.folder = folder;
            self.loaded.clear();
            self.expanded.clear();
            self.run_search(cx);
            self.refresh(cx);
        }
    }

    pub fn set_changed(&mut self, changed: Vec<String>, cx: &mut Context<Self>) {
        if self.changed != changed {
            self.changed = changed;
            cx.notify();
        }
    }

    /// 重新读展开着的文件夹。
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let folders: Vec<_> = self.folder.iter().chain(&self.expanded).cloned().collect();
        self.load(folders, cx);
    }

    fn load(&self, folders: Vec<PathBuf>, cx: &mut Context<Self>) {
        let root = self.folder.clone();
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn(async move {
                    let read = |folder: PathBuf| {
                        let items = list(&folder);
                        (folder, items)
                    };
                    folders.into_iter().map(read).collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                // 读的时候可能换了文件夹。
                if this.folder == root {
                    this.loaded.extend(loaded);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn toggle(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        if !self.expanded.remove(&folder) {
            self.expanded.insert(folder.clone());
            self.load(vec![folder], cx);
        }
        cx.notify();
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_string();
        let Some(folder) = self.folder.clone().filter(|_| !query.is_empty()) else {
            self.found = None;
            self.searching = None;
            cx.notify();
            return;
        };
        self.searching = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DELAY).await;
            let found = cx
                .background_spawn(async move { find(&folder, &query) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.found = Some(found);
                this.searching = None;
                cx.notify();
            });
        }));
    }

    fn pick(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    this.set_folder(Some(path), cx);
                    cx.emit(FilesEvent::Picked);
                });
            }
        })
        .detach();
    }

    fn rows(&self) -> Vec<Row> {
        let row = |item: &Item, depth| Row {
            item: item.clone(),
            depth,
        };
        if let Some(found) = &self.found {
            return found.iter().map(|item| row(item, 0)).collect();
        }
        // 用栈展开，链接绕回上层时也只会显示用户点开过的。
        let mut rows = Vec::new();
        let mut stack: Vec<Row> = Vec::new();
        let push = |folder: &Path, depth, stack: &mut Vec<Row>| {
            if let Some(Ok(items)) = self.loaded.get(folder) {
                stack.extend(items.iter().rev().map(|item| row(item, depth)));
            }
        };
        if let Some(folder) = &self.folder {
            push(folder, 0, &mut stack);
        }
        while let Some(next) = stack.pop() {
            if next.item.folder && self.expanded.contains(&next.item.path) {
                push(&next.item.path, next.depth + 1, &mut stack);
            }
            rows.push(next);
        }
        rows
    }

    fn render_row(&self, index: usize, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let Row { item, depth } = row;
        let muted = cx.theme().muted_foreground;
        let hover = cx.theme().accent;
        let arrow = item.folder.then(|| {
            Icon::new(if self.expanded.contains(&item.path) {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .xsmall()
            .text_color(muted)
        });
        let icon = if item.folder {
            Icon::new(IconName::Folder)
        } else {
            file_icon(&item.path)
        };
        let (path, folder) = (item.path.clone(), item.folder);
        div()
            .id(("file", index))
            .w_full()
            .h(px(28.))
            .pl(px(8. + 16. * *depth as f32))
            .pr_2()
            .flex()
            .items_center()
            .gap_1()
            .rounded_md()
            .text_sm()
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .on_click(cx.listener(move |this, _, _, cx| {
                if folder {
                    this.toggle(path.clone(), cx);
                } else {
                    cx.emit(FilesEvent::Open(path.clone()));
                }
            }))
            .child(div().w(px(14.)).flex_none().children(arrow))
            .child(icon.small().text_color(muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(SharedString::from(item.name.clone())),
            )
            .into_any_element()
    }

    /// 这次改过的文件放在最上面，不用在文件夹里找。
    fn render_changed(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let folder = self.folder.as_ref()?;
        if self.changed.is_empty() || self.found.is_some() {
            return None;
        }
        let muted = cx.theme().muted_foreground;
        let hover = cx.theme().accent;
        let rows = self.changed.iter().enumerate().map(|(index, name)| {
            let path = folder.join(name);
            div()
                .id(("changed-file", index))
                .h(px(28.))
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .rounded_md()
                .text_sm()
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .child(file_icon(&path).small().text_color(muted))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(SharedString::from(name.clone())),
                )
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(FilesEvent::Open(path.clone()))))
        });
        Some(
            div()
                .px_2()
                .pb_2()
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(muted)
                        .child(tr("这次改过的", "Changed in this session")),
                )
                .child(
                    div()
                        .id("changed-files")
                        .max_h(px(170.))
                        .overflow_y_scroll()
                        .children(rows),
                )
                .child(
                    div()
                        .px_2()
                        .pt_2()
                        .text_xs()
                        .text_color(muted)
                        .child(tr("全部文件", "All files")),
                )
                .into_any_element(),
        )
    }
}

impl Render for FilesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pick = Button::new("pick-files-folder")
            .small()
            .icon(IconName::FolderOpen)
            .label(tr("选择文件夹", "Choose a folder"))
            .on_click(cx.listener(|this, _, _, cx| this.pick(cx)));
        let Some(folder) = self.folder.clone() else {
            let text = tr(
                "选一个文件夹，就能在这里查看里面的文件。",
                "Choose a folder to look at its files here.",
            );
            return div()
                .size_full()
                .p_6()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(div().text_center().child(text))
                .children(self.pickable.then_some(pick))
                .into_any_element();
        };
        let rows = self.rows();
        let note = match self.loaded.get(&folder) {
            _ if self.found.as_ref().is_some_and(Vec::is_empty) => {
                Some(tr("没有找到", "Nothing found").to_string())
            }
            Some(Err(error)) => Some(format!(
                "{}: {error}",
                tr("读不出这个文件夹", "Cannot read this folder")
            )),
            Some(Ok(items)) if items.is_empty() => {
                Some(tr("文件夹是空的", "This folder is empty").to_string())
            }
            _ => None,
        };
        let count = rows.len();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .p_2()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.search)
                                .small()
                                .cleanable(true)
                                .prefix(Icon::new(IconName::Search).small()),
                        ),
                    )
                    .children(
                        self.pickable
                            .then(|| pick.ghost().label("").tooltip(folder.display().to_string())),
                    )
                    .child(
                        Button::new("open-in-explorer")
                            .ghost()
                            .small()
                            .icon(Icon::new(gpui_kit::assets::IconName::ExternalLink))
                            .tooltip(tr("在资源管理器里打开", "Open in File Explorer"))
                            .on_click(move |_, _, cx| cx.open_with_system(&folder)),
                    ),
            )
            .children(self.render_changed(cx))
            .children(note.map(|note| {
                div()
                    .px_4()
                    .py_2()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(note)
            }))
            .child(
                div().flex_1().min_h_0().px_2().child(
                    uniform_list(
                        "files",
                        count,
                        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                            range
                                .map(|index| this.render_row(index, &rows[index], cx))
                                .collect::<Vec<_>>()
                        }),
                    )
                    .size_full(),
                ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{find, list};

    #[test]
    fn lists_folders_first_and_finds_by_path() {
        let root = std::env::temp_dir().join(format!("nova-files-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for folder in [".git", "src", "out"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        for file in ["B.txt", "a.txt", ".gitignore", "src/主页.html", "out/a.txt"] {
            fs::write(root.join(file), "out/\n").unwrap();
        }
        let names: Vec<_> = list(&root).unwrap().into_iter().map(|i| i.name).collect();
        assert_eq!(names, ["out", "src", ".gitignore", "a.txt", "B.txt"]);
        let found = |query| {
            let items = find(&root, query).into_iter().map(|i| i.name);
            items.collect::<Vec<_>>()
        };
        assert_eq!(found("SRC\\主"), ["src/主页.html"]);
        assert_eq!(found("a.TXT"), ["a.txt"], "排除的文件夹不找");
        assert!(list(&root.join("没有")).is_err());
        fs::remove_dir_all(&root).unwrap();
    }
}
