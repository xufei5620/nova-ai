//! 账号页：用邮箱验证码登录或注册，登录后查看余额和关联已有账号。

use std::future::Future;

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
        notification::Notification,
    },
    prelude::*,
    *,
};
use nova_core::tr;
use nova_providers::{AccountError, AccountState, Balance, Invites, Link, TopUp};

use crate::{
    account::{Account, money},
    settings_view::direct_warning,
};

pub enum AccountViewEvent {
    /// 回到聊天。
    Done,
    /// 不登录，用自己的 API 密钥。
    UseOwnKey,
}

/// 关联已有账号进行到哪一步。
enum Linking {
    Closed,
    Password,
    /// 那个账号开了两步验证。
    Code {
        ticket: String,
    },
}

/// 充值进行到哪一步。
enum Paying {
    Closed,
    Choosing(Vec<TopUp>),
    /// 网页已经在浏览器里打开。
    Opened,
}

pub struct AccountView {
    account: Entity<Account>,
    email: Entity<InputState>,
    code: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    invite: Entity<InputState>,
    /// 点了“我有邀请码”。
    inviting: bool,
    /// 刚补填好邀请码。
    invited: bool,
    /// 验证码发到了哪个邮箱。
    sent_to: Option<String>,
    linking: Linking,
    paying: Paying,
    /// 刚注册，主动问一次有没有以前的账号。
    welcome: bool,
    error: Option<AccountError>,
    /// 正在等服务回答。
    busy: Option<Task<()>>,
}

impl EventEmitter<AccountViewEvent> for AccountView {}

fn email_placeholder() -> &'static str {
    tr("你的邮箱", "Your email")
}

