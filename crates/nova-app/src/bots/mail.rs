//! 连接邮箱：填地址和授权码，先试着登录，能用才存。

use std::{cell::RefCell, rc::Rc};

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
        link::Link,
        spinner::Spinner,
    },
    prelude::*,
    *,
};
use nova_bots::Mailbox;
use nova_core::tr;
use nova_mail::Account;
use nova_store::{Store, delete_api_key, load_api_key, save_api_key};

use super::Bots;

/// 账号存在设置里，密码存在系统的凭据管理器里。
const KEY: &str = "mail";

pub type SharedMail = Rc<RefCell<Vec<Mailbox>>>;

impl Bots {
    pub(super) fn load_mail(store: &Store, cx: &mut Context<Self>) {
        let saved = store.setting(KEY);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(saved))) = saved.await else {
                return;
            };
            let accounts: Vec<Account> = serde_json::from_str(&saved).unwrap_or_default();
            let boxes = cx.background_spawn(async move {
                let boxes = accounts.into_iter().map(|account| Mailbox {
                    // 读不到密码时也留着，用的时候会提示重新连接。
                    password: load_api_key(&account.secret_name())
                        .ok()
                        .flatten()
                        .unwrap_or_default(),
                    account,
                });
                boxes.collect::<Vec<_>>()
            });
            let boxes = boxes.await;
            let _ = this.update(cx, |this, cx| {
                this.mail.borrow_mut().extend(boxes);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn shared_mail(&self) -> SharedMail {
        self.mail.clone()
    }

    pub fn mailboxes(&self) -> Vec<Account> {
        let mail = self.mail.borrow();
        mail.iter().map(|one| one.account.clone()).collect()
    }

    /// 发信用的邮箱。
    pub fn mailbox(&self, address: &str) -> Option<Mailbox> {
        let mail = self.mail.borrow();
        mail.iter()
            .find(|one| one.account.address == address)
            .cloned()
    }

    fn save_mail(&mut self, cx: &mut Context<Self>) {
        let accounts = serde_json::to_string(&self.mailboxes()).unwrap_or_default();
        let saved = self.store.set_setting(KEY, accounts);
        self.watch(saved, cx);
        cx.notify();
    }

    pub fn add_mailbox(&mut self, mailbox: Mailbox, cx: &mut Context<Self>) {
        let mut mail = self.mail.borrow_mut();
        mail.retain(|one| one.account.address != mailbox.account.address);
        mail.push(mailbox);
        drop(mail);
        self.save_mail(cx);
    }

    fn remove_mailbox(&mut self, account: &Account, cx: &mut Context<Self>) {
        self.mail.borrow_mut().retain(|one| one.account != *account);
        let secret = account.secret_name();
        cx.background_spawn(async move { drop(delete_api_key(&secret)) })
            .detach();
        self.save_mail(cx);
    }
}

pub enum MailEvent {
    Close,
}

impl EventEmitter<MailEvent> for MailForm {}

pub struct MailForm {
    bots: Entity<Bots>,
    address: Entity<InputState>,
    password: Entity<InputState>,
    /// 收信和发信的服务器，写成 `地址:端口`。
    servers: [Entity<InputState>; 2],
    /// 用户自己改过服务器，不再跟着地址猜。
    servers_edited: bool,
    checking: Option<Task<()>>,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

fn address_hint() -> &'static str {
    tr("你的邮箱地址", "Your address")
}

impl MailForm {
    pub fn language_changed(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.address.update(cx, |input, cx| {
            input.set_placeholder(address_hint(), window, cx)
        });
        cx.notify();
    }

    pub fn new(bots: Entity<Bots>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let address = cx.new(|cx| InputState::new(window, cx).placeholder(address_hint()));
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        let servers = [(); 2].map(|_| cx.new(|cx| InputState::new(window, cx)));
        let mut subscriptions = vec![
            cx.subscribe_in(&address, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.error = None;
                    this.guess(window, cx);
                }
            }),
            cx.observe(&bots, |_, _, cx| cx.notify()),
        ];
        subscriptions.extend(servers.iter().map(|server| {
            cx.subscribe_in(server, window, |this, input, event, window, cx| {
                // 程序填进去的也会触发，只认用户正在打字的。
                if matches!(event, InputEvent::Change)
                    && input.read(cx).focus_handle(cx).is_focused(window)
                {
                    this.servers_edited = true;
                }
            })
        }));
        Self {
            bots,
            address,
            password,
            servers,
            servers_edited: false,
            checking: None,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    fn text(&self, input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().trim().to_string()
    }

    fn guess(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(account) = Account::guess(&self.text(&self.address, cx))
            && !self.servers_edited
        {
            let texts = [
                format!("{}:{}", account.imap_host, account.imap_port),
                format!("{}:{}", account.smtp_host, account.smtp_port),
            ];
            for (input, text) in self.servers.iter().zip(texts) {
                input.update(cx, |input, cx| input.set_value(text, window, cx));
            }
        }
        cx.notify();
    }

    /// 按填的内容拼出账号。认识的邮箱用自带的服务器地址。
    fn account(&self, cx: &App) -> Result<Account, &'static str> {
        let address = self.text(&self.address, cx);
        let account = Account::guess(&address)
            .ok_or_else(|| tr("邮箱地址写得不对", "That is not a mail address"))?;
        if Account::is_known(&address) {
            return Ok(account);
        }
        let server = |index: usize| {
            let text = self.text(&self.servers[index], cx);
            let (host, port) = text.rsplit_once(':')?;
            (!host.is_empty()).then_some((host.to_string(), port.parse::<u16>().ok()?))
        };
        let (Some((imap_host, imap_port)), Some((smtp_host, smtp_port))) = (server(0), server(1))
        else {
            return Err(tr(
                "服务器要写成 imap.example.com:993 这样",
                "Write servers like imap.example.com:993",
            ));
        };
        Ok(Account {
            imap_host,
            imap_port,
            smtp_host,
            smtp_port,
            ..account
        })
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let account = match self.account(cx) {
            Ok(account) => account,
            Err(reason) => {
                self.error = Some(reason.into());
                cx.notify();
                return;
            }
        };
        // 网页上显示的授权码常带空格，复制时会一起带上。
        let password: String = self.text(&self.password, cx);
        let password: String = password.chars().filter(|c| !c.is_whitespace()).collect();
        self.error = None;
        self.checking = Some(cx.spawn_in(window, async move |this, cx| {
            let (tried, secret) = (account.clone(), password.clone());
            let check = nova_providers::runtime()
                .spawn(async move { nova_mail::check(&tried, &secret).await });
            let mut result = check.await.unwrap_or_else(|e| Err(e.to_string()));
            if result.is_ok() {
                let (name, secret) = (account.secret_name(), password.clone());
                let saved = cx.background_spawn(async move { save_api_key(&name, &secret) });
                result = saved.await.map_err(|error| {
                    format!(
                        "{}: {error}",
                        tr("密码没有保存成功", "The password could not be saved")
                    )
                });
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.checking = None;
                match result {
                    Ok(()) => {
                        this.servers_edited = false;
                        for input in [&this.address, &this.password] {
                            input.update(cx, |input, cx| input.set_value("", window, cx));
                        }
                        let mailbox = Mailbox { account, password };
                        this.bots
                            .update(cx, |bots, cx| bots.add_mailbox(mailbox, cx));
                    }
                    Err(reason) => this.error = Some(reason.into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn render_connected(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let accounts = self.bots.read(cx).mailboxes();
        let rows = accounts.into_iter().enumerate().map(|(index, account)| {
            div()
                .p_3()
                .flex()
                .items_center()
                .gap_3()
                .rounded_lg()
                .border_1()
                .border_color(cx.theme().border)
                .child(
                    gpui_kit::component::Icon::new(IconName::Check)
                        .small()
                        .text_color(cx.theme().success),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(SharedString::from(account.address.clone())),
                )
                .child(
                    Button::new(("mail-remove", index))
                        .small()
                        .ghost()
                        .label(tr("断开", "Disconnect"))
                        .tooltip(tr(
                            "从 Nova 里去掉，邮箱里的邮件不受影响",
                            "Remove it from Nova. Your mail is not affected",
                        ))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.bots
                                .update(cx, |bots, cx| bots.remove_mailbox(&account, cx));
                        })),
                )
        });
        rows.collect()
    }
}

impl Render for MailForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let address = self.text(&self.address, cx);
        let busy = self.checking.is_some();
        let microsoft = Account::is_microsoft(&address);
        let help = Account::help(&address);
        let valid = Account::guess(&address).is_some();
        let secret = match (help, valid) {
            (Some(help), _) => help.secret,
            _ => tr("授权码或应用专用密码", "App password"),
        };
        let field = |label: &'static str, input: AnyElement| {
            div().flex().flex_col().gap_1().child(label).child(input)
        };
        let connected = self.render_connected(cx);
        let any = !connected.is_empty();
        let hint = if microsoft {
            Some(div().text_color(cx.theme().warning).child(tr(
                "微软的邮箱（Outlook、Hotmail）只允许用浏览器登录，Nova 暂时还连不上。可以先在微软邮箱里设置自动转发到别的邮箱。",
                "Microsoft mail (Outlook, Hotmail) only allows signing in through a browser, which Nova does not support yet. You can forward it to another mailbox for now.",
            )))
        } else {
            help.map(|help| {
                div().text_color(muted).child(help.how).child(
                    div()
                        .flex()
                        .child(Link::new("mail-help").href(help.link).child(help.link)),
                )
            })
        };
        let servers = (valid && !microsoft && !Account::is_known(&address)).then(|| {
            let [imap, smtp] = &self.servers;
            div()
                .flex()
                .gap_3()
                .child(
                    field(
                        tr("收信服务器", "Incoming (IMAP)"),
                        Input::new(imap)
                            .id("mail-imap")
                            .aria_label(tr("收信服务器", "Incoming (IMAP)"))
                            .into_any_element(),
                    )
                    .flex_1(),
                )
                .child(
                    field(
                        tr("发信服务器", "Outgoing (SMTP)"),
                        Input::new(smtp)
                            .id("mail-smtp")
                            .aria_label(tr("发信服务器", "Outgoing (SMTP)"))
                            .into_any_element(),
                    )
                    .flex_1(),
                )
        });
        let ready = valid && !microsoft && !busy && !self.password.read(cx).value().is_empty();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div().flex().child(
                    Button::new("mail-back")
                        .ghost()
                        .small()
                        .icon(IconName::ArrowLeft)
                        .label("Bot")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(MailEvent::Close))),
                ),
            )
            .child(
                div()
                    .text_xl()
                    .child(tr("连接邮箱", "Connect your mailbox")),
            )
            .child(div().text_sm().text_color(muted).child(tr(
                "bot 只能看信和写草稿。不会把邮件标成已读，也不会删除；发送一定要你自己点。看信时，邮件内容会发给你选的模型。",
                "Bots can only read mail and write drafts. Nothing is marked as read or deleted, and sending always needs your click. What is read is sent to the model you chose.",
            )))
            .children(connected)
            .when(any, |this| {
                this.child(div().pt_2().child(tr("再加一个", "Add another")))
            })
            .child(field(
                tr("邮箱地址", "Address"),
                Input::new(&self.address)
                    .id("mail-address")
                    .aria_label(tr("邮箱地址", "Address"))
                    .disabled(busy)
                    .into_any_element(),
            ))
            .children(hint.map(|hint| hint.text_sm()))
            .child(field(
                secret,
                Input::new(&self.password)
                    .id("mail-password")
                    .aria_label(secret)
                    .mask_toggle()
                    .disabled(busy)
                    .into_any_element(),
            ))
            .child(div().text_sm().text_color(muted).child(tr(
                "它和你登录邮箱的密码不一样，只存在系统的凭据管理器里。",
                "This is not your normal password. It is stored only in the system credential manager.",
            )))
            .children(servers)
            .children(
                self.error
                    .clone()
                    .map(|error| div().text_sm().text_color(cx.theme().danger).child(error)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        Button::new("mail-connect")
                            .primary()
                            .label(tr("连接", "Connect"))
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _, window, cx| this.connect(window, cx))),
                    )
                    .when(busy, |this| {
                        this.child(Spinner::new().small())
                            .child(tr("正在试着登录…", "Signing in…"))
                    }),
            )
    }
}
