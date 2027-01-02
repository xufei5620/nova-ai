//! 侧边栏：新建、搜索，以及按“置顶、项目、最近”分好的会话。

use std::{collections::HashMap, path::Path};

use gpui_kit::{
    assets::IconName as Lucide,
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
        StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::{DialogAction, DialogFooter},
        input::{Input, InputState},
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
        spinner::Spinner,
    },
    prelude::*,
    *,
};
use nova_agents::AgentKind;
use nova_core::tr;
use nova_store::{Place, Project, SessionSummary, WorkKind};

use super::{Page, Workspace, search_label};
use crate::{account, agent::brand_icon, bots, team, theme::quiet, update};

/// 每个项目先显示这么多条，其余点“显示全部”。
const SHOWN_IN_PROJECT: usize = 5;
const SHOWN_IN_RECENT: usize = 10;
/// 搜索结果和归档先显示这么多条。
const SHOWN_IN_LONG: usize = 50;
/// 点一次最多再显示这么多条。几千条一起排版会让整个窗口卡住。
const MORE: usize = 100;
pub(super) const COLLAPSED: &str = "sidebar.collapsed";
pub(super) const CLOSED: &str = "sidebar.closed";
pub(super) const SORT: &str = "sidebar.sort";
pub(super) const BY_NAME: &str = "name";
/// 各个分区在 [`Sidebar::closed`] 里的名字，不会和项目重名。
const PINNED: &str = "@pinned";
const PROJECTS: &str = "@projects";
const RECENT: &str = "@recent";
const ARCHIVED: &str = "@archived";
const FOUND: &str = "@found";

/// 侧边栏的状态。会话本身在 [`Workspace`] 里。
#[derive(Default)]
pub(super) struct Sidebar {
    pub places: HashMap<String, Place>,
    /// 用户建的或改过名字的项目。
    pub projects: Vec<Project>,
    pub collapsed: bool,
    /// 收起的项目和分区。
    pub closed: Vec<String>,
    /// 按名称排列，否则最近用过的在前。
    pub by_name: bool,
    /// 正在选择多个会话时，已经选中的。
    pub selected: Option<Vec<String>>,
    searching: bool,
    /// 点过“显示全部”的项目和分区，比平时多显示几条。
    pub more: HashMap<String, usize>,
    show_archived: bool,
}

/// 正在拖动的会话，拖的时候显示它的标题。
#[derive(Clone)]
struct DraggedSession {
    id: String,
    title: SharedString,
}

impl Render for DraggedSession {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(220.))
            .px_3()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .text_sm()
            .truncate()
            .child(self.title.clone())
    }
}

/// 从 1970 年起的秒数。
pub(super) fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_secs() as i64)
}

/// 多久以前，写得尽量短。
fn ago(seconds: i64) -> String {
    let (count, (zh, en)) = elapsed(seconds);
    match count {
        0 => tr(zh, en).into(),
        _ => format!("{count}{}", tr(zh, en)),
    }
}

/// 数量和中英文单位。不到一分钟时数量是 0。
fn elapsed(seconds: i64) -> (i64, (&'static str, &'static str)) {
    const MINUTE: i64 = 60;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
    match seconds {
        ..MINUTE => (0, ("刚刚", "now")),
        MINUTE..HOUR => (seconds / MINUTE, (" 分钟", "m")),
        HOUR..DAY => (seconds / HOUR, (" 小时", "h")),
        _ if seconds < 7 * DAY => (seconds / DAY, (" 天", "d")),
        _ if seconds < 30 * DAY => (seconds / (7 * DAY), (" 周", "w")),
        _ if seconds < 365 * DAY => (seconds / (30 * DAY), (" 个月", "mo")),
        _ => (seconds / (365 * DAY), (" 年", "y")),
    }
}

/// 一组会话，按最近使用排列。
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Sections {
    /// 等用户处理的，不管它属于哪里都排在最前。
    pub waiting: Vec<String>,
    pub pinned: Vec<String>,
    pub projects: Vec<(Project, Vec<String>)>,
    pub recent: Vec<String>,
    pub archived: Vec<String>,
}

fn folder_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map_or_else(|| path.into(), |name| name.to_string_lossy().into_owned())
}

impl Workspace {
    fn place(&self, id: &str) -> Place {
        self.sidebar.places.get(id).cloned().unwrap_or_default()
    }

    /// 换了搜索词，结果重新从头显示。
    pub(super) fn forget_found(&mut self) {
        self.sidebar.more.remove(FOUND);
    }

    /// 会话所在的项目：用户指定的优先，否则是它的工作文件夹。
    pub(super) fn project_of(&self, id: &str) -> Option<&str> {
        let place = self.sidebar.places.get(id);
        match place.and_then(|place| place.project.as_deref()) {
            Some(key) => Some(key).filter(|key| !key.is_empty()),
            None => self.agent_records.get(id).map(|record| record.cwd.as_str()),
        }
    }

    fn project_name(&self, key: &str) -> String {
        let named = self.sidebar.projects.iter().find(|p| p.key == key);
        named.map_or_else(|| folder_name(key), |project| project.name.clone())
    }

    /// 在等用户审批或回答。
    fn needs_user(&self, id: &str, cx: &App) -> bool {
        let agent = self.agents.get(id);
        let team = self.teams.get(id);
        agent.is_some_and(|agent| agent.read(cx).needs_approval())
            || team.is_some_and(|team| team.read(cx).needs_user(cx))
    }

