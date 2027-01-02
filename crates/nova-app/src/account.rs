//! Nova 账号：登录状态、余额、消息，以及登录后自动配好的模型。

use std::{
    future::Future,
    time::{Duration, Instant},
};

use gpui_kit::{prelude::*, *};
use nova_agents::Gateway;
use nova_core::tr;
use nova_providers::{
    AccountClient, AccountError, AccountInfo, AccountState, Balance, InboxItem, Invites, Link,
    ModelList, NovaKey, ProviderConfig, TopUps, list_models,
};
use nova_store::{Store, delete_api_key, load_api_key, save_api_key};
use serde::{Deserialize, Serialize};

use crate::{
    model::{Provider, SharedModels},
    settings_view::{direct_key, model_key, read},
};

/// 账号服务的根地址，编译时用环境变量填入，代码里不写具体地址。没填时没有账号功能。
/// 换过域名时，把以前的地址用空格隔开写在后面，旧版本里的登录就能接着用。
const SERVICE_URL: Option<&str> = option_env!("NOVA_SERVICE_URL");

const POLL: Duration = Duration::from_secs(60);
/// 刚注册时账号还在准备，查得勤一些。
const POLL_PREPARING: Duration = Duration::from_secs(4);
/// 打开付款页以后的一段时间里，也查得勤一些。
const POLL_PAYING: Duration = Duration::from_secs(10);
const PAYING: Duration = Duration::from_secs(600);
/// 每查这么多次余额，重新查一次能用的模型，服务上架或下架模型后不用重启。
const MODELS_EVERY: u32 = 30;
/// 每查这么多次余额，查一次消息。
const INBOX_EVERY: u32 = 5;

pub enum AccountEvent {
    /// 启动时读完了已存的登录。
    Loaded,
    SignedIn,
    /// 有原因时是登录失效，不是用户自己退出的。
    SignedOut(Option<SharedString>),
    /// 可用的模型变了。
    Models,
}

/// 存在系统凭据管理器里的登录。
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Login {
    email: String,
    token: String,
    key: NovaKey,
}

enum State {
    Loading,
    SignedOut,
    SignedIn(Login),
}

pub struct Account {
    /// 根地址，不带 `/v1`。
    root: String,
    /// 同一个服务以前用过的地址。
    former: Vec<String>,
    store: Store,
    models: SharedModels,
    state: State,
    info: Option<AccountInfo>,
    /// 刚打开过付款页，到这个时间为止。
    paying_until: Option<Instant>,
    /// 打开账号页时才查询。
    invites: Option<Invites>,
    inbox: Vec<InboxItem>,
    /// 用户上次选的模型。
    model: Option<String>,
    /// 不走系统代理。
    direct: bool,
    polling: Option<Task<()>>,
}

impl EventEmitter<AccountEvent> for Account {}

struct Shared(Entity<Account>);

impl Global for Shared {}

/// 没有编译进服务地址时什么都不做，[`get`] 返回 `None`，界面上也没有账号和消息。
pub fn init(store: Store, models: SharedModels, cx: &mut App) {
    if let Some((root, former)) = service_roots(SERVICE_URL.unwrap_or_default()) {
        init_at(root, former, store, models, cx);
    }
}

fn init_at(root: String, former: Vec<String>, store: Store, models: SharedModels, cx: &mut App) {
    let account = cx.new(|cx| {
        let this = Account {
            root,
            former,
            store,
            models,
            state: State::Loading,
            info: None,
            paying_until: None,
            invites: None,
            inbox: Vec::new(),
            model: None,
            direct: false,
            polling: None,
        };
        this.load(cx);
        this
    });
    cx.set_global(Shared(account));
}

/// 这个版本带不带账号功能。
pub fn is_offered() -> bool {
    service_roots(SERVICE_URL.unwrap_or_default()).is_some()
}

pub fn get(cx: &App) -> Option<Entity<Account>> {
    cx.try_global::<Shared>().map(|shared| shared.0.clone())
}

