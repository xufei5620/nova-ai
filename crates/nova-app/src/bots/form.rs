//! 编辑一个 bot：名字、帮什么忙、怎么做，以及它能用什么。

use crate::choice::Choice as _;
use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
        menu::{DropdownMenu as _, PopupMenuItem},
        spinner::Spinner,
    },
    prelude::*,
    *,
};
use nova_bots::{Ability, Bot, Friends, ModelChoice, new_lines};
use nova_core::tr;

use super::Bots;
use crate::model::{Provider, SharedModels};

pub enum FormEvent {
    Cancel,
    /// 存好了，第二项表示马上开始用。
    Saved(String, bool),
}

impl EventEmitter<FormEvent> for BotForm {}

pub struct BotForm {
    bots: Entity<Bots>,
    models: SharedModels,
    /// 没放进输入框的部分：编号、能力、传话、模型。
    bot: Bot,
    title: SharedString,
    name: Entity<InputState>,
    purpose: Entity<InputState>,
    instructions: Entity<TextareaState>,
    starters: Entity<TextareaState>,
    sources: Entity<TextareaState>,
    /// 正在让 AI 整理做法。丢弃即取消。
    drafting: Option<Task<()>>,
    note: Option<SharedString>,
    /// AI 刚填好的，请用户看一眼。第二项是改动的几条，新建时是空的。
    filled: Option<(&'static str, Vec<String>)>,
    /// 展开了不常用的设置。
    more: bool,
    edited: bool,
    _subscriptions: Vec<Subscription>,
}

/// 各个输入框里的提示，按名字、用处、做法、开场白、网址的顺序。
fn hints() -> [&'static str; 5] {
    [
        tr("例如：周报助手", "For example: Weekly report"),
        tr(
            "一句话说清能帮什么忙",
            "What it helps with, in one sentence",
        ),
        tr(
            "像教新同事一样写：先做什么、再做什么、写成什么样、不要什么",
            "Write it as if teaching a new colleague: what to do first, what next, how it should look, what to avoid",
        ),
        tr(
            "每行一句，打开时可以直接点",
            "One per line. You can click them when you open the bot",
        ),
        tr(
            "每行一个网址，例如常看的网站或订阅源（RSS）",
            "One address per line, such as a site or feed (RSS) you follow",
        ),
    ]
}

impl BotForm {
    pub fn language_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let [name, purpose, instructions, starters, sources] = hints();
        for (input, hint) in [(&self.name, name), (&self.purpose, purpose)] {
            input.update(cx, |input, cx| input.set_placeholder(hint, window, cx));
        }
        for (input, hint) in [
            (&self.instructions, instructions),
            (&self.starters, starters),
            (&self.sources, sources),
        ] {
            input.update(cx, |input, cx| input.set_placeholder(hint, window, cx));
        }
        if self.bot.id.is_empty() {
            self.title = tr("新的 bot", "New bot").into();
        }
        cx.notify();
    }