    /// 每次刷新都会算一遍，会话可能有几千个，所以只复制会话编号。
    pub(super) fn sections(&self, cx: &App) -> Sections {
        let mut sections = Sections::default();
        for session in &self.sessions {
            let id = session.id.clone();
            let place = self.sidebar.places.get(&id);
            if self.needs_user(&id, cx) {
                sections.waiting.push(id);
            } else if place.is_some_and(|place| place.archived) {
                sections.archived.push(id);
            } else if place.is_some_and(|place| place.pinned) {
                sections.pinned.push(id);
            } else if let Some(key) = self.project_of(&id) {
                match sections.projects.iter_mut().find(|(p, _)| p.key == key) {
                    Some((_, ids)) => ids.push(id),
                    None => {
                        let (key, name) = (key.to_string(), self.project_name(key));
                        sections.projects.push((Project { key, name }, vec![id]));
                    }
                }
            } else {
                sections.recent.push(id);
            }
        }
        // 空项目也要看得到，才能往里放东西。
        for project in &self.sidebar.projects {
            if sections.projects.iter().all(|(p, _)| p.key != project.key) {
                sections.projects.push((project.clone(), Vec::new()));
            }
        }
        if self.sidebar.by_name {
            let titles: HashMap<_, _> = self
                .sessions
                .iter()
                .map(|session| (session.id.as_str(), session.title.to_lowercase()))
                .collect();
            let lists = [
                &mut sections.pinned,
                &mut sections.recent,
                &mut sections.archived,
            ];
            let inside = sections.projects.iter_mut().map(|(_, ids)| ids);
            for ids in lists.into_iter().chain(inside) {
                ids.sort_by_key(|id| titles.get(id.as_str()));
            }
            sections
                .projects
                .sort_by_key(|(project, _)| project.name.to_lowercase());
        }
        sections
    }

    /// 全部项目，包括空的。
    pub fn project_choices(&self, cx: &App) -> Vec<Project> {
        let projects = self.sections(cx).projects.into_iter();
        projects.map(|(project, _)| project).collect()
    }

    /// 收起或展开一个项目或分区，下次打开时还是这样。
    fn toggle_closed(&mut self, key: &str, cx: &mut Context<Self>) {
        flip(&mut self.sidebar.closed, key);
        self.save_closed(cx);
    }

    fn save_closed(&self, cx: &mut Context<Self>) {
        drop(
            self.store
                .set_setting(CLOSED, self.sidebar.closed.join("\n")),
        );
        cx.notify();
    }

    pub(super) fn set_by_name(&mut self, by_name: bool, cx: &mut Context<Self>) {
        self.sidebar.by_name = by_name;
        let value = if by_name { BY_NAME } else { "recent" };
        drop(self.store.set_setting(SORT, value.into()));
        cx.notify();
    }

    /// 拖到项目或“最近”里。置顶和归档的也会真的挪过去。
    fn drop_into(&mut self, id: &str, project: String, cx: &mut Context<Self>) {
        let change = |place: &mut Place| {
            place.project = Some(project);
            place.pinned = false;
            place.archived = false;
        };
        self.change_place(id, change, cx);
    }

