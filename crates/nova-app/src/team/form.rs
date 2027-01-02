//! 开始之前：选文件夹，决定由主 AI 安排还是自己组队。

use crate::choice::Choice as _;
use std::{collections::HashMap, path::PathBuf};

use gpui_kit::{
    component::{
        ActiveTheme as _, Icon, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
    },
    prelude::*,
    *,
};
use nova_agents::{AgentKind, Setup};
use nova_core::tr;
use nova_team::{Checker, Member, Roster};

use super::TeamView;
use crate::agent::brand_icon;

/// 一起做的最多几个人。
const MAX_MEMBERS: usize = 5;

pub(super) struct Form {
    pub folder: Option<PathBuf>,
    pub recent: Vec<PathBuf>,
    /// 自己组队，否则由主 AI 安排。
    pub own: bool,
    lead: Option<AgentKind>,
    members: Vec<(AgentKind, Entity<InputState>)>,
    checker: Checker,
    /// 每一家能不能用。还没查完的不在里面。
    pub setups: HashMap<AgentKind, Setup>,
}

fn role_hint() -> &'static str {
    tr(
        "负责什么？不写就由主 AI 安排",
        "Responsible for what? Leave empty to let the lead decide",
    )
}

impl Form {
    pub fn new(recent: Vec<PathBuf>) -> Self {
        Self {
            folder: recent.first().cloned(),
            recent,
            own: false,
            lead: None,
            members: Vec::new(),
            checker: Checker::Auto,
            setups: HashMap::new(),
        }
    }

    fn ready(&self) -> Vec<AgentKind> {
        let ready = |kind: &AgentKind| matches!(self.setups.get(kind), Some(Setup::Ready(_)));
        AgentKind::ALL.into_iter().filter(ready).collect()
    }

    pub fn checked(&self) -> bool {
        AgentKind::ALL
            .iter()
            .all(|kind| self.setups.contains_key(kind))
    }

    fn lead(&self) -> Option<AgentKind> {
        self.lead.or(self.ready().first().copied())
    }

    /// 现在的安排。没有能用的工具时为空。
    pub fn roster(&self, cx: &App) -> Option<Roster> {
        let key = |kind: AgentKind| kind.key().to_string();
        let members = self.members.iter().map(|(kind, role)| Member {
            agent: key(*kind),
            role: role.read(cx).value().trim().to_string(),
        });
        let members: Vec<_> = if self.own {
            members.collect()
        } else {
            Vec::new()
        };
        if self.own && members.is_empty() {
            return None;
        }
        Some(Roster {
            lead: key(self.lead()?),
            members,
            available: self.ready().into_iter().map(key).collect(),
            checker: self.checker.clone(),
        })
    }

    /// 自己组队时，先放上每家一个，用户再改。
    pub fn set_own(&mut self, own: bool, window: &mut Window, cx: &mut Context<TeamView>) {
        self.own = own;
        if own && self.members.is_empty() {
            for kind in self.ready() {
                self.add(kind, "", window, cx);
            }
        }
    }

    pub fn language_changed(&self, window: &mut Window, cx: &mut Context<TeamView>) {
        for (_, input) in &self.members {
            input.update(cx, |input, cx| {
                input.set_placeholder(role_hint(), window, cx)
            });
        }
    }