impl AccountView {
    pub fn new(account: Entity<Account>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&account, |_, _, cx| cx.notify()).detach();
        let this = Self {
            email: cx.new(|cx| InputState::new(window, cx).placeholder(email_placeholder())),
            code: cx.new(|cx| InputState::new(window, cx)),
            username: cx.new(|cx| InputState::new(window, cx)),
            password: cx.new(|cx| InputState::new(window, cx).masked(true)),
            invite: cx.new(|cx| InputState::new(window, cx)),
            account,
            inviting: false,
            invited: false,
            sent_to: None,
            linking: Linking::Closed,
            paying: Paying::Closed,
            welcome: false,
            error: None,
            busy: None,
        };
        let inputs = [
            &this.email,
            &this.code,
            &this.username,
            &this.password,
            &this.invite,
        ];
        for input in inputs {
            cx.subscribe_in(input, window, |this, _, event, window, cx| {
                match event {
                    InputEvent::PressEnter { .. } => this.submit(window, cx),
                    // 开始改了，旧的错误就不再挂着。
                    InputEvent::Change if this.error.take().is_some() => cx.notify(),
                    _ => {}
                }
            })
            .detach();
        }
        this
    }

    /// 每次打开这一页时，从头开始。
    pub fn open(&mut self, link: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.reset(window, cx);
        self.account
            .update(cx, |account, cx| account.load_invites(cx));
        if link {
            self.linking = Linking::Password;
        }
        let first = match link {
            true => &self.username,
            false => &self.email,
        };
        first.update(cx, |input, cx| input.focus(window, cx));
    }

    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for input in [&self.code, &self.username, &self.password, &self.invite] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        (self.sent_to, self.linking, self.welcome) = (None, Linking::Closed, false);
        (self.inviting, self.invited) = (false, false);
        self.paying = Paying::Closed;
        (self.error, self.busy) = (None, None);
        cx.notify();
    }

    pub fn language_changed(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.email.update(cx, |input, cx| {
            input.set_placeholder(email_placeholder(), window, cx)
        });
    }

    fn text(input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().trim().to_string()
    }

    /// 该填的没填好，直接说明，不去问服务。
    fn ask_for(&mut self, message: &str, cx: &mut Context<Self>) {
        self.error = Some(AccountError::unfilled(message));
        cx.notify();
    }

    /// 等服务回答，出错时显示原因。
    fn wait<T: 'static>(
        &mut self,
        work: impl Future<Output = Result<T, AccountError>> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.error = None;
        self.busy = Some(cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = None;
                match result {
                    Ok(value) => done(this, value, window, cx),
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        if self.account.read(cx).email().is_some() {
            return match self.inviting {
                true => self.enter_invite(window, cx),
                false => self.submit_link(window, cx),
            };
        }
        let Some(email) = self.sent_to.clone() else {
            return self.send_code(window, cx);
        };
        let code = Self::text(&self.code, cx);
        if code.is_empty() {
            return self.ask_for(tr("请先填写验证码", "Enter the code first"), cx);
        }
        let invite = Self::text(&self.invite, cx);
        let invite = Some(invite).filter(|code| self.inviting && !code.is_empty());
        let work = self
            .account
            .update(cx, |account, cx| account.sign_in(email, code, invite, cx));
        self.wait(work, window, cx, |this, created, window, cx| {
            this.reset(window, cx);
            this.account
                .update(cx, |account, cx| account.load_invites(cx));
            if created {
                this.welcome = true;
            } else {
                cx.emit(AccountViewEvent::Done);
            }
        });
    }

    fn send_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let email = match &self.sent_to {
            Some(email) => email.clone(),
            None => Self::text(&self.email, cx),
        };
        // 只挡住明显没填完的，其他的由服务判断。
        let domain = email.split_once('@').filter(|(name, _)| !name.is_empty());
        if !domain.is_some_and(|(_, domain)| domain.contains('.')) {
            return self.ask_for(
                tr(
                    "请填写完整的邮箱，例如 name@example.com",
                    "Enter a full email address, such as name@example.com",
                ),
                cx,
            );
        }
        let work = self.account.read(cx).send_code(email.clone());
        self.wait(work, window, cx, move |this, (), window, cx| {
            this.sent_to = Some(email);
            this.code.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.focus(window, cx);
            });
        });
    }

    fn show_invite_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inviting = true;
        self.error = None;
        self.invite.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// 注册时忘了填，在账号页补上。
    fn enter_invite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let code = Self::text(&self.invite, cx);
        if code.is_empty() {
            return self.ask_for(tr("请先填写邀请码", "Enter the invite code first"), cx);
        }
        let work = self
            .account
            .update(cx, |account, cx| account.enter_invite(code, cx));
        self.wait(work, window, cx, |this, (), window, cx| {
            this.reset(window, cx);
            this.invited = true;
        });
    }

    fn submit_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.linking {
            Linking::Closed => {}
            Linking::Password => {
                let username = Self::text(&self.username, cx);
                let password = self.password.read(cx).value().to_string();
                if username.is_empty() || password.is_empty() {
                    return self.ask_for(
                        tr(
                            "请先填写用户名和密码",
                            "Enter the username and password first",
                        ),
                        cx,
                    );
                }
                let work = self
                    .account
                    .update(cx, |account, cx| account.link(username, password, cx));
                self.wait(work, window, cx, |this, link, window, cx| {
                    let code = match link {
                        Link::Done => None,
                        Link::NeedsCode(ticket) => Some(ticket),
                    };
                    this.reset(window, cx);
                    if let Some(ticket) = code {
                        this.linking = Linking::Code { ticket };
                        this.code.update(cx, |input, cx| input.focus(window, cx));
                    }
                });
            }
            Linking::Code { ticket } => {
                let (ticket, code) = (ticket.clone(), Self::text(&self.code, cx));
                if code.is_empty() {
                    return self.ask_for(tr("请先填写验证码", "Enter the code first"), cx);
                }
                let work = self
                    .account
                    .update(cx, |account, cx| account.link_verify(ticket, code, cx));
                self.wait(work, window, cx, |this, (), window, cx| {
                    this.reset(window, cx)
                });
            }
        }
    }

    /// 关联的账号直接打开原来的充值页，其他账号先选金额。
    fn start_paying(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let work = self.account.read(cx).top_ups();
        self.wait(work, window, cx, |this, top_ups, _, cx| {
            match top_ups.page {
                Some(url) => this.open_payment(&url, cx),
                None => this.paying = Paying::Choosing(top_ups.amounts),
            }
        });
    }

    fn pay(&mut self, amount: i64, window: &mut Window, cx: &mut Context<Self>) {
        let work = self.account.read(cx).top_up(amount);
        self.wait(work, window, cx, |this, url, _, cx| {
            this.open_payment(&url, cx)
        });
    }

    fn open_payment(&mut self, url: &str, cx: &mut Context<Self>) {
        self.account
            .update(cx, |account, cx| account.open_payment(url, cx));
        self.paying = Paying::Opened;
    }

    // ---- 界面 ----

    fn field(label: &'static str, input: &Entity<InputState>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(label)
            .child(Input::new(input).aria_label(label))
    }

    fn submit_button(&self, label: &'static str, cx: &mut Context<Self>) -> Button {
        Button::new("submit-account")
            .primary()
            .label(label)
            .loading(self.busy.is_some())
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)))
    }

    fn error(&self, cx: &mut Context<Self>) -> Option<Div> {
        let error = self.error.as_ref()?;
        Some(
            div()
                .flex()
                .flex_col()
                .items_start()
                .gap_2()
                .text_sm()
                .child(
                    div()
                        .text_color(cx.theme().danger)
                        .child(SharedString::from(error.message.clone())),
                )
                .children(error.proxy.then(|| {
                    div()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap_2()
                        .child(direct_warning())
                        .child(
                            Button::new("account-direct")
                                .label(tr("改为直连再试", "Connect directly and retry"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.account
                                        .update(cx, |account, cx| account.set_direct(true, cx));
                                    this.submit(window, cx);
                                })),
                        )
                })),
        )
    }

    fn render_signed_out(&self, cx: &mut Context<Self>) -> Div {
        let busy = self.busy.is_some();
        let muted = cx.theme().muted_foreground;
        let page = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .text_xl()
                    .child(tr("登录或注册 Nova", "Sign in or sign up")),
            )
            .child(div().text_color(muted).child(tr(
                "一个账号就能用各家的模型，不用自己准备 API 密钥。第一次用这个邮箱登录时会自动注册。",
                "One account for models from many companies, with no API key to set up. Signing in with a new email creates your account.",
            )));
        let page = match &self.sent_to {
            None => page
                .child(Self::field(tr("邮箱", "Email"), &self.email))
                .children(self.error(cx))
                .child(
                    div()
                        .flex()
                        .child(self.submit_button(tr("发送验证码", "Send a code"), cx)),
                ),
            Some(email) => page
                .child(div().child(format!(
                    "{} {email}{}",
                    tr("验证码已发到", "We sent a code to"),
                    tr(
                        "，10 分钟内有效。没收到的话看看垃圾邮件。",
                        ". It works for 10 minutes. Check your spam folder if it is missing."
                    )
                )))
                .child(Self::field(tr("验证码", "Code"), &self.code))
                .child(match self.inviting {
                    true => {
                        Self::field(tr("邀请码（选填）", "Invite code (optional)"), &self.invite)
                    }
                    false => div().flex().child(
                        Button::new("have-invite")
                            .ghost()
                            .label(tr(
                                "第一次注册，有朋友的邀请码？",
                                "Signing up with a friend's invite code?",
                            ))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.show_invite_field(window, cx)
                            })),
                    ),
                })
                .children(self.error(cx))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(self.submit_button(tr("登录", "Sign in"), cx))
                        .child(
                            Button::new("resend-code")
                                .ghost()
                                .label(tr("重新发送", "Send again"))
                                .disabled(busy)
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.send_code(window, cx)),
                                ),
                        )
                        .child(
                            Button::new("change-email")
                                .ghost()
                                .label(tr("换一个邮箱", "Use another email"))
                                .disabled(busy)
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.open(false, window, cx)),
                                ),
                        ),
                ),
        };
        page.child(
            div()
                .text_sm()
                .text_color(muted)
                .child(tr(
                    "登录后，你发给模型的内容会经过 Nova 的服务，再交给提供模型的第三方公司处理。Nova 是独立的产品，不是这些公司的官方应用。",
                    "Once you sign in, what you send to a model goes through Nova's service to the third-party company that provides it. Nova is an independent product, not an official app of those companies.",
                )),
        )
        .child(
            div().flex().child(
                Button::new("use-own-key")
                    .ghost()
                    .label(tr("不登录，用自己的 API 密钥", "Use my own API key instead"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(AccountViewEvent::UseOwnKey))),
            ),
        )
    }

    fn render_paying(&self, cx: &mut Context<Self>) -> Div {
        let busy = self.busy.is_some();
        let about = |text| {
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(text)
        };
        let column = div().flex().flex_col().items_start().gap_2();
        let again = |label| {
            Button::new("top-up")
                .label(label)
                .disabled(busy)
                .on_click(cx.listener(|this, _, window, cx| this.start_paying(window, cx)))
        };
        match &self.paying {
            Paying::Closed => column.child(again(tr("充值", "Add credit"))),
            Paying::Choosing(amounts) => column
                .child(about(tr(
                    "选一个金额，再到浏览器里用支付宝等方式付款。实际要付多少，付款页上会写清楚。",
                    "Choose an amount, then pay in your browser, for example with Alipay. The payment page shows exactly what you pay.",
                )))
                .child(div().flex().flex_wrap().gap_2().children(
                    amounts.iter().map(|choice| {
                        let amount = choice.amount;
                        Button::new(("top-up-amount", amount.unsigned_abs() as usize))
                            .label(money(&choice.credit))
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.pay(amount, window, cx)
                            }))
                    }),
                )),
            Paying::Opened => column
                .child(about(tr(
                    "已经在浏览器里打开。付完款回到这里就行，余额一般一分钟内更新。",
                    "Opened in your browser. Come back here after paying. Your balance usually updates within a minute.",
                )))
                .child(again(tr("再充一次", "Add more"))),
        }
    }

    fn render_signed_in(&self, email: String, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let account = self.account.read(cx);
        let info = account.info();
        let state = info.map(|info| info.state);
        let linked = info.and_then(|info| info.linked_username.clone());
        let can_top_up =
            info.is_some_and(|info| info.can_top_up) && matches!(self.linking, Linking::Closed);
        let balance: SharedString = match (state, account.balance()) {
            (_, Some(balance)) => balance.into(),
            (Some(AccountState::Preparing), _) => {
                tr("正在准备账号，通常几秒就好…", "Getting your account ready…").into()
            }
            (Some(AccountState::Relink), _) => {
                tr("需要重新关联", "Needs to be linked again").into()
            }
            _ => tr("正在查询…", "Checking…").into(),
        };
        let row = |label: &'static str, value: SharedString| {
            div()
                .flex()
                .gap_4()
                .child(div().w(px(96.)).flex_none().text_color(muted).child(label))
                .child(div().min_w_0().child(value))
        };
        let title = match self.welcome {
            true => tr("注册好了", "You are all set"),
            false => tr("Nova 账号", "Nova account"),
        };
        let page = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(div().text_xl().child(title))
            .child(row(tr("邮箱", "Email"), email.into()))
            .child(row(tr("余额", "Balance"), balance))
            .children(can_top_up.then(|| self.render_paying(cx)))
            .children(
                linked
                    .clone()
                    .map(|name| row(tr("已关联", "Linked"), name.into())),
            );
        let relink = state == Some(AccountState::Relink);
        let about = div().text_sm().text_color(muted);
        let page = match &self.linking {
            Linking::Closed => {
                let text = if relink {
                    tr(
                        "和原来那个账号的连接断了，可能是它改过密码。重新关联后就能继续用。",
                        "The connection to your existing account was lost, perhaps because its password changed. Link it again to continue.",
                    )
                } else if linked.is_some() {
                    tr(
                        "余额和能用的模型来自关联的账号。",
                        "Your balance and models come from the linked account.",
                    )
                } else {
                    tr(
                        "以前就有我们平台的账号？关联过来，原来的余额可以接着用。",
                        "Already have an account on our platform? Link it to keep using its balance.",
                    )
                };
                let label = match (relink, linked.is_some()) {
                    (true, _) => tr("重新关联", "Link again"),
                    (_, true) => tr("换一个关联的账号", "Link a different account"),
                    _ => tr("关联已有账号", "Link an existing account"),
                };
                page.child(about.child(text)).child(
                    div().flex().child(Button::new("link-account").label(label).on_click(
                        cx.listener(|this, _, window, cx| this.open(true, window, cx)),
                    )),
                )
            }
            Linking::Password => page
                .child(about.child(tr(
                    "填原来那个账号的用户名和密码。密码只用来确认账号是你的，不会保存。",
                    "Enter the username and password of that account. The password only proves it is yours and is not stored.",
                )))
                .child(Self::field(tr("用户名", "Username"), &self.username))
                .child(Self::field(tr("密码", "Password"), &self.password)),
            Linking::Code { .. } => page
                .child(about.child(tr(
                    "那个账号开了两步验证，请填验证器里的 6 位数字。",
                    "That account uses two-step verification. Enter the 6 digits from your authenticator app.",
                )))
                .child(Self::field(
                    tr("两步验证码", "Two-step code"),
                    &self.code,
                )),
        };
        // 补填邀请码出的错，显示在那一栏下面。
        let error = (!self.inviting).then(|| self.error(cx)).flatten();
        let page = page.children(error);
        if !matches!(self.linking, Linking::Closed) {
            return page.child(
                div()
                    .flex()
                    .gap_2()
                    .child(self.submit_button(tr("关联", "Link"), cx))
                    .child(
                        Button::new("cancel-link")
                            .ghost()
                            .label(tr("取消", "Cancel"))
                            .on_click(cx.listener(|this, _, window, cx| this.reset(window, cx))),
                    ),
            );
        }
        let invites = self.account.read(cx).invites().cloned();
        let page = page.children(invites.map(|invites| self.render_invites(invites, cx)));
        page.child(
            div()
                .pt_4()
                .flex()
                .gap_2()
                .child(
                    Button::new("account-done")
                        .primary()
                        .label(tr("开始使用", "Start using Nova"))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(AccountViewEvent::Done))),
                )
                .child(
                    Button::new("sign-out")
                        .ghost()
                        .label(tr("退出登录", "Sign out"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.account.update(cx, |account, cx| account.sign_out(cx))
                        })),
                ),
        )
    }
}