    pub fn new(
        bot: Bot,
        bots: Entity<Bots>,
        models: SharedModels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let hints = hints();
        let mut line = |value: &str, hint: &'static str| {
            let value = value.to_string();
            cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(value)
                    .placeholder(hint)
            })
        };
        let name = line(&bot.name, hints[0]);
        let purpose = line(&bot.purpose, hints[1]);
        let mut area = |value: String, rows, hint: &'static str| {
            cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(rows, 20)
                    .default_value(value)
                    .placeholder(hint)
            })
        };
        let instructions = area(bot.instructions.clone(), 6, hints[2]);
        let starters = area(bot.starters.join("\n"), 2, hints[3]);
        let sources = area(bot.sources.join("\n"), 2, hints[4]);
        let title = if bot.id.is_empty() {
            tr("新的 bot", "New bot").into()
        } else {
            bot.name.clone().into()
        };
        let more = has_more(&bot);
        let mut subscriptions = Vec::new();
        for input in [&name, &purpose] {
            subscriptions.push(cx.subscribe(input, |this, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.edited = true;
                    cx.notify();
                }
            }));
        }
        for input in [&instructions, &starters, &sources] {
            subscriptions.push(cx.subscribe(input, |this, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.edited = true;
                    cx.notify();
                }
            }));
        }
        Self {
            bots,
            models,
            bot,
            title,
            name,
            purpose,
            instructions,
            starters,
            sources,
            drafting: None,
            note: None,
            filled: None,
            more,
            edited: false,
            _subscriptions: subscriptions,
        }
    }

    /// 关掉会丢东西。
    pub fn is_edited(&self) -> bool {
        self.edited || self.drafting.is_some()
    }

    /// 等 AI 把做法整理出来再填进去。
    pub fn wait_for(
        &mut self,
        draft: impl Future<Output = Result<nova_bots::Draft, String>> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drafting = Some(cx.spawn_in(window, async move |this, cx| {
            let result = draft.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.drafting = None;
                match result {
                    Ok(draft) => this.fill(draft.into_bot(), window, cx),
                    Err(reason) => this.note = Some(reason.into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn fill(&mut self, new: Bot, window: &mut Window, cx: &mut Context<Self>) {
        if !self.bot.instructions.is_empty() {
            return self.improve(new, window, cx);
        }
        for (input, text) in [(&self.name, &new.name), (&self.purpose, &new.purpose)] {
            input.update(cx, |input, cx| input.set_value(text.clone(), window, cx));
        }
        let areas = [
            (&self.instructions, new.instructions.clone()),
            (&self.starters, new.starters.join("\n")),
        ];
        for (input, text) in areas {
            input.update(cx, |input, cx| input.set_value(text, window, cx));
        }
        self.bot.abilities = new.abilities;
        self.more |= has_more(&self.bot);
        self.filled = Some((
            tr(
                "做法整理好了。看一眼，不对的地方直接改，保存后每次都照着做。",
                "The steps are ready. Look them over and change anything that is off; they will be followed every time.",
            ),
            Vec::new(),
        ));
        self.edited = true;
    }

    /// 只改做法，名字和别的设置不动。
    fn improve(&mut self, new: Bot, window: &mut Window, cx: &mut Context<Self>) {
        let changed = new_lines(&self.bot.instructions, &new.instructions);
        // 有的改法只是删掉一条，没有新的行。
        if new.instructions.trim() == self.bot.instructions.trim() {
            let text = tr(
                "这次没有发现以后也用得上的要求，做法没有变。",
                "Nothing you asked for this time seems to apply next time, so the steps are unchanged.",
            );
            self.filled = Some((text, Vec::new()));
            return;
        }
        self.instructions.update(cx, |input, cx| {
            input.set_value(new.instructions, window, cx)
        });
        let text = match changed.is_empty() {
            true => tr(
                "已经按你这次的要求改了“怎么做”，看一眼再保存。",
                "“How it works” now includes what you asked for. Look it over before saving.",
            ),
            false => tr(
                "已经按你这次的要求改了“怎么做”，看一眼再保存。改动的是：",
                "“How it works” now includes what you asked for. Look it over before saving. What changed:",
            ),
        };
        self.filled = Some((text, changed));
        self.edited = true;
    }

    /// 现在填的内容。
    fn bot(&self, cx: &App) -> Bot {
        let lines = |input: &Entity<TextareaState>| {
            let text = input.read(cx).value();
            text.lines().map(str::to_string).collect()
        };
        let bot = Bot {
            name: self.name.read(cx).value().to_string(),
            purpose: self.purpose.read(cx).value().to_string(),
            instructions: self.instructions.read(cx).value().to_string(),
            starters: lines(&self.starters),
            sources: lines(&self.sources),
            ..self.bot.clone()
        };
        bot.tidy()
    }

    fn save(&mut self, start: bool, cx: &mut Context<Self>) {
        let bot = self.bot(cx);
        if bot.name.is_empty() || bot.instructions.is_empty() || self.drafting.is_some() {
            return;
        }
        self.edited = false;
        let id = self.bots.update(cx, |bots, cx| bots.save(bot, cx));
        cx.emit(FormEvent::Saved(id, start));
    }

    fn change(&mut self, change: impl FnOnce(&mut Bot), cx: &mut Context<Self>) {
        change(&mut self.bot);
        self.edited = true;
        cx.notify();
    }

    /// 选模型的按钮。`follow` 是没有指定时用的那个，`set` 把选好的写进 bot。
    fn render_model(
        &self,
        id: &'static str,
        follow: &'static str,
        current: Option<ModelChoice>,
        set_choice: fn(&mut Bot, Option<ModelChoice>),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        let label = current
            .as_ref()
            .map_or(follow.into(), |choice| choice.model.clone());
        let models = self.models.borrow();
        let choices: Vec<(Provider, Vec<String>)> = models
            .ready
            .iter()
            .map(|(provider, config)| {
                let listed = models.available.get(provider);
                let mut names = listed.map(|list| list.chat.clone()).unwrap_or_default();
                if !names.iter().any(|name| name == config.model()) {
                    names.insert(0, config.model().into());
                }
                (*provider, names)
            })
            .collect();
        Button::new(id)
            .small()
            .label(label)
            .dropdown_caret(true)
            .dropdown_menu(move |menu, window, cx| {
                let set = |choice: Option<ModelChoice>| {
                    let this = this.clone();
                    move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        let choice = choice.clone();
                        let _ = this.update(cx, |this, cx| {
                            this.change(|bot| set_choice(bot, choice), cx)
                        });
                    }
                };
                let mut menu = menu.item(
                    PopupMenuItem::new(follow)
                        .checked(current.is_none())
                        .on_click(set(None)),
                );
                for (provider, names) in &choices {
                    let items: Vec<_> = names
                        .iter()
                        .map(|name| {
                            let choice = ModelChoice {
                                provider: provider.key().into(),
                                model: name.clone(),
                            };
                            let checked = current.as_ref() == Some(&choice);
                            (name.clone(), checked, std::rc::Rc::new(set(Some(choice))))
                        })
                        .collect();
                    menu = menu.submenu_with_icon(
                        Some(provider.icon()),
                        provider.label(),
                        window,
                        cx,
                        move |menu, _, _| {
                            let menu = menu.scrollable(true).max_h(px(360.));
                            items.iter().fold(menu, |menu, (name, checked, set)| {
                                let set = set.clone();
                                menu.item(
                                    PopupMenuItem::new(name.clone())
                                        .checked(*checked)
                                        .on_click(move |event, window, cx| set(event, window, cx)),
                                )
                            })
                        },
                    );
                }
                menu
            })
    }

    fn render_friends(&self, cx: &mut Context<Self>) -> Div {
        let others: Vec<_> = self.bots.read(cx).all();
        let others: Vec<_> = others
            .into_iter()
            .filter(|bot| bot.id != self.bot.id)
            .collect();
        let ids: Vec<String> = others.iter().map(|bot| bot.id.clone()).collect();
        let mode = |id: &'static str, label, selected: bool, friends: Friends| {
            Button::new(id)
                .small()
                .label(label)
                .picked(selected, cx)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let friends = friends.clone();
                    this.change(|bot| bot.friends = friends, cx)
                }))
        };
        let friends = &self.bot.friends;
        let chosen = match friends {
            Friends::Some(ids) => ids.clone(),
            _ => Vec::new(),
        };
        let modes = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(mode(
                "friends-nobody",
                tr("自己做", "Works alone"),
                *friends == Friends::Nobody,
                Friends::Nobody,
            ))
            .child(mode(
                "friends-everyone",
                tr("可以找任何 bot", "May ask any bot"),
                *friends == Friends::Everyone,
                Friends::Everyone,
            ))
            .child(mode(
                "friends-some",
                tr("只找选中的", "Only the ones I pick"),
                matches!(friends, Friends::Some(_)),
                Friends::Some(chosen.clone()),
            ));
        let picks = matches!(friends, Friends::Some(_)).then(|| {
            let picks = others.iter().enumerate().map(|(index, other)| {
                let (id, known) = (other.id.clone(), ids.clone());
                Checkbox::new(("friend", index))
                    .label(other.name.clone())
                    .checked(chosen.contains(&other.id))
                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                        let (id, checked) = (id.clone(), *checked);
                        let known = known.clone();
                        this.change(
                            move |bot| {
                                if let Friends::Some(ids) = &mut bot.friends {
                                    // 顺便清掉已经删除的。
                                    ids.retain(|old| *old != id && known.contains(old));
                                    if checked {
                                        ids.push(id);
                                    }
                                }
                            },
                            cx,
                        )
                    }))
            });
            div().flex().flex_wrap().gap_3().children(picks)
        });
        div().flex().flex_col().gap_2().child(modes).children(picks)
    }
}

