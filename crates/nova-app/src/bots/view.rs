//! “Bot”页面：全部 bot、编辑，以及导入别人分享的。

use std::{path::PathBuf, rc::Rc};

use gpui_kit::{
    assets::IconName as Lucide,
    component::{
        ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    },
    prelude::*,
    *,
};
use nova_bots::{Ability, Bot, Friends, NOVA, Pack, export, import};
use nova_core::{Backend, Message, tr};

use super::{
    Bots, avatar, draft,
    form::{BotForm, FormEvent},
    mail::{MailEvent, MailForm},
};
use crate::model::SharedModels;

pub enum BotsEvent {
    /// 和这个 bot 开一个新对话。
    Start(String),
}

impl EventEmitter<BotsEvent> for BotsView {}

enum Screen {
    Home,
    Edit(Entity<BotForm>),
    Mail(Entity<MailForm>),
    /// 别人分享的，用户看过再决定要不要。
    Import(Box<Pack>),
}

pub struct BotsView {
    bots: Entity<Bots>,
    models: SharedModels,
    backend: Rc<dyn Backend>,
    screen: Screen,
    /// 分享或导入的结果。
    note: Option<(SharedString, bool)>,
    /// 刚分享出去的文件，方便用户去发给别人。
    shared: Option<PathBuf>,
}

impl BotsView {
    pub fn language_changed(&self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.screen {
            Screen::Edit(form) => form.update(cx, |form, cx| form.language_changed(window, cx)),
            Screen::Mail(form) => form.update(cx, |form, cx| form.language_changed(window, cx)),
            _ => {}
        }
        cx.notify();
    }