    pub fn add(
        &mut self,
        kind: AgentKind,
        role: &str,
        window: &mut Window,
        cx: &mut Context<TeamView>,
    ) {
        let role = role.to_string();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(role)
                .placeholder(role_hint())
        });
        self.members.push((kind, input));
    }

    /// 选一家的按钮。还没下载好的列出来但不能选。
    fn kind_picker(
        &self,
        id: impl Into<ElementId>,
        current: AgentKind,
        choose: impl Fn(&mut TeamView, AgentKind) + Clone + 'static,
        cx: &mut Context<TeamView>,
    ) -> AnyElement {
        let (this, ready) = (cx.weak_entity(), self.ready());
        Button::new(id)
            .small()
            .icon(brand_icon(current))
            .label(current.label())
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                AgentKind::ALL.into_iter().fold(menu, |menu, kind| {
                    let usable = ready.contains(&kind);
                    let label = match usable {
                        true => kind.label().to_string(),
                        false => format!("{}{}", kind.label(), tr("（还没下载）", " (not set up)")),
                    };
                    let (this, choose) = (this.clone(), choose.clone());
                    menu.item(
                        PopupMenuItem::new(label)
                            .icon(brand_icon(kind))
                            .checked(kind == current)
                            .disabled(!usable)
                            .on_click(move |_, _, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    choose(this, kind);
                                    cx.notify();
                                });
                            }),
                    )
                })
            })
            .into_any_element()
    }

    fn checker_picker(&self, cx: &mut Context<TeamView>) -> AnyElement {
        let (this, current) = (cx.weak_entity(), self.checker.clone());
        let name = |checker: &Checker| match checker {
            Checker::Auto => tr("自动，尽量选另一家", "Automatic, another maker if possible"),
            Checker::Nobody => tr("不检查", "No check"),
            Checker::Agent(agent) => AgentKind::from_key(agent).map_or("?", AgentKind::label),
        };
        let agents = self.ready();
        let agents = agents.iter().map(|kind| Checker::Agent(kind.key().into()));
        let all: Vec<_> = [Checker::Auto]
            .into_iter()
            .chain(agents)
            .chain([Checker::Nobody])
            .collect();
        Button::new("team-checker")
            .small()
            .label(name(&current))
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                all.iter().fold(menu, |menu, checker| {
                    let (this, checker) = (this.clone(), checker.clone());
                    menu.item(
                        PopupMenuItem::new(name(&checker))
                            .checked(checker == current)
                            .on_click(move |_, _, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    this.form.checker = checker.clone();
                                    cx.notify();
                                });
                            }),
                    )
                })
            })
            .into_any_element()
    }

    pub fn render(&self, cx: &mut Context<TeamView>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let heading = move |text: &'static str| div().text_sm().text_color(muted).child(text);
        let line = || div().flex().flex_wrap().items_center().gap_2();
        let recent = self
            .recent
            .iter()
            .filter(|path| self.folder.as_ref() != Some(*path))
            .take(4)
            .enumerate()
            .map(|(index, path)| {
                let target = path.clone();
                Button::new(("team-recent", index))
                    .ghost()
                    .small()
                    .icon(IconName::Folder)
                    .label(path.to_string_lossy().into_owned())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.form.folder = Some(target.clone());
                        cx.notify();
                    }))
            })
            .collect::<Vec<_>>();
        let folder = line()
            .children(
                self.folder
                    .as_ref()
                    .map(|path| SharedString::from(path.to_string_lossy().into_owned())),
            )
            .child(
                Button::new("team-folder")
                    .icon(IconName::FolderOpen)
                    .label(match self.folder {
                        Some(_) => tr("更换", "Change"),
                        None => tr("选择文件夹", "Choose a folder"),
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.pick_folder(cx))),
            );
        let mode = |id: &'static str, label, own| {
            Button::new(id)
                .small()
                .label(label)
                .picked(self.own == own, cx)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.form.set_own(own, window, cx);
                    cx.notify();
                }))
        };
        let modes = line()
            .child(mode("team-auto", tr("自动安排", "Automatic"), false))
            .child(mode("team-own", tr("自己组队", "Pick my own team"), true));
        let mut people: Vec<AnyElement> = Vec::new();
        if self.own {
            for (index, (kind, role)) in self.members.iter().enumerate() {
                let choose = move |this: &mut TeamView, kind| this.form.members[index].0 = kind;
                people.push(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(self.kind_picker(("team-member", index), *kind, choose, cx))
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(role)
                                    .id(("team-role", index))
                                    .aria_label(tr("负责什么", "Responsibility")),
                            ),
                        )
                        .child(
                            Button::new(("team-remove", index))
                                .ghost()
                                .small()
                                .icon(IconName::Close)
                                .tooltip(tr("去掉", "Remove"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.form.members.remove(index);
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                );
            }
            if let Some(kind) = self.lead().filter(|_| self.members.len() < MAX_MEMBERS) {
                people.push(
                    div()
                        .flex()
                        .child(
                            Button::new("team-add")
                                .ghost()
                                .small()
                                .icon(IconName::Plus)
                                .label(tr("再加一个", "Add another"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.form.add(kind, "", window, cx);
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                );
            }
        }
        // 每个人的活都写好了，就用不到主 AI。
        let named =
            |(_, role): &(AgentKind, Entity<InputState>)| !role.read(cx).value().trim().is_empty();
        let needs_lead = !self.own || self.members.is_empty() || !self.members.iter().all(named);
        let lead = self.lead().filter(|_| needs_lead).map(|kind| {
            line()
                .child(heading(tr("主 AI，负责分活", "Lead, splits the work")))
                .child(self.kind_picker(
                    "team-lead",
                    kind,
                    |this, kind| this.form.lead = Some(kind),
                    cx,
                ))
        });
        let checker = line()
            .child(heading(tr("做完由谁检查", "Who checks the result")))
            .child(self.checker_picker(cx));
        let ready = self.ready();
        let state = match ready.as_slice() {
            _ if !self.checked() => Some(tr("正在看哪些 AI 可以用…", "Checking which AIs are ready…").to_string()),
            [] => Some(tr(
                "还没有可以用的 AI。先在下面选 Claude Code 或 Codex，按提示下载并登录一次，再回来。",
                "No AI is ready yet. Choose Claude Code or Codex below, follow the steps to download and sign in once, then come back.",
            ).into()),
            [only] => Some(format!(
                "{}{}{}",
                tr("现在只有 ", "Only "),
                only.label(),
                tr(" 可以用，干活和检查都会是它。再准备好一家，检查会更可靠。", " is ready, so it will do and check the work. Setting up another one makes the check more reliable."),
            )),
            _ => None,
        };
        div()
            .id("team-start")
            .size_full()
            .overflow_y_scroll()
            .child(
                div()
                    .w_full()
                    .max_w(px(760.))
                    .mx_auto()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        line()
                            .text_lg()
                            .child(Icon::new(gpui_kit::assets::IconName::Users))
                            .child(tr("几个 AI 分工，一起做一件事", "Several AIs share one task")),
                    )
                    .child(heading(tr("工作文件夹", "Working folder")))
                    .child(folder)
                    .when(!recent.is_empty(), |this| {
                        this.child(div().flex().flex_col().items_start().children(recent))
                    })
                    .child(heading(tr("谁来做", "Who does it")))
                    .child(modes)
                    .children(people)
                    .children(lead)
                    .child(checker)
                    .children(state.map(|text| div().text_sm().child(text)))
                    .child(heading(tr(
                        "每个 AI 在自己的副本里改，互不影响。你的文件夹要等你看过结果、点了同意才会改，改了也能撤回。它们改副本不用问你，运行命令前还是会问。几个 AI 一起做，用的额度也更多。",
                        "Each AI edits its own copy, so they never get in each other's way. Your folder changes only after you review the result and agree, and you can take it back. They edit their copies without asking but still ask before running commands. Several AIs also use more of your quota.",
                    ))),
            )
            .into_any_element()
    }
}
