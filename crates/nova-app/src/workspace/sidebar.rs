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
        menu::{DropdownMenu as _, PopupMenuItem},
        spinner::Spinner,
    },
    prelude::*,
    *,
};
use nova_agents::AgentKind;
use nova_core::tr;
use nova_store::{Place, Project, SessionSummary};

use super::{Page, Workspace, search_label};
use crate::{account, agent::brand_icon, theme::quiet, update};

/// 每个项目先显示这么多条，其余点“显示全部”。
const SHOWN_IN_PROJECT: usize = 5;
pub(super) const COLLAPSED: &str = "sidebar.collapsed";

/// 侧边栏的状态。会话本身在 [`Workspace`] 里。
#[derive(Default)]
pub(super) struct Sidebar {
    pub places: HashMap<String, Place>,
    /// 用户建的或改过名字的项目。
    pub projects: Vec<Project>,
    pub collapsed: bool,
    searching: bool,
    closed_projects: Vec<String>,
    full_projects: Vec<String>,
    show_archived: bool,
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

    /// 会话所在的项目：用户指定的优先，否则是它的工作文件夹。
    pub(super) fn project_of(&self, id: &str) -> Option<String> {
        match self.place(id).project {
            Some(key) => Some(key).filter(|key| !key.is_empty()),
            None => self.agent_records.get(id).map(|record| record.cwd.clone()),
        }
    }

    fn project_name(&self, key: &str) -> String {
        let named = self.sidebar.projects.iter().find(|p| p.key == key);
        named.map_or_else(|| folder_name(key), |project| project.name.clone())
    }