    pub fn new(
        bots: Entity<Bots>,
        models: SharedModels,
        backend: Rc<dyn Backend>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&bots, |_, _, cx| cx.notify()).detach();
        Self {
            bots,
            models,
            backend,
            screen: Screen::Home,
            note: None,
            shared: None,
        }
    }

    /// 正在编辑、还没保存。
    pub fn has_unsaved(&self, cx: &App) -> bool {
        match &self.screen {
            Screen::Edit(form) => form.read(cx).is_edited(),
            _ => false,
        }
    }

    /// 回到列表。有没保存的编辑时不动。
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if !self.has_unsaved(cx) {
            self.note = None;
            self.home(cx);
        }
    }

    /// 离开过这一页，上次的提示就过时了。
    pub fn forget_note(&mut self) {
        self.note = None;
    }

    fn home(&mut self, cx: &mut Context<Self>) {
        self.screen = Screen::Home;
        cx.notify();
    }

    /// 编辑页。`bot` 没有编号时是新建。
    pub fn edit(&mut self, bot: Bot, window: &mut Window, cx: &mut Context<Self>) {
        let (bots, models) = (self.bots.clone(), self.models.clone());
        let form = cx.new(|cx| BotForm::new(bot, bots, models, window, cx));
        cx.subscribe(&form, |this, _, event, cx| match event {
            FormEvent::Cancel => this.home(cx),
            FormEvent::Saved(id, start) => {
                this.home(cx);
                if *start {
                    cx.emit(BotsEvent::Start(id.clone()));
                }
            }
        })
        .detach();
        self.note = None;
        self.screen = Screen::Edit(form);
        cx.notify();
    }

    /// 把一段对话存成 bot：先让 AI 整理，用户看过再存。
    pub fn save_chat(
        &mut self,
        history: Vec<Message>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.draft(None, history, window, cx);
    }

    /// 把用户这次提的要求补进 bot 的做法，同样看过再存。
    pub fn improve(
        &mut self,
        bot: Bot,
        history: Vec<Message>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.draft(Some(bot), history, window, cx);
    }

    fn draft(
        &mut self,
        bot: Option<Bot>,
        history: Vec<Message>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit(bot.clone().unwrap_or_default(), window, cx);
        if let Screen::Edit(form) = &self.screen {
            let draft = draft(self.backend.clone(), history, bot);
            form.clone()
                .update(cx, |form, cx| form.wait_for(draft, window, cx));
        }
    }

    /// 连接和断开邮箱。
    pub fn show_mail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let bots = self.bots.clone();
        let form = cx.new(|cx| MailForm::new(bots, window, cx));
        cx.subscribe(&form, |this, _, event, cx| match event {
            MailEvent::Close => this.home(cx),
        })
        .detach();
        self.note = None;
        self.screen = Screen::Mail(form);
        cx.notify();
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
                let _ = this.update(cx, |this, cx| this.open(path, cx));
            }
        })
        .detach();
    }

    /// 读一个分享的文件。
    pub fn open(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let read = cx.background_spawn(async move {
            // 说明书都很小，选错了大文件就不读。
            let size = std::fs::metadata(&path).map_err(|e| e.to_string())?.len();
            if size > 20 * 1024 * 1024 {
                return Err(nova_bots::ImportError::TooLarge.to_string());
            }
            let data = std::fs::read(&path).map_err(|e| e.to_string())?;
            import(&data).map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(pack) => {
                        this.note = None;
                        this.screen = Screen::Import(Box::new(pack));
                    }
                    Err(error) => this.note = Some((error.into(), true)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 用户同意后存下来。编号换成新的，互相传话的关系跟着换。
    fn accept(&mut self, pack: Pack, cx: &mut Context<Self>) {
        let ids: Vec<(String, String)> = pack
            .bots
            .iter()
            .map(|bot| (bot.id.clone(), uuid::Uuid::new_v4().to_string()))
            .collect();
        let new = |old: &String| {
            let found = ids.iter().find(|(known, _)| known == old);
            found.map(|(_, new)| new.clone())
        };
        let names: Vec<_> = pack.bots.iter().map(|bot| bot.name.clone()).collect();
        for bot in pack.bots {
            let friends = match &bot.friends {
                Friends::Some(ids) => Friends::Some(ids.iter().filter_map(new).collect()),
                other => other.clone(),
            };
            let bot = Bot {
                id: new(&bot.id).unwrap_or_default(),
                friends,
                ..bot
            };
            self.bots.update(cx, |bots, cx| bots.save(bot, cx));
        }
        let done = tr("已经加好：{names}", "Added: {names}");
        let done = done.replace("{names}", &names.join(tr("、", ", ")));
        self.note = Some((done.into(), false));
        self.home(cx);
    }

    /// 存成一个文件，发给别人就能用。它会去找的自建 bot 一起带上，自带的对方本来就有。
    fn share(&mut self, bot: &Bot, cx: &mut Context<Self>) {
        let mut pack = vec![bot.clone()];
        if let Friends::Some(ids) = &bot.friends {
            let friends = ids.iter().filter_map(|id| self.bots.read(cx).get(id));
            pack.extend(friends.filter(|friend| !Bots::is_built_in(&friend.id)));
        }
        let folder = dirs::document_dir().or_else(dirs::home_dir);
        let name: String = bot
            .name
            .chars()
            .map(|c| if r#"\/:*?"<>|"#.contains(c) { '-' } else { c })
            .collect();
        let name = format!("{name}.skill");
        let picked = cx.prompt_for_new_path(&folder.unwrap_or_default(), Some(&name));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = picked.await else {
                return;
            };
            let path = crate::save_path::with_extension(path, "skill");
            let target = path.clone();
            let write = cx.background_spawn(async move { std::fs::write(target, export(&pack)) });
            let result = write.await;
            let _ = this.update(cx, |this, cx| {
                this.shared = result.is_ok().then(|| path.clone());
                this.note = Some(match result {
                    Ok(()) => (
                        tr(
                            "已保存到 {path}。把这个文件发给别人，对方在这一页点“导入”就能用。里面只有说明书，没有你的聊天、邮箱和密钥。",
                            "Saved to {path}. Send this file to someone; they can add it with Import on this page. It holds only the instructions, not your chats, mail or keys.",
                        )
                        .replace("{path}", &path.display().to_string())
                        .into(),
                        false,
                    ),
                    Err(error) => (
                        format!("{}: {error}", tr("没有保存成功", "Could not save")).into(),
                        true,
                    ),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn ask_delete(this: &WeakEntity<Self>, bot: &Bot, window: &mut Window, cx: &mut App) {
        let (this, bot) = (this.clone(), bot.clone());
        let built_in = Bots::is_built_in(&bot.id);
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (this, id) = (this.clone(), bot.id.clone());
            let (title, text, ok) = if built_in {
                (
                    tr("恢复原样？", "Restore the original?"),
                    tr("你对它的改动会丢掉。", "Your changes to it will be lost."),
                    tr("恢复", "Restore"),
                )
            } else {
                (
                    tr("删除这个 bot？", "Delete this bot?"),
                    tr(
                        "和它聊过的对话会留着。删除后无法恢复，想留一份可以先分享成文件。",
                        "Your chats with it are kept. This cannot be undone; to keep a copy, share it as a file first.",
                    ),
                    tr("删除", "Delete"),
                )
            };
            alert
                .title(format!("{title} “{}”", bot.name))
                .description(text)
                .show_cancel(true)
                .cancel_text(tr("取消", "Cancel"))
                .ok_text(ok)
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.bots.update(cx, |bots, cx| bots.delete(&id, cx));
                    });
                    true
                })
        });
    }

    fn menu(
        &self,
        bot: &Bot,
        cx: &mut Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let (this, bot) = (cx.weak_entity(), bot.clone());
        let built_in = Bots::is_built_in(&bot.id);
        let changed = self.bots.read(cx).is_changed(&bot.id);
        move |menu, _, _| {
            let item = |label, icon| PopupMenuItem::new(label).icon(Icon::new(icon));
            let (edit, to_edit) = (this.clone(), bot.clone());
            let (rename, to_rename) = (this.clone(), bot.clone());
            let (copy, to_copy) = (this.clone(), bot.clone());
            let (share, to_share) = (this.clone(), bot.clone());
            let (delete, to_delete) = (this.clone(), bot.clone());
            let mailboxes = this.clone();
            let menu = menu.when(bot.can(Ability::Mail), |menu| {
                menu.item(item(tr("邮箱账号…", "Mailboxes…"), Lucide::Mail).on_click(
                    move |_, window, cx| {
                        let _ = mailboxes.update(cx, |this, cx| this.show_mail(window, cx));
                    },
                ))
            });
            menu.item(item(tr("重命名", "Rename"), Lucide::Pencil).on_click(
                move |_, window, cx| {
                    let (this, id) = (rename.clone(), to_rename.id.clone());
                    crate::workspace::Workspace::ask_name(
                        tr("重命名 bot", "Rename bot"),
                        to_rename.name.clone(),
                        window,
                        cx,
                        move |name, cx| {
                            let _ = this.update(cx, |this, cx| {
                                this.bots
                                    .update(cx, |bots, cx| bots.rename(&id, name.clone(), cx))
                            });
                        },
                    );
                },
            ))
            .item(
                item(tr("编辑做法", "Edit"), Lucide::SlidersHorizontal).on_click(
                    move |_, window, cx| {
                        let bot = to_edit.clone();
                        let _ = edit.update(cx, |this, cx| this.edit(bot, window, cx));
                    },
                ),
            )
            .item(
                item(tr("复制一份", "Duplicate"), Lucide::Copy).on_click(move |_, _, cx| {
                    let bot = Bot {
                        id: String::new(),
                        ..to_copy.clone()
                    };
                    let _ = copy.update(cx, |this, cx| {
                        this.bots.update(cx, |bots, cx| bots.save(bot, cx));
                    });
                }),
            )
            .item(
                item(tr("分享成文件…", "Share as a file…"), Lucide::Share2).on_click(
                    move |_, _, cx| {
                        let _ = share.update(cx, |this, cx| this.share(&to_share, cx));
                    },
                ),
            )
            .when(!built_in || changed, |menu| {
                let (label, icon) = match built_in {
                    true => (tr("恢复原样", "Restore the original"), Lucide::RotateCcw),
                    false => (tr("删除", "Delete"), Lucide::Trash),
                };
                menu.separator()
                    .item(item(label, icon).on_click(move |_, window, cx| {
                        Self::ask_delete(&delete, &to_delete, window, cx)
                    }))
            })
        }
    }

    fn render_card(&self, bot: &Bot, cx: &mut Context<Self>) -> AnyElement {
        let id = bot.id.clone();
        let muted = cx.theme().muted_foreground;
        let labels = bot.abilities.iter().map(|ability| ability.label());
        let labels = labels.chain(bot.imported.then_some(tr("别人分享的", "Shared with you")));
        let tags: Vec<_> = labels.map(|label| tag(label, cx)).collect();
        div()
            .id(SharedString::from(format!("bot-{id}")))
            .w_full()
            .p_4()
            .flex()
            .items_start()
            .gap_3()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .cursor_pointer()
            .hover(|style| style.bg(cx.theme().secondary))
            .on_click(cx.listener(move |_, event: &ClickEvent, _, cx| {
                // 连点“保存”时，第二下会落在刚露出来的卡片上，不算点它。
                if event.click_count() < 2 {
                    cx.emit(BotsEvent::Start(id.clone()))
                }
            }))
            .child(avatar(bot, px(36.), cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .font_semibold()
                            .truncate()
                            .child(SharedString::from(bot.name.clone())),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .line_clamp(3)
                            .child(SharedString::from(bot.purpose.clone())),
                    )
                    .when(!tags.is_empty(), |this| {
                        this.child(div().pt_1().flex().flex_wrap().gap_1().children(tags))
                    }),
            )
            .child(
                // 点菜单不算点卡片。
                div()
                    .id("bot-menu-area")
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        Button::new(SharedString::from(format!("bot-menu-{}", bot.id)))
                            .ghost()
                            .small()
                            .icon(IconName::Ellipsis)
                            .tooltip(tr("更多操作", "More"))
                            .dropdown_menu(self.menu(bot, cx)),
                    ),
            )
            .context_menu(self.menu(bot, cx))
            .into_any_element()
    }

    fn render_home(&self, cx: &mut Context<Self>) -> Div {
        let bots = self.bots.read(cx).all();
        let (own, ours): (Vec<_>, Vec<_>) =
            bots.iter().partition(|bot| !Bots::is_built_in(&bot.id));
        let heading = |text: &'static str| {
            div()
                .pt_2()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(text)
        };
        let (ours_title, own_title) = (
            heading(tr("Nova 自带的", "From Nova")),
            heading(tr("我的", "Mine")),
        );
        // 主 bot 单独一行，其余两列。
        let (main, rest): (Vec<_>, Vec<_>) = ours.into_iter().partition(|bot| bot.id == NOVA);
        let main: Vec<_> = main.iter().map(|bot| self.render_card(bot, cx)).collect();
        let rest = self.render_cards(&rest, cx);
        let empty = own.is_empty().then(|| {
            div()
                .p_4()
                .rounded_lg()
                .border_1()
                .border_dashed()
                .border_color(cx.theme().border)
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr(
                    "还没有。在聊天里把一件事做满意了，点回复下面的“存成 bot”，以后就能照着做。也可以直接告诉 Nova Bot 你想要什么样的。",
                    "None yet. When a chat gets something right, click “Save as bot” under the reply to do it the same way next time. Or tell Nova Bot what you would like.",
                ))
        });
        let own = self.render_cards(&own, cx);
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().text_xl().child("Bot"))
                    .child(
                        Button::new("bot-import")
                            .small()
                            .icon(Lucide::Download)
                            .label(tr("导入", "Import"))
                            .tooltip(tr(
                                "打开别人分享的 bot 文件",
                                "Open a bot file someone shared",
                            ))
                            .on_click(cx.listener(|this, _, _, cx| this.pick(cx))),
                    )
                    .child(
                        Button::new("bot-new")
                            .small()
                            .primary()
                            .icon(IconName::Plus)
                            .label(tr("新建", "New"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.edit(Bot::default(), window, cx)
                            })),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr(
                        "教会一次，以后照着做。点一个就能开始。",
                        "Teach it once and it does the job the same way every time. Click one to start.",
                    )),
            )
            .children(self.render_note(cx))
            .child(ours_title)
            .children(main)
            .child(rest)
            .child(own_title)
            .children(empty)
            .child(own)
    }

    fn render_note(&self, cx: &App) -> Option<Div> {
        let failed = self.bots.read(cx).error.clone().map(|error| (error, true));
        let (text, bad) = failed.or_else(|| self.note.clone())?;
        let color = match bad {
            true => cx.theme().danger,
            false => cx.theme().success,
        };
        // 换了别的消息就不再显示。
        let shared = self
            .shared
            .clone()
            .filter(|path| !bad && text.contains(&*path.display().to_string()));
        let reveal = shared.map(|path| {
            div().flex().child(
                Button::new("reveal-shared")
                    .small()
                    .icon(IconName::FolderOpen)
                    .label(tr("打开所在文件夹", "Show in folder"))
                    .on_click(move |_, _, cx| cx.reveal_path(&path)),
            )
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_sm().text_color(color).child(text))
                .children(reveal),
        )
    }

    fn render_cards(&self, bots: &[&Bot], cx: &mut Context<Self>) -> Div {
        let rows: Vec<_> = bots
            .chunks(2)
            .map(|pair| {
                let cards: Vec<_> = pair
                    .iter()
                    .map(|bot| {
                        // 窗口窄得放不下两列时，自动变成一列。
                        div()
                            .flex_grow(1.)
                            .flex_shrink(1.)
                            .flex_basis(px(260.))
                            .min_w_0()
                            .flex()
                            .child(self.render_card(bot, cx))
                    })
                    .collect();
                // 只有一个时，右边留空，卡片才一样宽。
                let gap = (pair.len() == 1).then(|| div().flex_grow(1.).flex_basis(px(260.)));
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .children(cards)
                    .children(gap)
            })
            .collect();
        div().flex().flex_col().gap_3().children(rows)
    }

    fn render_import(&self, pack: &Pack, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let bots: Vec<_> =
            pack.bots
                .iter()
                .zip(&pack.warnings)
                .enumerate()
                .map(|(index, (bot, warnings))| {
                    let abilities: Vec<_> = Ability::ALL
                        .into_iter()
                        .filter(|ability| bot.can(*ability))
                        .map(|ability| tag(ability.label(), cx))
                        .collect();
                    let warnings =
                        warnings.iter().map(|warning| {
                            div()
                                .p_2()
                                .rounded_md()
                                .border_1()
                                .border_color(cx.theme().warning)
                                .text_sm()
                                .child(warning.reason)
                                .when(!warning.excerpt.is_empty(), |this| {
                                    this.child(div().text_color(muted).child(SharedString::from(
                                        format!("“{}”", warning.excerpt),
                                    )))
                                })
                        });
                    div()
                        .p_4()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .rounded_lg()
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(
                            div()
                                .font_semibold()
                                .child(SharedString::from(bot.name.clone())),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(muted)
                                .child(SharedString::from(bot.purpose.clone())),
                        )
                        .children(warnings)
                        .when(!abilities.is_empty(), |this| {
                            this.child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1()
                                    .text_sm()
                                    .child(tr("它要用：", "It wants to:"))
                                    .children(abilities),
                            )
                        })
                        .when(!bot.sources.is_empty(), |this| {
                            this.child(
                                div()
                                    .text_sm()
                                    .child(tr("它固定会看的网址：", "Addresses it always reads:"))
                                    .children(bot.sources.iter().map(|url| {
                                        div()
                                            .text_color(muted)
                                            .child(SharedString::from(url.clone()))
                                    })),
                            )
                        })
                        .when(bot.check, |this| {
                            this.child(div().text_sm().child(tr(
                                "每次写完会再查一遍，多用一些额度。",
                                "It checks every reply once more, which uses more credit.",
                            )))
                        })
                        .child(
                            div()
                                .id(("import-text", index))
                                .max_h(px(240.))
                                .overflow_y_scroll()
                                .p_2()
                                .rounded_md()
                                .bg(cx.theme().muted)
                                .text_sm()
                                .child(SharedString::from(bot.instructions.clone())),
                        )
                })
                .collect();
        let suspicious = pack.warnings.iter().any(|warnings| !warnings.is_empty());
        let ignored = (pack.ignored > 0).then(|| {
            tr(
                "文件里另外 {n} 个文件（例如脚本）不会导入，也不会运行。靠它们才能做的事，这个 bot 在这里做不了。",
                "{n} other files in it, such as scripts, are not imported and never run. Anything that depends on them will not work here.",
            )
            .replace("{n}", &pack.ignored.to_string())
        });
        let accept = {
            let pack = pack.clone();
            cx.listener(move |this, _: &ClickEvent, _, cx| this.accept(pack.clone(), cx))
        };
        let add = Button::new("import-accept").on_click(accept);
        let add = match suspicious {
            true => add.label(tr("我看过了，仍然添加", "I have read it, add anyway")),
            false => add.primary().label(tr("添加", "Add")),
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(div().text_xl().child(tr(
                "要添加别人分享的 bot 吗？",
                "Add this shared bot?",
            )))
            .child(div().text_sm().text_color(muted).child(tr(
                "它会照下面写的去做。先看一眼，不明白或不放心就不要加。添加之后，没有你点头它也发不出任何东西。",
                "It will do what is written below. Read it first, and leave it out if anything is unclear. Once added, it still cannot send anything without your click.",
            )))
            .children(bots)
            .children(ignored.map(|text| div().text_sm().text_color(muted).child(text)))
            .child(
                div().flex().gap_2().child(add).child(
                    Button::new("import-cancel")
                        .ghost()
                        .label(tr("不要", "Cancel"))
                        .on_click(cx.listener(|this, _, _, cx| this.home(cx))),
                ),
            )
    }
}

fn tag(label: &'static str, cx: &App) -> Div {
    div()
        .px_2()
        .rounded_md()
        .bg(cx.theme().muted)
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(label)
}

impl Render for BotsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match &self.screen {
            Screen::Home => self.render_home(cx),
            Screen::Edit(form) => div().child(form.clone()),
            Screen::Mail(form) => div().child(form.clone()),
            Screen::Import(pack) => self.render_import(pack, cx),
        };
        div()
            .id("bots-scroll")
            .size_full()
            .overflow_y_scroll()
            .on_drop(cx.listener(|this, files: &ExternalPaths, _, cx| {
                if let (Screen::Home, Some(path)) = (&this.screen, files.paths().first()) {
                    this.open(path.clone(), cx);
                }
            }))
            .child(div().p_8().w_full().max_w(px(820.)).mx_auto().child(body))
    }
}