/// 说清楚什么时候算数、各得多少。
fn offer_text(invites: &Invites) -> String {
    let Some(offer) = &invites.offer else {
        return tr(
            "把链接发给朋友，上面有怎么下载、怎么填你的邀请码。",
            "Send the link to a friend. It explains how to download Nova and use your code.",
        )
        .into();
    };
    let show = |amount| {
        money(&Balance {
            amount,
            unit: offer.unit.clone(),
        })
    };
    let (spend, mine, theirs) = (
        show(offer.spend),
        show(offer.inviter_reward),
        show(offer.invitee_reward),
    );
    let rewards = match (offer.inviter_reward > 0., offer.invitee_reward > 0.) {
        (true, true) => tr(
            "你得 {mine}，朋友得 {theirs}",
            "you get {mine} and they get {theirs}",
        ),
        (true, false) => tr("你得 {mine}", "you get {mine}"),
        _ => tr("朋友得 {theirs}", "they get {theirs}"),
    };
    let rewards = rewards
        .replace("{mine}", &mine)
        .replace("{theirs}", &theirs);
    tr(
        "朋友用新账号累计用掉 {spend} 后，{rewards}，一两天内加到余额里。每人最多拿 {max} 次邀请奖励。",
        "Once a friend's new account has used {spend}, {rewards}, added to the balance within a day or two. You can be rewarded up to {max} times.",
    )
    .replace("{spend}", &spend)
    .replace("{rewards}", &rewards)
    .replace("{max}", &offer.max_rewards.to_string())
}