    /// 改变会话在侧边栏里的位置并保存。
    pub(super) fn change_place(
        &mut self,
        id: &str,
        change: impl FnOnce(&mut Place),
        cx: &mut Context<Self>,
    ) {
        let mut place = self.place(id);
        change(&mut place);
        let saved = self.store.set_place(id, place.clone());
        self.sidebar.places.insert(id.into(), place);
        cx.spawn(async move |this, cx| {
            if let Ok(Err(error)) = saved.await {
                let _ = this.update(cx, |this, cx| {
                    let title = tr(
                        "侧边栏的改动没有保存成功",
                        "The sidebar change was not saved",
                    );
                    this.notice = Some(format!("{title}: {error}").into());
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn save_project(&mut self, project: Project, cx: &mut Context<Self>) {
        match self
            .sidebar
            .projects
            .iter_mut()
            .find(|p| p.key == project.key)
        {
            Some(known) => known.name = project.name.clone(),
            None => self.sidebar.projects.push(project.clone()),
        }
        drop(self.store.save_project(project));
        cx.notify();
    }

    /// 去掉项目，里面的会话回到“最近”。
    pub(super) fn remove_project(&mut self, key: &str, cx: &mut Context<Self>) {
        let inside: Vec<_> = self
            .sessions
            .iter()
            .filter(|session| self.project_of(&session.id) == Some(key))
            .map(|session| session.id.clone())
            .collect();
        for id in inside {
            self.change_place(&id, |place| place.project = Some(String::new()), cx);
        }
        self.sidebar.projects.retain(|project| project.key != key);
        drop(self.store.delete_project(key));
        cx.notify();
    }

    fn set_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        self.sidebar.collapsed = collapsed;
        drop(self.store.set_setting(COLLAPSED, collapsed.to_string()));
        cx.notify();
    }

    fn toggle_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar.searching = !self.sidebar.searching;
        let searching = self.sidebar.searching;
        self.search.update(cx, |input, cx| {
            if searching {
                input.focus(window, cx);
            } else {
                input.set_value("", window, cx);
            }
        });
        if !searching {
            self.found = None;
        }
        cx.notify();
    }

    /// 输入一个名字的对话框。
    pub fn ask_name(
        title: &'static str,
        value: String,
        window: &mut Window,
        cx: &mut App,
        done: impl Fn(String, &mut App) + Clone + 'static,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
        let focus = input.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let (value, done) = (input.clone(), done.clone());
            dialog
                .title(title)
                .child(Input::new(&input).id("name").aria_label(tr("名称", "Name")))
                .footer(
                    DialogFooter::new().child(
                        DialogAction::new().child(
                            Button::new("confirm-name")
                                .primary()
                                .label(tr("保存", "Save")),
                        ),
                    ),
                )
                .on_ok(move |_, _, cx| {
                    let name = value.read(cx).value().trim().to_string();
                    if name.is_empty() {
                        return false;
                    }
                    done(name, cx);
                    true
                })
        });
        focus.update(cx, |input, cx| input.focus(window, cx));
    }

    /// 新建项目，并把 `session` 放进去。
    fn ask_new_project(
        this: &WeakEntity<Self>,
        session: Option<String>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let this = this.clone();
        let title = tr("新建项目", "New project");
        Self::ask_name(title, String::new(), window, cx, move |name, cx| {
            let key = uuid::Uuid::new_v4().to_string();
            let _ = this.update(cx, |this, cx| {
                let project = Project {
                    key: key.clone(),
                    name,
                };
                this.save_project(project, cx);
                if let Some(id) = &session {
                    this.change_place(id, |place| place.project = Some(key), cx);
                }
            });
        });
    }

    fn render_session(&self, id: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let found = self.found.iter().flatten();
        let session = self.sessions.iter().chain(found).find(|s| s.id == id)?;
        let record = self.agent_records.get(id);
        let icon = record.map(|record| {
            let other = || match record.agent.as_str() {
                team::KEY => Icon::new(Lucide::Users),
                _ => Icon::new(IconName::Bot),
            };
            AgentKind::from_key(&record.agent)
                .map_or_else(other, brand_icon)
                .small()
        });
        // 和 bot 聊的，让人一眼看出是哪个。
        let bot = self.bots.read(cx).of_session(id).map(str::to_string);
        let bot = bot.map(|bot| match self.bots.read(cx).get(&bot) {
            Some(bot) => bots::avatar(&bot, px(18.), cx).into_any_element(),
            None => Icon::new(Lucide::Bot).small().into_any_element(),
        });
        let agent = self.agents.get(id).map(|agent| agent.read(cx));
        let waiting = self.needs_user(id, cx);
        let running = agent.is_some_and(|agent| agent.is_running())
            || self
                .teams
                .get(id)
                .is_some_and(|team| team.read(cx).is_running())
            || self
                .chats
                .get(id)
                .is_some_and(|chat| chat.read(cx).is_running());
        let open = id.to_string();
        let title = SharedString::from(session.title.clone());
        let group = SharedString::from(format!("row-{id}"));
        let selected = self.sidebar.selected.as_ref();
        let marked = selected.map(|ids| ids.iter().any(|known| known == id));
        let mark = marked.map(|marked| {
            Icon::new(match marked {
                true => Lucide::CircleCheck,
                false => Lucide::Circle,
            })
            .small()
        });
        let used = self.sidebar.places.get(id).and_then(|place| place.used);
        let used = used.map(|used| ago(now() - used));
        let status = if waiting {
            let text = div().text_color(cx.theme().warning);
            Some(text.child(tr("待批准", "Waiting")).into_any_element())
        } else if running {
            Some(Spinner::new().xsmall().into_any_element())
        } else {
            let text = used.map(|used| div().text_color(cx.theme().muted_foreground).child(used));
            text.map(IntoElement::into_any_element)
        };
        // 平时右边是状态和时间，鼠标放上去换成“…”。
        let status = div().flex_none().text_xs().children(status);
        let status = match marked {
            Some(_) => status,
            None => status.group_hover(group.clone(), |style| style.opacity(0.)),
        };
        let menu = marked.is_none().then(|| {
            div()
                .absolute()
                .right_0()
                .top_0()
                .h_full()
                .flex()
                .items_center()
                .opacity(0.)
                .group_hover(group.clone(), |style| style.opacity(1.))
                .child(
                    Button::new(SharedString::from(format!("menu-{id}")))
                        .ghost()
                        .small()
                        // 键盘用 Shift+F10 打开同一个菜单。
                        .tab_stop(false)
                        .icon(IconName::Ellipsis)
                        .tooltip(tr("更多操作", "More"))
                        .dropdown_menu(self.session_menu(session, cx)),
                )
        });
        let dragged = DraggedSession {
            id: id.into(),
            title: title.clone(),
        };
        let row = div()
            .id(group.clone())
            .group(group)
            .relative()
            .flex()
            .items_center()
            .child(
                Button::new(SharedString::from(format!("session-{id}")))
                    .ghost()
                    .flex_1()
                    .min_w_0()
                    .justify_start()
                    .selected(self.page == Page::Session && id == self.active)
                    // 名字太长显示不全时，停一下能看到全名。
                    .when(title.chars().count() > 12, |this| {
                        this.tooltip(title.clone())
                    })
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_2()
                            .children(mark)
                            .children(icon)
                            .children(bot)
                            .child(div().flex_1().min_w_0().truncate().child(title))
                            .child(status),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        match &mut this.sidebar.selected {
                            Some(ids) => {
                                flip(ids, &open);
                                cx.notify();
                            }
                            None => this.open_session(open.clone(), window, cx),
                        }
                    })),
            )
            .children(menu);
        if marked.is_some() {
            return Some(row.into_any_element());
        }
        let row = row.on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()));
        Some(
            row.context_menu(self.session_menu(session, cx))
                .into_any_element(),
        )
    }

    /// 一个会话的菜单，“…”和鼠标右键共用。
    fn session_menu(
        &self,
        session: &SessionSummary,
        cx: &mut Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let (this, session) = (cx.weak_entity(), session.clone());
        {
            move |menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>| {
                let id = session.id.clone();
                // 打开菜单时才取：每一行都先备好，会话多时整个窗口都会变慢。
                let known = this.read_with(cx, |this, cx| {
                    let current = this.project_of(&id).map(str::to_string);
                    (this.place(&id), current, this.project_choices(cx))
                });
                let (place, current, projects) = known.unwrap_or_default();
                // 菜单项：改变位置。
                let change = |label: &'static str, icon: Lucide, change: fn(&mut Place)| {
                    let (this, id) = (this.clone(), id.clone());
                    PopupMenuItem::new(label)
                        .icon(Icon::new(icon))
                        .on_click(move |_, _, cx| {
                            let _ = this.update(cx, |this, cx| this.change_place(&id, change, cx));
                        })
                };
                let pin = match place.pinned {
                    true => change(tr("取消置顶", "Unpin"), Lucide::PinOff, |p| {
                        p.pinned = false
                    }),
                    false => change(tr("置顶", "Pin"), Lucide::Pin, |p| p.pinned = true),
                };
                let archive = match place.archived {
                    true => change(
                        tr("取消归档", "Unarchive"),
                        Lucide::ArchiveRestore,
                        |p| p.archived = false,
                    ),
                    false => change(tr("归档", "Archive"), Lucide::Archive, |p| {
                        p.archived = true
                    }),
                };
                let (rename, to_rename) = (this.clone(), session.clone());
                let (delete, to_delete) = (this.clone(), session.clone());
                let (select, to_select) = (this.clone(), session.id.clone());
                let (moving, projects, current) = (this.clone(), projects.clone(), current.clone());
                menu.item(pin)
                    .item(
                        PopupMenuItem::new(tr("重命名", "Rename"))
                            .icon(Icon::new(Lucide::Pencil))
                            .on_click(move |_, window, cx| {
                                Self::open_rename_dialog(&rename, &to_rename, window, cx)
                            }),
                    )
                    .submenu_with_icon(
                        Some(Icon::new(IconName::Folder)),
                        tr("移到项目", "Move to project"),
                        window,
                        cx,
                        move |menu, _, _| {
                            let mut menu = menu.scrollable(true).max_h(px(360.));
                            for project in &projects {
                                let here = current.as_ref() == Some(&project.key);
                                let (this, id) = (moving.clone(), id.clone());
                                let key = project.key.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(project.name.clone())
                                        .checked(here)
                                        .on_click(move |_, _, cx| {
                                            let _ = this.update(cx, |this, cx| {
                                                let key = Some(key.clone());
                                                this.change_place(&id, |p| p.project = key, cx)
                                            });
                                        }),
                                );
                            }
                            if current.is_some() {
                                let (this, id) = (moving.clone(), id.clone());
                                menu = menu.item(
                                    PopupMenuItem::new(tr("移出项目", "Remove from project"))
                                        .on_click(move |_, _, cx| {
                                            let _ = this.update(cx, |this, cx| {
                                                let none = Some(String::new());
                                                this.change_place(&id, |p| p.project = none, cx)
                                            });
                                        }),
                                );
                            }
                            let (this, id) = (moving.clone(), id.clone());
                            menu.item(
                                PopupMenuItem::new(tr("新建项目…", "New project…")).on_click(
                                    move |_, window, cx| {
                                        Self::ask_new_project(&this, Some(id.clone()), window, cx)
                                    },
                                ),
                            )
                        },
                    )
                    .item(archive)
                    .item(
                        PopupMenuItem::new(tr("选择多个…", "Select several…"))
                            .icon(Icon::new(Lucide::ListChecks))
                            .on_click(move |_, _, cx| {
                                let first = vec![to_select.clone()];
                                let _ = select.update(cx, |this, cx| {
                                    this.sidebar.selected = Some(first);
                                    cx.notify();
                                });
                            }),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new(tr("删除", "Delete"))
                            .icon(Icon::new(Lucide::Trash))
                            .on_click(move |_, window, cx| {
                                Self::open_delete_dialog(&delete, &to_delete, window, cx)
                            }),
                    )
            }
        }
    }

    fn render_sessions(&self, ids: &[String], cx: &mut Context<Self>) -> Vec<AnyElement> {
        ids.iter()
            .filter_map(|id| self.render_session(id, cx))
            .collect()
    }

    /// 先显示前 `limit` 条，其余点“显示全部”。
    fn render_some(
        &self,
        key: &str,
        ids: &[String],
        limit: usize,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let more = self.sidebar.more.get(key).copied().unwrap_or_default();
        let shown = ids.len().min(limit + more);
        let left = ids.len() - shown;
        let mut rows = self.render_sessions(&ids[..shown], cx);
        let button = |name: &str, label: String, more: usize, cx: &mut Context<Self>| {
            let id = SharedString::from(format!("{name}-{key}"));
            let key = key.to_string();
            Button::new(id)
                .ghost()
                .small()
                .text_color(cx.theme().muted_foreground)
                .label(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.sidebar.more.insert(key.clone(), more);
                    cx.notify();
                }))
        };
        let expand = (left > 0).then(|| {
            let label = match left <= MORE {
                true => tr("显示全部", "Show all"),
                false => tr("显示更多", "Show more"),
            };
            button("all", format!("{label} ({})", ids.len()), more + MORE, cx)
        });
        let collapse = (more > 0 && ids.len() > limit)
            .then(|| button("less", tr("收起", "Show less").into(), 0, cx));
        if expand.is_some() || collapse.is_some() {
            let buttons = div().flex().justify_center().children(expand);
            rows.push(buttons.children(collapse).into_any_element());
        }
        rows
    }

    /// 分区的标题，整行都能点，箭头一直显示是收起还是展开。
    fn heading(&self, key: &'static str, title: &'static str, cx: &mut Context<Self>) -> Button {
        let open = !self.sidebar.closed.iter().any(|known| known == key);
        section(key, title.into(), open, cx)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_closed(key, cx)))
    }

    /// 排序、全部收起和选择多个。
    fn organize_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (this, by_name) = (cx.weak_entity(), self.sidebar.by_name);
        let keys: Vec<_> = self
            .project_choices(cx)
            .into_iter()
            .map(|p| p.key)
            .collect();
        let all_closed = keys.iter().all(|key| self.sidebar.closed.contains(key));
        let selecting = self.sidebar.selected.is_some();
        Button::new("organize")
            .ghost()
            .xsmall()
            .icon(Lucide::ListFilter)
            .tooltip(tr("排序和整理", "Sort and organize"))
            .dropdown_menu(move |menu, _, _| {
                let sort = |label: &'static str, value: bool| {
                    let this = this.clone();
                    PopupMenuItem::new(label)
                        .checked(by_name == value)
                        .on_click(move |_, _, cx| {
                            let _ = this.update(cx, |this, cx| this.set_by_name(value, cx));
                        })
                };
                let (fold, select, keys) = (this.clone(), this.clone(), keys.clone());
                menu.item(sort(tr("最近用过的在前", "Recently used first"), false))
                    .item(sort(tr("按名称", "By name"), true))
                    .separator()
                    .when(!keys.is_empty(), |menu| {
                        let label = match all_closed {
                            true => tr("展开全部项目", "Expand all projects"),
                            false => tr("收起全部项目", "Collapse all projects"),
                        };
                        menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                            let _ = fold.update(cx, |this, cx| {
                                this.sidebar.closed.retain(|key| !keys.contains(key));
                                if !all_closed {
                                    this.sidebar.closed.extend(keys.iter().cloned());
                                }
                                this.save_closed(cx);
                            });
                        }))
                    })
                    .item({
                        let label = match selecting {
                            true => tr("退出选择", "Stop selecting"),
                            false => tr("选择多个…", "Select several…"),
                        };
                        PopupMenuItem::new(label).on_click(move |_, _, cx| {
                            let _ =
                                select.update(cx, |this, cx| this.select_several(!selecting, cx));
                        })
                    })
            })
    }

    fn render_project(
        &self,
        project: &Project,
        ids: &[String],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = project.key.clone();
        let open = !self.sidebar.closed.contains(&key);
        let rows = open.then(|| self.render_some(&key, ids, SHOWN_IN_PROJECT, cx));
        let id = |name: &str| SharedString::from(format!("{name}-{key}"));
        let (toggle, create, into) = (key.clone(), key.clone(), key.clone());
        let group = id("project-row");
        let (this, menu_project) = (cx.weak_entity(), project.clone());
        div()
            .flex()
            .flex_col()
            .rounded_md()
            .drag_over::<DraggedSession>(|style, _, _, cx| style.bg(cx.theme().accent))
            .on_drop(cx.listener(move |this, dragged: &DraggedSession, _, cx| {
                this.drop_into(&dragged.id, into.clone(), cx)
            }))
            .child(
                div()
                    .group(group.clone())
                    .flex()
                    .items_center()
                    .child(
                        Button::new(id("project"))
                            .ghost()
                            .flex_1()
                            .min_w_0()
                            .justify_start()
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Icon::new(if open {
                                            IconName::FolderOpen
                                        } else {
                                            IconName::Folder
                                        })
                                        .small(),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .child(SharedString::from(project.name.clone())),
                                    )
                                    .child(chevron(open).text_color(cx.theme().muted_foreground)),
                            )
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.toggle_closed(&toggle, cx)),
                            ),
                    )
                    .child(
                        div()
                            .opacity(0.)
                            .group_hover(group, |style| style.opacity(1.))
                            .child(
                                Button::new(id("project-menu"))
                                    .ghost()
                                    .small()
                                    .icon(IconName::Ellipsis)
                                    .tooltip(tr("更多操作", "More"))
                                    .dropdown_menu(move |menu, _, _| {
                                        let (rename, remove) = (this.clone(), this.clone());
                                        let project = menu_project.clone();
                                        let key = project.key.clone();
                                        menu.item(
                                            PopupMenuItem::new(tr("重命名", "Rename")).on_click(
                                                move |_, window, cx| {
                                                    let (this, key) =
                                                        (rename.clone(), project.key.clone());
                                                    let title = tr("重命名项目", "Rename project");
                                                    let name = project.name.clone();
                                                    Self::ask_name(
                                                        title,
                                                        name,
                                                        window,
                                                        cx,
                                                        move |name, cx| {
                                                            let key = key.clone();
                                                            let _ = this.update(cx, |this, cx| {
                                                                this.save_project(
                                                                    Project { key, name },
                                                                    cx,
                                                                )
                                                            });
                                                        },
                                                    )
                                                },
                                            ),
                                        )
                                        .item(
                                            PopupMenuItem::new(tr(
                                                "移除项目（保留对话）",
                                                "Remove project, keep chats",
                                            ))
                                            .on_click(move |_, _, cx| {
                                                let _ = remove.update(cx, |this, cx| {
                                                    this.remove_project(&key, cx)
                                                });
                                            }),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        Button::new(id("project-new"))
                            .ghost()
                            .small()
                            .icon(Lucide::SquarePen)
                            .tooltip(tr("在这个项目里新建", "New in this project"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.new_in_project(&create, window, cx)
                            })),
                    ),
            )
            .children(rows.map(|rows| div().pl_4().flex().flex_col().children(rows)))
            .into_any_element()
    }

    /// 左下角的头像、名字和余额，点开才有设置。
    fn render_account(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let account = account::get(cx);
        let account = account.as_ref().map(|account| account.read(cx));
        let email = account.and_then(|account| account.email().map(SharedString::new));
        let signed_out = tr("未登录", "Not signed in");
        let name = match account.and_then(|account| account.name()) {
            Some(name) => SharedString::new(name),
            None => signed_out.into(),
        };
        let balance = account.and_then(|account| account.balance());
        let can_sign_in = account.is_some_and(|account| !account.is_loading());
        let avatar = avatar(email.as_ref().map(|_| name.as_ref()), cx);
        let button = Button::new("account")
            .custom(quiet(cx.theme().sidebar_foreground, cx))
            .accessibility_label(name.clone());
        let button = if self.sidebar.collapsed {
            button.px_0().w_8().tooltip(name).child(avatar)
        } else {
            button.w_full().px_2().child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(avatar)
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .children(balance.clone().map(|balance| {
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(balance)
                    })),
            )
        };
        button.dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
            // 菜单项：打开一页。
            let open =
                |label: SharedString,
                 icon: Icon,
                 open: fn(&mut Self, &mut Window, &mut Context<Self>)| {
                    let this = this.clone();
                    PopupMenuItem::new(label)
                        .icon(icon)
                        .on_click(move |_, window, cx| {
                            let _ = this.update(cx, |this, cx| open(this, window, cx));
                        })
                };
            let menu = menu.min_w(px(240.));
            let menu = match &email {
                Some(email) => {
                    let balance = balance.clone().unwrap_or_else(|| "…".into());
                    let balance = format!("{}  {balance}", tr("余额", "Balance"));
                    menu.item(
                        PopupMenuItem::new(email.clone())
                            .icon(Icon::new(IconName::User))
                            .disabled(true),
                    )
                    .item(open(
                        balance.into(),
                        Icon::new(Lucide::Wallet),
                        |this, window, cx| this.open_account(false, window, cx),
                    ))
                    .item(open(
                        tr("邀请朋友", "Invite friends").into(),
                        Icon::new(Lucide::Gift),
                        |this, window, cx| this.open_account(false, window, cx),
                    ))
                }
                None if can_sign_in => menu.item(open(
                    tr("登录或注册", "Sign in or sign up").into(),
                    Icon::new(IconName::User),
                    |this, window, cx| this.open_account(false, window, cx),
                )),
                None => menu.item(
                    PopupMenuItem::new(signed_out)
                        .icon(Icon::new(IconName::User))
                        .disabled(true),
                ),
            };
            let menu = menu.separator().item(open(
                tr("设置", "Settings").into(),
                Icon::new(IconName::Settings),
                |this, _, cx| this.show(Page::Settings, cx),
            ));
            match &email {
                Some(_) => menu.item(open(
                    tr("退出登录", "Sign out").into(),
                    Icon::new(Lucide::LogOut),
                    |_, _, cx| {
                        if let Some(account) = account::get(cx) {
                            account.update(cx, |account, cx| account.sign_out(cx));
                        }
                    },
                )),
                None => menu,
            }
        })
    }

    /// 公告和消息，有没读的时候带一个红点。没有账号功能的版本不显示。
    fn render_bell(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let unread = account::get(cx)?.read(cx).unread();
        let label: SharedString = match unread {
            0 => tr("消息", "Messages").into(),
            count => format!("{} ({count})", tr("没读的消息", "Unread messages")).into(),
        };
        let button = Button::new("messages")
            .ghost()
            .small()
            .icon(Lucide::Bell)
            .tooltip(label)
            .selected(self.page == Page::Messages)
            .on_click(cx.listener(|this, _, _, cx| this.open_messages(cx)));
        let dot = div()
            .absolute()
            .top_1()
            .right_1()
            .size_1p5()
            .rounded_full()
            .bg(cx.theme().danger);
        Some(
            div()
                .relative()
                .child(button)
                .children((unread > 0).then_some(dot)),
        )
    }

    pub(super) fn render_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let fresh = self.sessions.iter().all(|s| s.id != self.active);
        // 刚点开、还没说话的 bot 也算在 bot 那一页里。
        let with_bot = fresh
            && self
                .chats
                .get(&self.active)
                .is_some_and(|chat| chat.read(cx).bot_id().is_some());
        let create = Button::new("new-chat")
            .ghost()
            .tooltip(tr("新建", "New"))
            .selected(fresh && !with_bot && self.page == Page::Session)
            .on_click(cx.listener(|this, _, window, cx| this.new_chat(window, cx)));
        let studios = [
            (
                WorkKind::Image,
                "images",
                Lucide::Image,
                tr("图片", "Pictures"),
            ),
            (
                WorkKind::Video,
                "videos",
                Lucide::Video,
                tr("视频", "Videos"),
            ),
        ]
        .map(|(kind, id, icon, label)| {
            let busy = self.works.read(cx).is_running(kind);
            let button = Button::new(id)
                .ghost()
                .tooltip(label)
                .selected(self.page == Page::Studio(kind))
                .on_click(
                    cx.listener(move |this, _, window, cx| this.show_studio(kind, window, cx)),
                );
            if self.sidebar.collapsed {
                // 按钮自带的“加载中”会让它点不动，这里只换图标。
                return match busy {
                    true => button.child(Spinner::new().small()),
                    false => button.icon(icon),
                };
            }
            button.w_full().child(
                entry(Icon::new(icon), label)
                    .children(busy.then(|| div().ml_auto().child(Spinner::new().xsmall()))),
            )
        });
        let research = Button::new("research")
            .ghost()
            .tooltip(tr("科研", "Research"))
            .selected(self.page == Page::Research)
            .on_click(cx.listener(|this, _, _, cx| {
                this.page = Page::Research;
                cx.notify();
            }));
        let bots = Button::new("bots")
            .ghost()
            .tooltip("Bot")
            .selected(self.page == Page::Bots || with_bot && self.page == Page::Session)
            .on_click(cx.listener(|this, _, _, cx| {
                // 已经在这一页时，再点一次回到列表；没保存的编辑留着。
                if this.page == Page::Bots {
                    this.bots_view.update(cx, |view, cx| view.close(cx));
                }
                this.page = Page::Bots;
                cx.notify();
            }));
        let frame = div()
            .flex_none()
            .h_full()
            .p_2()
            .flex()
            .flex_col()
            .gap_2()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().border);
        if self.sidebar.collapsed {
            let waiting = self.sections(cx).waiting.first().cloned();
            return frame
                .w(px(48.))
                .items_center()
                .child(
                    Button::new("expand-sidebar")
                        .ghost()
                        .icon(IconName::PanelLeftOpen)
                        .tooltip(tr("展开侧边栏", "Show the sidebar"))
                        .on_click(cx.listener(|this, _, _, cx| this.set_collapsed(false, cx))),
                )
                .child(create.icon(Lucide::SquarePen))
                .children(self.render_bell(cx))
                .children(studios)
                .child(research.icon(Lucide::FlaskConical))
                .child(bots.icon(Lucide::Bot))
                .children(waiting.map(|id| {
                    Button::new("waiting")
                        .warning()
                        .icon(Lucide::Hand)
                        .tooltip(tr("有任务在等你处理", "A task is waiting for you"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_session(id.clone(), window, cx)
                        }))
                }))
                .child(div().flex_1())
                .children(update::sidebar_button(cx))
                .child(self.render_account(cx))
                .into_any_element();
        }
        let muted = cx.theme().muted_foreground;
        let heading = move |text: &'static str| {
            div()
                .px_3()
                .pt_2()
                .pb_1()
                .text_xs()
                .text_color(muted)
                .child(text)
        };
        let mut list: Vec<AnyElement> = Vec::new();
        if let Some(found) = &self.found {
            let ids: Vec<_> = found.iter().map(|session| session.id.clone()).collect();
            if ids.is_empty() {
                list.push(heading(tr("没有找到", "Nothing found")).into_any_element());
            }
            list.extend(self.render_some(FOUND, &ids, SHOWN_IN_LONG, cx));
        } else {
            let sections = self.sections(cx);
            if !sections.waiting.is_empty() {
                list.push(heading(tr("等你处理", "Waiting for you")).into_any_element());
                list.extend(self.render_sessions(&sections.waiting, cx));
            }
            let open = |key: &str| !self.sidebar.closed.iter().any(|known| known == key);
            if !sections.pinned.is_empty() {
                let title = self.heading(PINNED, tr("置顶", "Pinned"), cx);
                list.push(title.into_any_element());
                if open(PINNED) {
                    list.extend(self.render_sessions(&sections.pinned, cx));
                }
            }
            let this = cx.weak_entity();
            list.push(
                div()
                    .flex()
                    .items_center()
                    .mt_2()
                    .child(
                        self.heading(PROJECTS, tr("项目", "Projects"), cx)
                            .mt_0()
                            .flex_1(),
                    )
                    .child(
                        div().flex().child(self.organize_menu(cx)).child(
                            Button::new("new-project")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Plus)
                                .tooltip(tr("新建项目", "New project"))
                                .on_click(move |_, window, cx| {
                                    Self::ask_new_project(&this, None, window, cx)
                                }),
                        ),
                    )
                    .into_any_element(),
            );
            if open(PROJECTS) {
                if sections.projects.is_empty() {
                    let none = div().px_3().text_sm().text_color(muted);
                    list.push(
                        none.child(tr("还没有项目", "No projects"))
                            .into_any_element(),
                    );
                }
                for (project, ids) in &sections.projects {
                    list.push(self.render_project(project, ids, cx));
                }
            }
            if !sections.recent.is_empty() {
                let title = self.heading(RECENT, tr("最近", "Recent"), cx);
                let rows = open(RECENT)
                    .then(|| self.render_some(RECENT, &sections.recent, SHOWN_IN_RECENT, cx));
                list.push(
                    div()
                        .flex()
                        .flex_col()
                        .rounded_md()
                        .drag_over::<DraggedSession>(|style, _, _, cx| style.bg(cx.theme().accent))
                        .on_drop(cx.listener(|this, dragged: &DraggedSession, _, cx| {
                            this.drop_into(&dragged.id, String::new(), cx)
                        }))
                        .child(title)
                        .children(rows.into_iter().flatten())
                        .into_any_element(),
                );
            }
            if !sections.archived.is_empty() {
                let open = self.sidebar.show_archived;
                let count = sections.archived.len();
                let title = format!("{} ({count})", tr("已归档", "Archived"));
                let archived = section("archived", title.into(), open, cx).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.sidebar.show_archived = !this.sidebar.show_archived;
                        cx.notify();
                    },
                ));
                list.push(archived.into_any_element());
                if open {
                    let rows = self.render_some(ARCHIVED, &sections.archived, SHOWN_IN_LONG, cx);
                    list.extend(rows);
                }
            }
        }
        frame
            .w(px(260.))
            .child(
                div()
                    .pl_3()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().flex_1().font_semibold().child("Nova"))
                    .child(
                        Button::new("toggle-search")
                            .ghost()
                            .small()
                            .icon(IconName::Search)
                            .tooltip(search_label())
                            .selected(self.sidebar.searching)
                            .disabled(self.sessions.is_empty())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.toggle_search(window, cx)),
                            ),
                    )
                    .children(self.render_bell(cx))
                    .child(
                        Button::new("collapse-sidebar")
                            .ghost()
                            .small()
                            .icon(IconName::PanelLeftClose)
                            .tooltip(tr("收起侧边栏", "Hide the sidebar"))
                            .on_click(cx.listener(|this, _, _, cx| this.set_collapsed(true, cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        create
                            .w_full()
                            .child(entry(Icon::new(Lucide::SquarePen), tr("新建", "New"))),
                    )
                    .children(studios)
                    .child(research.w_full().child(entry(
                        Icon::new(Lucide::FlaskConical),
                        tr("科研", "Research"),
                    )))
                    .child(bots.w_full().child(entry(Icon::new(Lucide::Bot), "Bot"))),
            )
            .children(self.sidebar.searching.then(|| {
                Input::new(&self.search)
                    .id("search")
                    .cleanable(true)
                    .aria_label(search_label())
            }))
            .child(
                div()
                    .id("sessions")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(list),
            )
            .children(self.render_selection(cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().flex_1().min_w_0().child(self.render_account(cx)))
                    .children(update::sidebar_button(cx)),
            )
            .into_any_element()
    }
}

