//! bot：存下来的做法。列表和保存在这里，页面见 [`view`]，编辑见 [`form`]。

mod backend;
mod form;
mod mail;
#[cfg(test)]
mod tests;
mod view;

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use futures_util::StreamExt as _;
use gpui_kit::{component::ActiveTheme as _, prelude::*, *};
use nova_bots::{
    Bot, Draft, NOVA, draft_prompt, improve_prompt, parse_draft, parse_improved, presets,
    unique_name,
};
use nova_core::{Backend, Message, SessionEvent, tr};
use nova_store::Store;

pub use backend::BotBackend;
pub use mail::SharedMail;
pub use view::{BotsEvent, BotsView};

/// 所有 bot，自带的在前。后端回答时也读它，所以改了之后下一句话就按新的来。
pub type SharedBots = Rc<RefCell<Vec<Bot>>>;

/// 保存和读取。全部窗口共用一个。
pub struct Bots {
    store: Store,
    list: SharedBots,
    /// 自带的 bot 里被用户改过的。
    changed: Vec<String>,
    /// 哪个会话是和哪个 bot 聊的。
    sessions: HashMap<String, String>,
    /// 连接好的邮箱。
    mail: SharedMail,
    pub error: Option<SharedString>,
}

impl Bots {
    pub fn new(store: Store, cx: &mut Context<Self>) -> Self {
        let (saved, sessions) = (store.bots(), store.bot_sessions());
        cx.spawn(async move |this, cx| {
            let (saved, sessions) = (saved.await, sessions.await);
            let _ = this.update(cx, |this, cx| {
                match saved {
                    Ok(Ok(saved)) => {
                        let bots = saved.iter().filter_map(|(_, data)| Bot::decode(data));
                        bots.for_each(|bot| this.put(bot));
                    }
                    Ok(Err(error)) => this.failed(&error.to_string()),
                    Err(_) => {}
                }
                if let Ok(Ok(sessions)) = sessions {
                    for (session, bot) in sessions {
                        this.sessions.entry(session).or_insert(bot);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        Self::load_mail(&store, cx);
        Self {
            store,
            list: Rc::new(RefCell::new(presets())),
            changed: Vec::new(),
            sessions: HashMap::new(),
            mail: SharedMail::default(),
            error: None,
        }
    }

    fn failed(&mut self, error: &str) {
        let title = tr("bot 没有保存成功", "The bot was not saved");
        self.error = Some(format!("{title}: {error}").into());
    }

    pub fn shared(&self) -> SharedBots {
        self.list.clone()
    }

    pub fn all(&self) -> Vec<Bot> {
        self.list.borrow().clone()
    }

    pub fn get(&self, id: &str) -> Option<Bot> {
        self.list.borrow().iter().find(|bot| bot.id == id).cloned()
    }

    pub fn is_built_in(id: &str) -> bool {
        presets().iter().any(|bot| bot.id == id)
    }

    pub fn is_changed(&self, id: &str) -> bool {
        self.changed.iter().any(|known| known == id)
    }

    fn put(&mut self, bot: Bot) {
        if Self::is_built_in(&bot.id) && !self.is_changed(&bot.id) {
            self.changed.push(bot.id.clone());
        }
        let mut list = self.list.borrow_mut();
        match list.iter_mut().find(|known| known.id == bot.id) {
            Some(known) => *known = bot,
            None => list.push(bot),
        }
    }

    /// 保存，没有编号的当作新的。返回编号。传话靠名字认人，所以重名时加上数字。
    pub fn save(&mut self, bot: Bot, cx: &mut Context<Self>) -> String {
        let mut bot = bot.tidy();
        if bot.id.is_empty() {
            bot.id = uuid::Uuid::new_v4().to_string();
        }
        let others = self.all();
        let others = others.iter().filter(|other| other.id != bot.id);
        let names: Vec<_> = others.map(|other| other.name.as_str()).collect();
        bot.name = unique_name(&bot.name, &names);
        let id = bot.id.clone();
        let saved = self.store.save_bot(&id, bot.encode());
        self.put(bot);
        self.watch(saved, cx);
        cx.notify();
        id
    }

    pub fn rename(&mut self, id: &str, name: String, cx: &mut Context<Self>) {
        if let Some(bot) = self.get(id) {
            self.save(Bot { name, ..bot }, cx);
        }
    }

    /// 删除自己的 bot，或者把自带的恢复原样。聊过的对话留着。
    pub fn delete(&mut self, id: &str, cx: &mut Context<Self>) {
        let deleted = self.store.delete_bot(id);
        self.changed.retain(|known| known != id);
        self.list.borrow_mut().retain(|bot| bot.id != id);
        if let Some(index) = presets().iter().position(|bot| bot.id == id) {
            let bot = presets().swap_remove(index);
            self.list.borrow_mut().insert(index, bot);
        }
        self.watch(deleted, cx);
        cx.notify();
    }

    fn watch(
        &mut self,
        result: futures_channel::oneshot::Receiver<Result<(), nova_store::Error>>,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        cx.spawn(async move |this, cx| {
            if let Ok(Err(error)) = result.await {
                let _ = this.update(cx, |this, cx| {
                    this.failed(&error.to_string());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// 换了界面语言，自带的 bot 也换成那种语言。用户改过的不动。
    pub fn language_changed(&mut self, cx: &mut Context<Self>) {
        for bot in presets() {
            if !self.is_changed(&bot.id) {
                self.put(bot.clone());
                self.changed.retain(|known| *known != bot.id);
            }
        }
        cx.notify();
    }

    pub fn of_session(&self, session: &str) -> Option<&str> {
        self.sessions.get(session).map(String::as_str)
    }

    pub fn set_session(&mut self, session: &str, bot: &str) {
        self.sessions.insert(session.into(), bot.into());
    }
}

/// 让模型把一段对话写成 bot，或者把这次的要求补进已有的 `bot`。写不出来时是原因。
pub async fn draft(
    backend: Rc<dyn Backend>,
    history: Vec<Message>,
    bot: Option<Bot>,
) -> Result<Draft, String> {
    let prompt = match &bot {
        Some(bot) => improve_prompt(bot, &history),
        None => draft_prompt(&history),
    };
    let Some(prompt) = prompt else {
        return Err(tr("这个对话里还没有内容", "This chat is still empty").into());
    };
    let mut events = backend.start(&[Message::user(prompt)]);
    let mut text = String::new();
    while let Some(event) = events.next().await {
        match event {
            SessionEvent::TextDelta(delta) => text.push_str(&delta),
            SessionEvent::Completed => break,
            SessionEvent::Failed(reason) | SessionEvent::ProxyFailed(reason) => return Err(reason),
            _ => {}
        }
    }
    let parsed = match bot {
        Some(_) => parse_improved(&text),
        None => parse_draft(&text),
    };
    parsed.ok_or_else(|| {
        tr(
            "没能自动整理出做法。你可以在下面自己写，或者返回再试一次。",
            "The steps could not be written automatically. Write them below, or go back and try again.",
        )
        .into()
    })
}

/// bot 的头像：自带的用图标，自己建的用名字的第一个字。
pub fn avatar(bot: &Bot, size: Pixels, cx: &App) -> Div {
    use gpui_kit::{assets::IconName as Lucide, component::Icon};
    let theme = cx.theme();
    let colors = [
        theme.chart_1,
        theme.chart_2,
        theme.chart_3,
        theme.chart_4,
        theme.chart_5,
    ];
    let icon = match bot.id.as_str() {
        NOVA => Some(Lucide::Sparkles),
        "paper" => Some(Lucide::GraduationCap),
        "news" => Some(Lucide::Newspaper),
        "mail" => Some(Lucide::Mail),
        _ => None,
    };
    let sum: usize = bot.id.bytes().map(usize::from).sum();
    let color = colors[sum % colors.len()];
    let base = div()
        .flex_none()
        .size(size)
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(color.opacity(0.18))
        .text_color(theme.foreground);
    match icon {
        Some(icon) => base.child(Icon::new(icon).size(size * 0.5)),
        None => {
            let first: String = bot.name.chars().take(1).collect();
            base.text_size(size * 0.45).child(first.to_uppercase())
        }
    }
}