impl AccountView {
    fn render_invites(&self, invites: Invites, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let copy = |id: &'static str, label: &'static str, text: String| {
            Button::new(id).label(label).on_click(move |_, window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                let copied = Notification::success(tr("复制好了", "Copied"));
                window.push_notification(copied, cx);
            })
        };
        let mut progress = match invites.invited {
            0 => tr("还没有朋友用它注册。", "No one has signed up with it yet.").to_string(),
            1 => tr("已有 1 位朋友注册", "1 friend has signed up").to_string(),
            n => tr("已有 {n} 位朋友注册", "{n} friends have signed up")
                .replace("{n}", &n.to_string()),
        };
        if invites.invited > 0 {
            let earned: Vec<String> = invites.earned.iter().map(money).collect();
            if earned.is_empty() {
                progress += tr("。", ".");
            } else {
                progress += tr("，到账的奖励共 ", ". You have earned ");
                progress += &(earned.join(" + ") + tr("。", "."));
            }
        }
        let section = div()
            .pt_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_lg().child(tr("邀请朋友", "Invite friends")))
            .child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(offer_text(&invites)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(div().text_lg().pr_2().child(invites.code.clone()))
                    .children(invites.link.map(|link| {
                        copy("copy-link", tr("复制邀请链接", "Copy invite link"), link)
                    }))
                    .child(copy(
                        "copy-code",
                        tr("复制邀请码", "Copy code"),
                        invites.code,
                    )),
            )
            .child(div().text_sm().child(progress));
        if self.invited {
            return section.child(div().text_sm().child(tr(
                "已经记下是哪位朋友邀请你来的。",
                "We have noted which friend invited you.",
            )));
        }
        if !invites.can_enter || !matches!(self.linking, Linking::Closed) {
            return section;
        }
        if !self.inviting {
            return section.child(
                div().flex().child(
                    Button::new("enter-invite")
                        .ghost()
                        .label(tr(
                            "是朋友邀请你来的？补填邀请码",
                            "Did a friend invite you? Enter their code",
                        ))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.show_invite_field(window, cx)),
                        ),
                ),
            );
        }
        section
            .child(Self::field(
                tr("朋友的邀请码", "Your friend's code"),
                &self.invite,
            ))
            .children(self.error(cx))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(self.submit_button(tr("确定", "Save"), cx))
                    .child(
                        Button::new("cancel-invite")
                            .ghost()
                            .label(tr("取消", "Cancel"))
                            .on_click(cx.listener(|this, _, window, cx| this.reset(window, cx))),
                    ),
            )
    }
}

impl Render for AccountView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let email = self.account.read(cx).email().map(str::to_string);
        let content = match email {
            Some(email) => self.render_signed_in(email, cx),
            None => self.render_signed_out(cx),
        };
        div()
            .id("account-scroll")
            .size_full()
            .overflow_y_scroll()
            .child(content.p_8().max_w(px(560.)))
    }
}

#[cfg(test)]
pub mod tests {
    use gpui_kit::{App, Entity, Window};

    use super::{AccountView, Paying};

    /// 金额出来以后点第一个。
    pub fn pay_first(view: &Entity<AccountView>, window: &mut Window, cx: &mut App) -> bool {
        view.update(cx, |view, cx| {
            let Paying::Choosing(amounts) = &view.paying else {
                return false;
            };
            view.pay(amounts[0].amount, window, cx);
            true
        })
    }

    pub fn fill_invite(view: &Entity<AccountView>, code: &str, window: &mut Window, cx: &mut App) {
        let input = view.read(cx).invite.clone();
        input.update(cx, |input, cx| {
            input.set_value(code.to_string(), window, cx)
        });
    }
}