/// 能收起的分区标题，占满一行。
fn section(key: &'static str, title: SharedString, open: bool, cx: &App) -> Button {
    Button::new(key)
        .ghost()
        .small()
        .mt_2()
        .w_full()
        .justify_start()
        .text_color(cx.theme().muted_foreground)
        .tooltip(match open {
            true => tr("收起", "Collapse"),
            false => tr("展开", "Expand"),
        })
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap_1()
                .text_xs()
                .font_medium()
                .child(title)
                .child(chevron(open)),
        )
}

/// 朝下是展开，朝右是收起。
fn chevron(open: bool) -> Icon {
    let icon = match open {
        true => IconName::ChevronDown,
        false => IconName::ChevronRight,
    };
    Icon::new(icon).small().flex_none()
}

/// 名字的第一个字。没有登录时是默认头像。
fn avatar(name: Option<&str>, cx: &App) -> Div {
    let theme = cx.theme();
    let circle = div()
        .flex_none()
        .size_6()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center();
    match name.and_then(|name| name.chars().next()) {
        Some(first) => circle
            .bg(theme.primary)
            .text_color(theme.primary_foreground)
            .text_xs()
            .child(first.to_uppercase().to_string()),
        None => circle
            .bg(theme.muted_foreground.opacity(0.2))
            .text_color(theme.muted_foreground)
            .child(Icon::new(IconName::User).xsmall()),
    }
}

/// 靠左的图标和文字。按钮自带的图标和文字只能居中。
fn entry(icon: Icon, label: &'static str) -> Div {
    div()
        .w_full()
        .flex()
        .items_center()
        .gap_2()
        .child(icon.small())
        .child(label)
}

/// 在就去掉，不在就加上。
fn flip(keys: &mut Vec<String>, key: &str) {
    match keys.iter().position(|known| known == key) {
        Some(index) => drop(keys.remove(index)),
        None => keys.push(key.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::elapsed;

    // 界面语言是全局的，别的测试会改它，所以这里不经过翻译。
    #[test]
    fn shortens_times() {
        let hour = 60 * 60;
        for (seconds, count, unit) in [
            (-5, 0, "刚刚"),
            (59, 0, "刚刚"),
            (60, 1, " 分钟"),
            (hour, 1, " 小时"),
            (47 * hour, 1, " 天"),
            (8 * 24 * hour, 1, " 周"),
            (29 * 24 * hour, 4, " 周"),
            (400 * 24 * hour, 1, " 年"),
        ] {
            let (n, (zh, _)) = elapsed(seconds);
            assert_eq!((n, zh), (count, unit));
        }
    }
}