    pub(super) fn sections(&self, cx: &App) -> Sections {
        let mut sections = Sections::default();
        for session in &self.sessions {
            let id = session.id.clone();
            let place = self.place(&id);
            let waiting = self.agents.get(&id);
            if waiting.is_some_and(|agent| agent.read(cx).needs_approval()) {
                sections.waiting.push(id);
            } else if place.archived {
                sections.archived.push(id);
            } else if place.pinned {
                sections.pinned.push(id);
            } else if let Some(key) = self.project_of(&id) {
                match sections.projects.iter_mut().find(|(p, _)| p.key == key) {
                    Some((_, ids)) => ids.push(id),
                    None => {
                        let name = self.project_name(&key);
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
        sections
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
        drop(self.store.set_place(id, place.clone()));
        self.sidebar.places.insert(id.into(), place);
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
            .filter(|session| self.project_of(&session.id).as_deref() == Some(key))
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
    pub(super) fn ask_name(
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
            AgentKind::from_key(&record.agent)
                .map_or_else(|| Icon::new(IconName::Bot), brand_icon)
                .small()
        });
        let agent = self.agents.get(id).map(|agent| agent.read(cx));
        let waiting = agent.is_some_and(|agent| agent.needs_approval());
        let running = agent.is_some_and(|agent| agent.is_running())
            || self
                .chats
                .get(id)
                .is_some_and(|chat| chat.read(cx).is_running());
        let open = id.to_string();
        let row = div()
            .flex()
            .items_center()
            .child(
                Button::new(SharedString::from(format!("session-{id}")))
                    .ghost()
                    .flex_1()
                    .min_w_0()
                    .justify_start()
                    .selected(self.page == Page::Session && id == self.active)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_2()
                            .children(icon)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(SharedString::from(session.title.clone())),
                            )
                            .children((running && !waiting).then(|| Spinner::new().xsmall()))
                            .children(waiting.then(|| {
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(cx.theme().warning)
                                    .child(tr("待批准", "Waiting"))
                            })),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_session(open.clone(), window, cx)
                    })),
            )
            .child(self.session_menu(session, cx));
        Some(row.into_any_element())
    }

    fn session_menu(&self, session: &SessionSummary, cx: &mut Context<Self>) -> impl IntoElement {
        let (this, session) = (cx.weak_entity(), session.clone());
        let place = self.place(&session.id);
        let current = self.project_of(&session.id);
        let projects: Vec<Project> = self
            .sections(cx)
            .projects
            .into_iter()
            .map(|(project, _)| project)
            .collect();
        Button::new(SharedString::from(format!("menu-{}", session.id)))
            .ghost()
            .small()
            .icon(IconName::Ellipsis)
            .tooltip(tr("更多操作", "More"))
            .dropdown_menu(move |menu, window, cx| {
                let id = session.id.clone();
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
                    .separator()
                    .item(
                        PopupMenuItem::new(tr("删除", "Delete"))
                            .icon(Icon::new(Lucide::Trash))
                            .on_click(move |_, window, cx| {
                                Self::open_delete_dialog(&delete, &to_delete, window, cx)
                            }),
                    )
            })
    }

    fn render_sessions(&self, ids: &[String], cx: &mut Context<Self>) -> Vec<AnyElement> {
        ids.iter()
            .filter_map(|id| self.render_session(id, cx))
            .collect()
    }

    fn render_project(
        &self,
        project: &Project,
        ids: &[String],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = project.key.clone();
        let open = !self.sidebar.closed_projects.contains(&key);
        let full = self.sidebar.full_projects.contains(&key) || ids.len() <= SHOWN_IN_PROJECT;
        let shown = if full { ids.len() } else { SHOWN_IN_PROJECT };
        let rows = open.then(|| self.render_sessions(&ids[..shown], cx));
        let id = |name: &str| SharedString::from(format!("{name}-{key}"));
        let (toggle, more, create) = (key.clone(), key.clone(), key.clone());
        let (this, menu_project) = (cx.weak_entity(), project.clone());
        let muted = cx.theme().muted_foreground;
        div()
            .flex()
            .flex_col()
            .child(
                div()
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
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .child(SharedString::from(project.name.clone())),
                                    ),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                flip(&mut this.sidebar.closed_projects, &toggle);
                                cx.notify();
                            })),
                    )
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
                                menu.item(PopupMenuItem::new(tr("重命名", "Rename")).on_click(
                                    move |_, window, cx| {
                                        let (this, key) = (rename.clone(), project.key.clone());
                                        let title = tr("重命名项目", "Rename project");
                                        let name = project.name.clone();
                                        Self::ask_name(title, name, window, cx, move |name, cx| {
                                            let key = key.clone();
                                            let _ = this.update(cx, |this, cx| {
                                                this.save_project(Project { key, name }, cx)
                                            });
                                        })
                                    },
                                ))
                                .item(
                                    PopupMenuItem::new(tr(
                                        "移除项目（保留对话）",
                                        "Remove project, keep chats",
                                    ))
                                    .on_click(
                                        move |_, _, cx| {
                                            let _ = remove.update(cx, |this, cx| {
                                                this.remove_project(&key, cx)
                                            });
                                        },
                                    ),
                                )
                            }),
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
            .children((open && !full).then(|| {
                div().pl_4().child(
                    Button::new(id("project-all"))
                        .ghost()
                        .small()
                        .text_color(muted)
                        .label(format!("{} ({})", tr("显示全部", "Show all"), ids.len()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            flip(&mut this.sidebar.full_projects, &more);
                            cx.notify();
                        })),
                )
            }))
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
        let create = Button::new("new-chat")
            .ghost()
            .tooltip(tr("新建", "New"))
            .selected(fresh && self.page == Page::Session)
            .on_click(cx.listener(|this, _, window, cx| this.new_chat(window, cx)));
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
            list.extend(self.render_sessions(&ids, cx));
        } else {
            let sections = self.sections(cx);
            for (title, ids) in [
                (tr("等你处理", "Waiting for you"), &sections.waiting),
                (tr("置顶", "Pinned"), &sections.pinned),
            ] {
                if !ids.is_empty() {
                    list.push(heading(title).into_any_element());
                    list.extend(self.render_sessions(ids, cx));
                }
            }
            let this = cx.weak_entity();
            list.push(
                div()
                    .flex()
                    .items_end()
                    .child(heading(tr("项目", "Projects")).flex_1())
                    .child(
                        Button::new("new-project")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Plus)
                            .tooltip(tr("新建项目", "New project"))
                            .on_click(move |_, window, cx| {
                                Self::ask_new_project(&this, None, window, cx)
                            }),
                    )
                    .into_any_element(),
            );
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
            if !sections.recent.is_empty() {
                list.push(heading(tr("最近", "Recent")).into_any_element());
                list.extend(self.render_sessions(&sections.recent, cx));
            }
            if !sections.archived.is_empty() {
                let open = self.sidebar.show_archived;
                let label = tr("已归档", "Archived");
                list.push(
                    Button::new("archived")
                        .ghost()
                        .small()
                        .mt_2()
                        .justify_start()
                        .icon(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .label(format!("{label} ({})", sections.archived.len()))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sidebar.show_archived = !this.sidebar.show_archived;
                            cx.notify();
                        }))
                        .into_any_element(),
                );
                if open {
                    list.extend(self.render_sessions(&sections.archived, cx));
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
                create
                    .w_full()
                    .child(entry(Icon::new(Lucide::SquarePen), tr("新建", "New"))),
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