/// 有没有动过不常用的设置。
fn has_more(bot: &Bot) -> bool {
    !bot.abilities.is_empty() || bot.friends != Friends::Nobody || bot.model.is_some() || bot.check
}

impl Render for BotForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let drafting = self.drafting.is_some();
        let field = |label: &'static str, hint: &'static str, input: AnyElement| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(label)
                .when(!hint.is_empty(), |this| {
                    this.child(div().text_sm().text_color(muted).child(hint))
                })
                .child(input)
        };
        let filled = !self.name.read(cx).value().trim().is_empty()
            && !self.instructions.read(cx).value().trim().is_empty();
        let ready = filled && !drafting;
        let abilities: Vec<_> = Ability::ALL
            .into_iter()
            .enumerate()
            .map(|(index, ability)| {
                Checkbox::new(("ability", index))
                    .label(ability.label())
                    .checked(self.bot.can(ability))
                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                        let checked = *checked;
                        this.change(
                            |bot| {
                                bot.abilities.retain(|known| *known != ability);
                                if checked {
                                    bot.abilities.push(ability);
                                }
                            },
                            cx,
                        )
                    }))
            })
            .collect();
        let status = if drafting {
            Some(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(Spinner::new().small())
                    .child(tr(
                        "正在把这次的做法整理出来，几秒钟就好…",
                        "Writing down how this was done. It takes a few seconds…",
                    )),
            )
        } else {
            let filled = self.filled.as_ref().map(|(text, lines)| {
                let lines = lines
                    .iter()
                    .map(|line| div().pl_3().child(SharedString::from(format!("• {line}"))));
                div()
                    .p_3()
                    .rounded_lg()
                    .bg(cx.theme().secondary)
                    .text_sm()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(*text)
                    .children(lines)
            });
            let note = self.note.clone();
            note.map(|note| div().text_color(cx.theme().warning).child(note))
                .or(filled)
        };
        let more = self.more.then(|| {
            div().flex().flex_col().gap_4()
            .child(field(
                tr("除了聊天，还能做什么", "What else it can do"),
                "",
                div()
                    .flex()
                    .flex_wrap()
                    .gap_4()
                    .children(abilities)
                    .into_any_element(),
            ))
            .when(self.bot.can(Ability::Web), |this| {
                this.child(field(
                    tr("先看这些网站", "Sites to read first"),
                    "",
                    Textarea::new(&self.sources)
                        .aria_label(tr("先看这些网站", "Sites to read first"))
                        .into_any_element(),
                ))
            })
            .child(field(
                tr("能不能找别的 bot 帮忙", "May it ask other bots for help?"),
                tr(
                    "传话的内容会显示在回复里。",
                    "What they say to each other is shown in the reply.",
                ),
                self.render_friends(cx).into_any_element(),
            ))
            .child(field(
                tr("用哪个模型", "Model"),
                "",
                div()
                    .flex()
                    .child(self.render_model(
                        "bot-model",
                        tr("跟着聊天用的模型", "Same as the chat"),
                        self.bot.model.clone(),
                        |bot, choice| bot.model = choice,
                        cx,
                    ))
                    .into_any_element(),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        Checkbox::new("bot-check")
                            .label(tr("写完再独立查一遍", "Check every answer independently"))
                            .checked(self.bot.check)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                let checked = *checked;
                                this.change(|bot| bot.check = checked, cx)
                            })),
                    )
                    .child(div().text_sm().text_color(muted).child(tr(
                        "另外请一个 AI 只对照材料重新核对，把有问题的地方列出来。会多等一会儿，也多用一份额度。",
                        "A second AI checks the answer against the material and lists what is wrong. It takes longer and uses more of your quota.",
                    )))
                    .when(self.bot.check, |this| {
                        this.child(
                            div()
                                .pt_1()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(tr("由谁来查", "Checked by"))
                                .child(self.render_model(
                                    "bot-checker",
                                    tr("和回答用同一个", "Same model as the answer"),
                                    self.bot.checker.clone(),
                                    |bot, choice| bot.checker = choice,
                                    cx,
                                )),
                        )
                    }),
            )
        });
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div().flex().child(
                    Button::new("bot-back")
                        .ghost()
                        .small()
                        .icon(IconName::ArrowLeft)
                        .label("Bot")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(FormEvent::Cancel))),
                ),
            )
            .child(div().text_xl().child(self.title.clone()))
            .children(status)
            .child(field(
                tr("名字", "Name"),
                "",
                Input::new(&self.name)
                    .id("bot-name")
                    .aria_label(tr("名字", "Name"))
                    .disabled(drafting)
                    .into_any_element(),
            ))
            .child(field(
                tr("帮什么忙", "What it helps with"),
                "",
                Input::new(&self.purpose)
                    .id("bot-purpose")
                    .aria_label(tr("帮什么忙", "What it helps with"))
                    .disabled(drafting)
                    .into_any_element(),
            ))
            .child(field(
                tr("怎么做", "How it works"),
                "",
                Textarea::new(&self.instructions)
                    .aria_label(tr("怎么做", "How it works"))
                    .disabled(drafting)
                    .into_any_element(),
            ))
            .child(field(
                tr("开始时的例子", "Examples to start with"),
                "",
                Textarea::new(&self.starters)
                    .aria_label(tr("开始时的例子", "Examples to start with"))
                    .disabled(drafting)
                    .into_any_element(),
            ))
            .child(
                div().flex().child(
                    Button::new("bot-more")
                        .ghost()
                        .small()
                        .icon(match self.more {
                            true => IconName::ChevronDown,
                            false => IconName::ChevronRight,
                        })
                        .label(tr(
                            "更多设置：上网、邮箱、找别的 bot、模型、检查",
                            "More: web, mail, other bots, model, checking",
                        ))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.more = !this.more;
                            cx.notify();
                        })),
                ),
            )
            .children(more)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("bot-save-start")
                            .primary()
                            .label(tr("保存并开始用", "Save and start"))
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _, _, cx| this.save(true, cx))),
                    )
                    .child(
                        Button::new("bot-save")
                            .label(tr("保存", "Save"))
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _, _, cx| this.save(false, cx))),
                    )
                    .child(
                        Button::new("bot-cancel")
                            .ghost()
                            .label(tr("取消", "Cancel"))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(FormEvent::Cancel))),
                    ),
            )
    }
}