/// 去掉末尾的 `/` 和 `/v1`。
fn service_root(url: &str) -> &str {
    let url = url.trim().trim_end_matches('/');
    url.strip_suffix("/v1").unwrap_or(url).trim_end_matches('/')
}

/// 现在的地址和以前的地址。
fn service_roots(urls: &str) -> Option<(String, Vec<String>)> {
    let mut roots = urls
        .split_whitespace()
        .map(|url| service_root(url).to_string())
        .filter(|root| !root.is_empty());
    Some((roots.next()?, roots.collect()))
}

/// 登录存放的名字，和服务地址绑定。
fn login_entry(root: &str) -> String {
    format!("account:{root}")
}

/// 读出存着的登录。只有以前的地址下有时，搬到现在的地址下；没搬成就留着，下次再搬。
fn saved_login(
    root: &str,
    former: &[String],
    load: impl Fn(&str) -> Option<String>,
    save: impl Fn(&str, &str) -> bool,
    delete: impl Fn(&str),
) -> Option<Login> {
    let entry = login_entry(root);
    if let Some(saved) = load(&entry) {
        return serde_json::from_str(&saved).ok();
    }
    former.iter().find_map(|old| {
        let old = login_entry(old);
        let saved = load(&old)?;
        let login = serde_json::from_str(&saved).ok()?;
        if save(&entry, &saved) {
            delete(&old);
        }
        Some(login)
    })
}

pub fn money(balance: &Balance) -> String {
    let Balance { amount, unit } = balance;
    if unit.is_empty() {
        return format!("{amount:.0} {}", tr("点", "credits"));
    }
    let sign = if *amount < 0. { "-" } else { "" };
    format!("{sign}{unit}{:.2}", amount.abs())
}

impl Account {
    fn load(&self, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let (root, former) = (self.root.clone(), self.former.clone());
        cx.spawn(async move |this, cx| {
            let model = read(&store, &model_key(Provider::Nova)).await;
            let direct = read(&store, &direct_key(Provider::Nova)).await;
            let login = cx
                .background_spawn(async move {
                    saved_login(
                        &root,
                        &former,
                        |entry| load_api_key(entry).ok().flatten(),
                        |entry, login| save_api_key(entry, login).is_ok(),
                        |entry| drop(delete_api_key(entry)),
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                (this.model, this.direct) = (model, direct.as_deref() == Some("true"));
                match login {
                    Some(login) => this.start(login, cx),
                    None => {
                        this.state = State::SignedOut;
                        this.poll(cx);
                    }
                }
                cx.emit(AccountEvent::Loaded);
                cx.notify();
            });
        })
        .detach();
    }

    fn login(&self) -> Option<&Login> {
        match &self.state {
            State::SignedIn(login) => Some(login),
            _ => None,
        }
    }

    pub fn is_loading(&self) -> bool {
        matches!(self.state, State::Loading)
    }

    pub fn email(&self) -> Option<&str> {
        self.login().map(|login| login.email.as_str())
    }

    /// 显示在左下角的名字。
    pub fn name(&self) -> Option<&str> {
        self.email()?.split('@').next()
    }

    pub fn info(&self) -> Option<&AccountInfo> {
        self.info.as_ref()
    }

    pub fn balance(&self) -> Option<String> {
        self.info.as_ref()?.balance.as_ref().map(money)
    }

    pub fn inbox(&self) -> &[InboxItem] {
        &self.inbox
    }

    /// 没读的条数。没登录时服务不知道读没读过，不提醒。
    pub fn unread(&self) -> usize {
        match self.login() {
            Some(_) => self.inbox.iter().filter(|item| !item.read).count(),
            None => 0,
        }
    }

    fn client(&self) -> AccountClient {
        let token = self.login().map(|login| login.token.clone());
        AccountClient::new(&self.root, token, self.direct)
    }

    pub fn is_direct(&self) -> bool {
        self.direct
    }

    /// 改变联网方式并保存，调用模型时也一样。
    pub fn set_direct(&mut self, direct: bool, cx: &mut Context<Self>) {
        self.direct = direct;
        let key = direct_key(Provider::Nova);
        drop(self.store.set_setting(&key, direct.to_string()));
        if let Some(config) = self.models.borrow_mut().ready.get_mut(&Provider::Nova) {
            *config = config.clone().with_direct(direct);
        }
        self.poll(cx);
        cx.notify();
    }

    // ---- 登录和退出 ----

    pub fn send_code(
        &self,
        email: String,
    ) -> impl Future<Output = Result<(), AccountError>> + use<> {
        let client = AccountClient::new(&self.root, None, self.direct);
        async move { client.send_code(&email).await }
    }

    /// 登录，并建一把这台电脑用的密钥。返回是不是刚注册。
    pub fn sign_in(
        &self,
        email: String,
        code: String,
        invite: Option<String>,
        cx: &mut Context<Self>,
    ) -> Task<Result<bool, AccountError>> {
        let (root, direct) = (self.root.clone(), self.direct);
        cx.spawn(async move |this, cx| {
            let client = AccountClient::new(&root, None, direct);
            let signed = client.verify(&email, &code, invite.as_deref()).await?;
            let client = AccountClient::new(&root, Some(signed.token.clone()), direct);
            let key = match client.create_key("Nova AI").await {
                Ok(key) => key,
                Err(error) => {
                    let _ = client.sign_out().await;
                    return Err(error);
                }
            };
            let login = Login {
                email: email.trim().to_lowercase(),
                token: signed.token,
                key,
            };
            let (entry, text) = (login_entry(&root), serde_json::to_string(&login));
            // 存不上时这次仍然能用，下次打开要重新登录。
            let _ = cx
                .background_spawn(async move { save_api_key(&entry, &text.unwrap_or_default()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.start(login, cx);
                cx.emit(AccountEvent::SignedIn);
            });
            Ok(signed.created)
        })
    }

    fn start(&mut self, login: Login, cx: &mut Context<Self>) {
        self.models.borrow_mut().service = Some(Gateway {
            url: self.root.clone(),
            key: login.key.key.clone(),
        });
        self.state = State::SignedIn(login);
        (self.info, self.invites, self.inbox) = (None, None, Vec::new());
        // 先用上次的模型，不等查询结果。
        if let Some(model) = self.model.clone() {
            self.use_model(&model);
        }
        self.poll(cx);
        cx.notify();
    }

    pub fn sign_out(&mut self, cx: &mut Context<Self>) {
        if let Some(login) = self.login().cloned() {
            let client = self.client();
            cx.background_spawn(async move {
                let _ = client.delete_key(&login.key.id).await;
                let _ = client.sign_out().await;
            })
            .detach();
            self.forget(None, cx);
        }
    }

    /// 清掉这台电脑上的登录。
    fn forget(&mut self, reason: Option<SharedString>, cx: &mut Context<Self>) {
        // 以前地址下的也删掉，不然下次打开又会登录回来。
        let entries: Vec<_> = std::iter::once(&self.root)
            .chain(&self.former)
            .map(|root| login_entry(root))
            .collect();
        cx.background_spawn(async move {
            for entry in entries {
                let _ = delete_api_key(&entry);
            }
        })
        .detach();
        {
            let mut models = self.models.borrow_mut();
            models.service = None;
            // 记住现在的模型，重新登录后接着用。
            if let Some(config) = models.ready.remove(&Provider::Nova) {
                self.model = Some(config.model().into());
            }
            models.available.remove(&Provider::Nova);
        }
        self.state = State::SignedOut;
        (self.info, self.invites, self.inbox) = (None, None, Vec::new());
        self.poll(cx);
        cx.emit(AccountEvent::SignedOut(reason));
        cx.notify();
    }

    // ---- 充值 ----

    pub fn top_ups(&self) -> impl Future<Output = Result<TopUps, AccountError>> + use<> {
        let client = self.client();
        async move { client.top_ups().await }
    }

    pub fn top_up(
        &self,
        amount: i64,
    ) -> impl Future<Output = Result<String, AccountError>> + use<> {
        let client = self.client();
        async move { client.top_up(amount).await }
    }

    /// 在浏览器里打开充值或付款的网页，接下来查余额查得勤一些。
    pub fn open_payment(&mut self, url: &str, cx: &mut Context<Self>) {
        if url.starts_with("https://") {
            cx.open_url(url);
            self.paying_until = Some(Instant::now() + PAYING);
            self.poll(cx);
        }
    }

    // ---- 邀请 ----

    pub fn invites(&self) -> Option<&Invites> {
        self.invites.as_ref()
    }

    /// 查不到时不显示这一块，不打扰用户。
    pub fn load_invites(&self, cx: &mut Context<Self>) {
        let Some(login) = self.login() else { return };
        let (client, token) = (self.client(), login.token.clone());
        cx.spawn(async move |this, cx| {
            let Ok(invites) = client.invites().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                // 等待时可能换了账号。
                if this.login().is_some_and(|login| login.token == token) {
                    this.invites = Some(invites);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn enter_invite(
        &self,
        code: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), AccountError>> {
        let client = self.client();
        cx.spawn(async move |this, cx| {
            client.enter_invite(&code).await?;
            let _ = this.update(cx, |this, cx| {
                if let Some(invites) = &mut this.invites {
                    invites.can_enter = false;
                }
                cx.notify();
            });
            Ok(())
        })
    }

    // ---- 关联已有账号 ----

    pub fn link(
        &self,
        username: String,
        password: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<Link, AccountError>> {
        let client = self.client();
        cx.spawn(async move |this, cx| {
            let link = client.link(&username, &password).await?;
            if link == Link::Done {
                let _ = this.update(cx, |this, cx| this.linked(cx));
            }
            Ok(link)
        })
    }

    pub fn link_verify(
        &self,
        ticket: String,
        code: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), AccountError>> {
        let client = self.client();
        cx.spawn(async move |this, cx| {
            client.link_verify(&ticket, &code).await?;
            let _ = this.update(cx, |this, cx| this.linked(cx));
            Ok(())
        })
    }

    /// 余额和能用的模型都换成那个账号的，重新查询。
    fn linked(&mut self, cx: &mut Context<Self>) {
        self.info = None;
        self.models.borrow_mut().available.remove(&Provider::Nova);
        self.poll(cx);
        cx.notify();
    }

    // ---- 定时查询 ----

    /// 马上查一次，之后定时查。
    pub fn poll(&mut self, cx: &mut Context<Self>) {
        self.polling = Some(cx.spawn(async move |this, cx| {
            let mut round = 0;
            loop {
                let Ok((client, signed_in)) =
                    this.read_with(cx, |this, _| (this.client(), this.login().is_some()))
                else {
                    return;
                };
                if signed_in {
                    let info = client.account().await;
                    let refresh = round % MODELS_EVERY == 0;
                    let lookup = this.update(cx, |this, cx| this.set_info(info, refresh, cx));
                    let Ok(lookup) = lookup else {
                        return;
                    };
                    if let Some(lookup) = lookup {
                        // 查不到时下次再试。
                        if let Ok(names) = lookup.await {
                            let _ = this.update(cx, |this, cx| this.set_models(names, cx));
                        }
                    }
                }
                if round % INBOX_EVERY == 0
                    && let Ok(items) = client.inbox().await
                {
                    let _ = this.update(cx, |this, cx| {
                        this.inbox = items;
                        cx.notify();
                    });
                }
                round += 1;
                let Ok(wait) = this.read_with(cx, |this, _| this.poll_wait()) else {
                    return;
                };
                cx.background_executor().timer(wait).await;
            }
        }));
    }

    fn poll_wait(&self) -> Duration {
        let state = self.info.as_ref().map(|info| info.state);
        if state == Some(AccountState::Preparing) {
            return POLL_PREPARING;
        }
        match self.paying_until {
            Some(until) if Instant::now() < until => POLL_PAYING,
            _ => POLL,
        }
    }

    /// 返回要接着做的模型查询。
    fn set_info(
        &mut self,
        info: Result<AccountInfo, AccountError>,
        refresh: bool,
        cx: &mut Context<Self>,
    ) -> Option<impl Future<Output = Result<ModelList, nova_providers::RequestError>> + use<>> {
        match info {
            Ok(info) => self.info = Some(info),
            Err(error) if error.signed_out() => {
                self.forget(Some(error.message.into()), cx);
                return None;
            }
            // 暂时连不上时保留上次的余额。
            Err(_) => {}
        }
        cx.notify();
        let ready = self.info.as_ref()?.state == AccountState::Ready;
        let known = self.models.borrow().available.contains_key(&Provider::Nova);
        if !ready || known && !refresh {
            return None;
        }
        let (url, key) = (format!("{}/v1", self.root), self.login()?.key.key.clone());
        let direct = self.direct;
        Some(async move { list_models(Provider::Nova.protocol(), &url, &key, direct).await })
    }

    /// 上次选的模型还能用就不变，否则换成最新的一个。
    fn set_models(&mut self, list: ModelList, cx: &mut Context<Self>) {
        let names = &list.chat;
        let current = {
            let models = self.models.borrow();
            let config = models.ready.get(&Provider::Nova);
            config.map(|config| config.model().to_string())
        };
        let current = current.or_else(|| self.model.clone());
        let model = current
            .filter(|model| names.contains(model))
            .or_else(|| names.first().cloned());
        match model {
            Some(model) => self.use_model(&model),
            None => drop(self.models.borrow_mut().ready.remove(&Provider::Nova)),
        }
        self.models
            .borrow_mut()
            .available
            .insert(Provider::Nova, list);
        cx.emit(AccountEvent::Models);
        cx.notify();
    }

    fn use_model(&mut self, model: &str) {
        self.model = Some(model.into());
        let Some(login) = self.login() else { return };
        let url = format!("{}/v1", self.root);
        let key = &login.key.key;
        if let Ok(config) = ProviderConfig::new(Provider::Nova.protocol(), &url, model, key) {
            let config = config.with_direct(self.direct);
            self.models
                .borrow_mut()
                .ready
                .insert(Provider::Nova, config);
        }
    }

    // ---- 消息 ----

    /// 界面上先标成已读，再告诉服务。没存上时，下次查询会恢复成未读。
    pub fn mark_read(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        if self.login().is_none() || ids.is_empty() {
            return;
        }
        for item in self.inbox.iter_mut().filter(|i| ids.contains(&i.id)) {
            item.read = true;
        }
        let client = self.client();
        cx.background_spawn(async move {
            let _ = client.mark_read(&ids).await;
        })
        .detach();
        cx.notify();
    }
}

#[cfg(test)]
pub mod tests {
    use std::{
        cell::RefCell,
        collections::HashMap,
        io::{BufRead as _, BufReader, Read as _, Write as _},
        net::TcpListener,
        sync::{Arc, Mutex},
        time::Duration,
    };

    use gpui_kit::TestAppContext;
    use nova_providers::Balance;
    use nova_store::Store;

    use super::{Account, get, init_at, money, saved_login, service_root, service_roots};
    use crate::model::{Provider, SharedModels};

    /// 假的账号服务，记下收到的请求。会话被它作废后，所有请求都说登录已失效。
    pub struct FakeService {
        pub root: String,
        pub requests: Arc<Mutex<Vec<String>>>,
        pub revoked: Arc<Mutex<bool>>,
    }

    impl FakeService {
        pub fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let root = format!("http://{}", listener.local_addr().unwrap());
            let requests: Arc<Mutex<Vec<String>>> = Arc::default();
            let revoked: Arc<Mutex<bool>> = Arc::default();
            let (log, gone) = (requests.clone(), revoked.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let mut stream = stream.unwrap();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let (mut head, mut length, mut signed_in) = (String::new(), 0, false);
                    reader.read_line(&mut head).unwrap();
                    loop {
                        let mut line = String::new();
                        reader.read_line(&mut line).unwrap();
                        let line = line.trim().to_lowercase();
                        if let Some(value) = line.strip_prefix("content-length:") {
                            length = value.trim().parse().unwrap();
                        }
                        signed_in |= line.starts_with("authorization:");
                        if line.is_empty() {
                            break;
                        }
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    let route = head.rsplit_once(' ').unwrap().0.to_string();
                    let (status, reply) = match route.as_str() {
                        _ if signed_in && *gone.lock().unwrap() => (
                            401,
                            r#"{"error":{"code":"signed_out","message":"登录已失效"}}"#,
                        ),
                        "POST /api/auth/verify" => (200, r#"{"token":"t","created":true}"#),
                        "POST /api/keys" => (201, r#"{"id":"k","key":"nova_sk_test"}"#),
                        "GET /api/account" => (
                            200,
                            r#"{"state":"ready","linked_username":null,
                                "balance":{"amount":12.5,"unit":"$"},"can_top_up":true}"#,
                        ),
                        "GET /api/account/topup" => (
                            200,
                            r#"{"page":null,"amounts":[
                                {"amount":10,"credit":{"amount":10,"unit":"$"}},
                                {"amount":50,"credit":{"amount":50,"unit":"$"}}]}"#,
                        ),
                        "POST /api/account/topup" => {
                            (200, r#"{"url":"https://nova.invalid/pay/T"}"#)
                        }
                        "GET /api/invite" => (
                            200,
                            r#"{"code":"ABCD2345","link":"https://nova.invalid/i/ABCD2345",
                                "offer":{"spend":10,"inviter_reward":2,"invitee_reward":1.5,
                                "unit":"$","max_rewards":50},"invited":3,
                                "earned":[{"amount":2,"unit":"$"}],"friends":[],
                                "can_enter":true}"#,
                        ),
                        "POST /api/invite/enter" => (200, r#"{"entered":true}"#),
                        "GET /v1/models" => (200, r#"{"data":[{"id":"gpt-5"},{"id":"gpt-4"}]}"#),
                        "GET /api/inbox" => (
                            200,
                            r#"{"unread":1,"items":[{"id":"n","kind":"announcement",
                                "level":"info","title":"新","body":"","link":null,
                                "at":0,"read":false}]}"#,
                        ),
                        "GET /api/announcements" => (200, r#"{"items":[]}"#),
                        _ => (200, "null"),
                    };
                    log.lock().unwrap().push(route);
                    write!(
                        stream,
                        "HTTP/1.1 {status} X\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{reply}",
                        reply.len()
                    )
                    .unwrap();
                }
            });
            Self {
                root,
                requests,
                revoked,
            }
        }

        pub fn received(&self, route: &str) -> bool {
            self.requests.lock().unwrap().iter().any(|r| r == route)
        }
    }

    /// 网络在真实线程上，等到条件成立为止。
    pub fn wait(cx: &mut TestAppContext, mut done: impl FnMut(&mut TestAppContext) -> bool) {
        for _ in 0..300 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("等待超时");
    }

    pub fn start(
        service: &FakeService,
        store: Store,
        models: SharedModels,
        cx: &mut TestAppContext,
    ) -> gpui_kit::Entity<Account> {
        cx.executor().allow_parking();
        cx.update(|cx| init_at(service.root.clone(), Vec::new(), store, models, cx));
        let account = cx.update(|cx| get(cx).unwrap());
        wait(cx, |cx| account.read_with(cx, |a, _| !a.is_loading()));
        account
    }

    pub fn sign_in(account: &gpui_kit::Entity<Account>, cx: &mut TestAppContext) {
        let signing = account.update(cx, |account, cx| {
            account.sign_in(" Ming@Example.com ".into(), "123456".into(), None, cx)
        });
        signing.detach();
        wait(cx, |cx| {
            account.read_with(cx, |a, _| a.balance().is_some() && a.unread() == 1)
        });
    }

    #[gpui_kit::test]
    fn signing_in_sets_up_the_models(cx: &mut TestAppContext) {
        let service = FakeService::start();
        let models = SharedModels::default();
        let account = start(&service, Store::in_memory().unwrap(), models.clone(), cx);
        account.read_with(cx, |a, _| assert_eq!((a.name(), a.unread()), (None, 0)));

        sign_in(&account, cx);
        wait(cx, |_| {
            models.borrow().available.contains_key(&Provider::Nova)
        });
        account.read_with(cx, |a, _| {
            assert_eq!(a.name(), Some("ming"));
            assert_eq!(a.balance().as_deref(), Some("$12.50"));
        });
        assert_eq!(models.borrow().ready[&Provider::Nova].model(), "gpt-5");
        let gateway = models
            .borrow()
            .agent_gateway(nova_agents::AgentKind::Claude)
            .unwrap();
        assert_eq!(
            (gateway.url, gateway.key),
            (service.root.clone(), "nova_sk_test".into())
        );

        account.update(cx, |a, cx| a.mark_read(vec!["n".into()], cx));
        account.read_with(cx, |a, _| assert_eq!(a.unread(), 0));

        account.update(cx, |a, cx| a.sign_out(cx));
        assert!(
            models.borrow().ready.is_empty()
                && models
                    .borrow()
                    .agent_gateway(nova_agents::AgentKind::Claude)
                    .is_none()
        );
        wait(cx, |_| service.received("POST /api/auth/logout"));
        assert!(
            service.received("DELETE /api/keys/k"),
            "这台电脑的密钥也要作废"
        );
    }

    #[gpui_kit::test]
    fn notices_when_the_session_ends(cx: &mut TestAppContext) {
        let service = FakeService::start();
        let models = SharedModels::default();
        let account = start(&service, Store::in_memory().unwrap(), models.clone(), cx);
        sign_in(&account, cx);
        *service.revoked.lock().unwrap() = true;
        account.update(cx, |a, cx| a.poll(cx));
        wait(cx, |cx| account.read_with(cx, |a, _| a.email().is_none()));
        assert!(models.borrow().service.is_none());
    }

    #[test]
    fn a_new_address_keeps_the_login() {
        let (root, former) =
            service_roots(" https://new.invalid/v1 https://old.invalid/ https://older.invalid")
                .unwrap();
        assert_eq!(root, "https://new.invalid");
        assert_eq!(former, ["https://old.invalid", "https://older.invalid"]);
        assert!(service_roots(" ").is_none());

        let login = r#"{"email":"a@b.invalid","token":"t","key":{"id":"k","key":"s"}}"#;
        let saved = RefCell::new(HashMap::from([(
            "account:https://older.invalid".to_string(),
            login.to_string(),
        )]));
        let read = |can_save: bool| {
            saved_login(
                &root,
                &former,
                |entry| saved.borrow().get(entry).cloned(),
                |entry, login| {
                    if can_save {
                        saved.borrow_mut().insert(entry.into(), login.into());
                    }
                    can_save
                },
                |entry| drop(saved.borrow_mut().remove(entry)),
            )
            .map(|login| login.token)
        };
        // 存不上时旧的还在，这次也能用。
        assert_eq!(read(false).as_deref(), Some("t"));
        assert!(saved.borrow().contains_key("account:https://older.invalid"));
        assert_eq!(read(true).as_deref(), Some("t"));
        assert_eq!(
            saved.borrow().keys().collect::<Vec<_>>(),
            ["account:https://new.invalid"]
        );
        assert_eq!(read(true).as_deref(), Some("t"));
    }

    #[test]
    fn cleans_the_address_and_shows_money() {
        for url in ["https://a.invalid", " https://a.invalid/v1/ "] {
            assert_eq!(service_root(url), "https://a.invalid");
        }
        let show = |amount, unit: &str| {
            money(&Balance {
                amount,
                unit: unit.into(),
            })
        };
        assert_eq!(show(-0.5, "$"), "-$0.50");
        assert_eq!(show(1234.4, ""), "1234 点");
    }
}
