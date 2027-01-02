//! Nova 账号服务的接口：登录、余额、关联已有账号、消息。

use std::{collections::HashMap, time::Duration};

use nova_core::tr;
use reqwest::{Method, header};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{
    http::{Protocol, endpoint, runtime, unreadable},
    route::{RequestError, Route},
};

const TIMEOUT: Duration = Duration::from_secs(40);
/// 要下载地址时不能让安装等太久，问不到就去官网下载。
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountError {
    /// 服务给出的错误代码。没有连上服务时为空。
    pub code: String,
    /// 可以直接显示给用户的说明。
    pub message: String,
    /// 问题出在系统代理，改为直连可能有用。
    pub proxy: bool,
}

impl AccountError {
    /// 还没发给服务就发现填得不对。
    pub fn unfilled(message: &str) -> Self {
        Self {
            code: String::new(),
            message: message.into(),
            proxy: false,
        }
    }

    /// 登录已失效或账号被停用，要重新登录。
    pub fn signed_out(&self) -> bool {
        matches!(self.code.as_str(), "signed_out" | "account_disabled")
    }
}

impl From<RequestError> for AccountError {
    fn from(error: RequestError) -> Self {
        Self {
            code: String::new(),
            message: error.reason,
            proxy: error.proxy,
        }
    }
}

type Result<T> = std::result::Result<T, AccountError>;

#[derive(Deserialize)]
pub struct SignedIn {
    pub token: String,
    /// 这次刚注册。
    pub created: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NovaKey {
    pub id: String,
    pub key: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountState {
    /// 刚注册，还要等几秒。
    Preparing,
    Ready,
    /// 关联的账号连接失效，要重新关联。
    Relink,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Balance {
    pub amount: f64,
    /// 货币符号。为空表示按用量单位计算。
    pub unit: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AccountInfo {
    pub state: AccountState,
    pub linked_username: Option<String>,
    pub balance: Option<Balance>,
    #[serde(default)]
    pub can_top_up: bool,
}

/// 怎么充值。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TopUps {
    /// 关联的账号要在浏览器里打开的充值页，这时没有金额可选。
    pub page: Option<String>,
    pub amounts: Vec<TopUp>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TopUp {
    /// 下单时用的数。
    pub amount: i64,
    /// 会到账多少。
    pub credit: Balance,
}

/// 关联已有账号的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    Done,
    /// 那个账号开了两步验证，带着它再提交验证码。
    NeedsCode(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Important,
    Urgent,
    #[serde(other)]
    Info,
}

/// 一条公告或个人消息。内容是纯文本，不能当作 Markdown 显示，正文里的网址也不能点。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct InboxItem {
    pub id: String,
    pub kind: String,
    pub level: Level,
    pub title: String,
    pub body: String,
    pub link: Option<String>,
    /// Unix 时间，单位秒。
    pub at: i64,
    pub read: bool,
}

impl InboxItem {
    pub fn is_announcement(&self) -> bool {
        self.kind == "announcement"
    }
}

/// 现在的邀请奖励，金额的单位都是 `unit`。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct InviteOffer {
    /// 朋友要花到这么多，双方才有奖励。
    pub spend: f64,
    pub inviter_reward: f64,
    pub invitee_reward: f64,
    pub unit: String,
    /// 一个人最多拿几次。
    pub max_rewards: u32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Invites {
    pub code: String,
    /// 发给朋友的网页。
    pub link: Option<String>,
    /// 没有奖励时为空。
    pub offer: Option<InviteOffer>,
    pub invited: u32,
    /// 已经到账的，每种货币一项。
    pub earned: Vec<Balance>,
    /// 刚注册不久，还能补填邀请码。
    pub can_enter: bool,
}

/// 安装包的临时下载地址。里面带着签名，不要写进日志或错误提示。
#[derive(Clone, PartialEq, Eq)]
pub struct Download {
    pub url: String,
    /// Unix 时间，单位秒。
    pub expires_at: i64,
}

/// 为什么没有临时地址。都应该改去官网下载。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoDownload {
    SignedOut,
    /// 没有余额，也没有可用的订阅。
    NoCredit,
    /// 服务不提供这个文件，多半是调用的地方写错了。
    BadFile,
    Unavailable,
}

/// 连接账号服务。没有登录时只能登录和看公告。
#[derive(Clone)]
pub struct AccountClient {
    root: String,
    token: Option<String>,
    direct: bool,
}

impl AccountClient {
    /// `root` 是服务的根地址，不带 `/v1`。
    pub fn new(root: &str, token: Option<String>, direct: bool) -> Self {
        Self {
            root: root.into(),
            token,
            direct,
        }
    }

    async fn call<T: DeserializeOwned + Send + 'static>(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<T> {
        let url = endpoint(Protocol::OpenAi, &self.root, path)
            .map_err(|error| RequestError::from(error.to_string()))?;
        let (token, direct) = (self.token.clone(), self.direct);
        let request = async move {
            let route = Route::to(&url, direct).map_err(RequestError::from)?;
            let mut request = route
                .client
                .request(method, url)
                .timeout(TIMEOUT)
                .header(header::ACCEPT_LANGUAGE, tr("zh", "en"));
            if let Some(token) = token {
                request = request.bearer_auth(token);
            }
            if let Some(body) = body {
                request = request.json(&body);
            }
            let response = match request.send().await {
                Ok(response) => response,
                Err(error) => return Err(route.explain(error).await.into()),
            };
            let ok = response.status().is_success();
            let bytes = match response.bytes().await {
                Ok(bytes) => bytes,
                Err(error) => return Err(route.explain(error).await.into()),
            };
            if ok {
                // 没有内容的回答当作 `null`。
                let body: &[u8] = if bytes.is_empty() { b"null" } else { &bytes };
                serde_json::from_slice(body).map_err(|_| RequestError::from(unreadable()).into())
            } else {
                Err(problem(&bytes))
            }
        };
        runtime()
            .spawn(request)
            .await
            .unwrap_or_else(|_| Err(RequestError::from(unreadable()).into()))
    }

    /// 把验证码发到邮箱。注册和登录都从这里开始。
    pub async fn send_code(&self, email: &str) -> Result<()> {
        let body = json!({"email": email});
        let _: Value = self
            .call(Method::POST, "/api/auth/code", Some(body))
            .await?;
        Ok(())
    }

    /// 用验证码登录，没有注册过的邮箱会自动注册。
    /// 邀请码只在注册时有用，已经注册过的会忽略它。
    pub async fn verify(&self, email: &str, code: &str, invite: Option<&str>) -> Result<SignedIn> {
        let mut body = json!({"email": email, "code": code, "device": std::env::consts::OS});
        if let Some(invite) = invite {
            body["invite"] = invite.into();
        }
        self.call(Method::POST, "/api/auth/verify", Some(body))
            .await
    }

    pub async fn sign_out(&self) -> Result<()> {
        self.call(Method::POST, "/api/auth/logout", None).await
    }

    /// 建一把调用模型用的密钥。完整内容只在这时能拿到。
    pub async fn create_key(&self, name: &str) -> Result<NovaKey> {
        let body = json!({"name": name});
        self.call(Method::POST, "/api/keys", Some(body)).await
    }

    pub async fn delete_key(&self, id: &str) -> Result<()> {
        self.call(Method::DELETE, &format!("/api/keys/{id}"), None)
            .await
    }

    pub async fn account(&self) -> Result<AccountInfo> {
        self.call(Method::GET, "/api/account", None).await
    }

    pub async fn link(&self, username: &str, password: &str) -> Result<Link> {
        #[derive(Deserialize)]
        struct Reply {
            ticket: Option<String>,
        }
        let body = json!({"username": username, "password": password});
        let reply: Reply = self
            .call(Method::POST, "/api/account/link", Some(body))
            .await?;
        Ok(reply.ticket.map_or(Link::Done, Link::NeedsCode))
    }

    pub async fn link_verify(&self, ticket: &str, code: &str) -> Result<()> {
        let body = json!({"ticket": ticket, "code": code});
        let _: Value = self
            .call(Method::POST, "/api/account/link/verify", Some(body))
            .await?;
        Ok(())
    }

    pub async fn top_ups(&self) -> Result<TopUps> {
        self.call(Method::GET, "/api/account/topup", None).await
    }

    /// 下单，返回付款页的网址。
    pub async fn top_up(&self, amount: i64) -> Result<String> {
        #[derive(Deserialize)]
        struct Reply {
            url: String,
        }
        let body = json!({"amount": amount});
        let reply: Reply = self
            .call(Method::POST, "/api/account/topup", Some(body))
            .await?;
        Ok(reply.url)
    }

    pub async fn invites(&self) -> Result<Invites> {
        self.call(Method::GET, "/api/invite", None).await
    }

    /// 注册时忘了填邀请码，几天内可以补。
    pub async fn enter_invite(&self, code: &str) -> Result<()> {
        let body = json!({"code": code});
        let _: Value = self
            .call(Method::POST, "/api/invite/enter", Some(body))
            .await?;
        Ok(())
    }

    /// 公告和个人消息，新的在前。没有登录时只有公告。
    pub async fn inbox(&self) -> Result<Vec<InboxItem>> {
        #[derive(Deserialize)]
        struct Reply {
            items: Vec<InboxItem>,
        }
        let path = match self.token {
            Some(_) => "/api/inbox",
            None => "/api/announcements",
        };
        let reply: Reply = self.call(Method::GET, path, None).await?;
        Ok(reply.items)
    }

    pub async fn mark_read(&self, ids: &[String]) -> Result<()> {
        let body = json!({"ids": ids});
        self.call(Method::POST, "/api/inbox/read", Some(body)).await
    }

    /// 要一个安装包的临时地址，`key` 是它在存储桶里的位置。
    ///
    /// 会等待回答，只能在后台线程里调用。同一个文件可以重复要。
    pub fn download(&self, key: &str) -> std::result::Result<Download, NoDownload> {
        #[derive(Deserialize)]
        struct Reply {
            expires_at: i64,
            urls: HashMap<String, String>,
        }
        if self.token.is_none() {
            return Err(NoDownload::SignedOut);
        }
        let body = json!({"keys": [key]});
        let request = self.call::<Reply>(Method::POST, "/api/downloads", Some(body));
        let reply =
            runtime().block_on(async { tokio::time::timeout(DOWNLOAD_TIMEOUT, request).await });
        let mut reply = match reply {
            Ok(Ok(reply)) => reply,
            Ok(Err(error)) => {
                return Err(match error.code.as_str() {
                    "signed_out" | "account_disabled" => NoDownload::SignedOut,
                    "insufficient_balance" => NoDownload::NoCredit,
                    "bad_request" => NoDownload::BadFile,
                    _ => NoDownload::Unavailable,
                });
            }
            Err(_) => return Err(NoDownload::Unavailable),
        };
        let url = reply.urls.remove(key).ok_or(NoDownload::Unavailable)?;
        Ok(Download {
            url,
            expires_at: reply.expires_at,
        })
    }
}

fn problem(body: &[u8]) -> AccountError {
    #[derive(Deserialize)]
    struct Problem {
        code: String,
        message: String,
    }
    #[derive(Deserialize)]
    struct Reply {
        error: Problem,
    }
    match serde_json::from_slice::<Reply>(body) {
        Ok(Reply { error }) => AccountError {
            code: error.code,
            message: error.message,
            proxy: false,
        },
        Err(_) => RequestError::from(tr(
            "账号服务暂时不可用，请稍后再试",
            "The account service is not available. Try again later",
        ))
        .into(),
    }
}

#[cfg(test)]
mod tests {
    use futures_executor::block_on;

    use super::*;
    use crate::http::tests::serve_once;

    /// 测试服务的地址带 `/v1/`，这里只要根地址。
    fn client(status: &str, body: &str) -> (AccountClient, std::sync::mpsc::Receiver<String>) {
        let (url, requests) = serve_once(status, body);
        let root = url.trim_end_matches("/v1/");
        (AccountClient::new(root, Some("t".into()), false), requests)
    }

    #[test]
    fn reads_the_account_and_sends_the_session() {
        let (client, requests) = client(
            "200 OK",
            r#"{"state":"ready","linked_username":null,"balance":{"amount":1.5,"unit":"$"}}"#,
        );
        let info = block_on(client.account()).unwrap();
        assert_eq!(info.state, AccountState::Ready);
        assert_eq!(info.balance.unwrap().amount, 1.5);
        let request = requests.recv().unwrap().to_lowercase();
        assert!(request.starts_with("get /api/account "), "{request}");
        assert!(request.contains("authorization: bearer t\r\n"), "{request}");
    }

    #[test]
    fn accepts_empty_replies_and_explains_problems() {
        let (ok, _requests) = client("204 No Content", "");
        assert_eq!(block_on(ok.sign_out()), Ok(()));
        let (gone, _requests) = client(
            "401 Unauthorized",
            r#"{"error":{"code":"signed_out","message":"登录已失效"}}"#,
        );
        let error = block_on(gone.account()).unwrap_err();
        assert!(error.signed_out() && error.message == "登录已失效");
        // 服务前面的网关出错时，返回的是网页。
        let (broken, _requests) = client("502 Bad Gateway", "<html>");
        let error = block_on(broken.account()).unwrap_err();
        assert!(!error.signed_out() && error.message.contains("暂时不可用"));
    }

    #[test]
    fn asks_for_the_second_step_when_linking() {
        let (client, _requests) = client("200 OK", r#"{"linked":false,"ticket":"x"}"#);
        let link = block_on(client.link("u", "p"));
        assert_eq!(link, Ok(Link::NeedsCode("x".into())));
    }

    #[test]
    fn asks_for_a_download_address() {
        let (ok, requests) = client(
            "200 OK",
            r#"{"expires_at":9,"urls":{"a/b.exe":"https://files.test/a/b.exe?sign"}}"#,
        );
        let download = ok.download("a/b.exe").ok().unwrap();
        assert_eq!(download.url, "https://files.test/a/b.exe?sign");
        assert_eq!(download.expires_at, 9);
        let request = requests.recv().unwrap();
        assert!(request.starts_with("POST /api/downloads "), "{request}");

        for (status, code, wanted) in [
            ("401 Unauthorized", "signed_out", NoDownload::SignedOut),
            (
                "402 Payment Required",
                "insufficient_balance",
                NoDownload::NoCredit,
            ),
            ("400 Bad Request", "bad_request", NoDownload::BadFile),
            ("404 Not Found", "not_found", NoDownload::Unavailable),
        ] {
            let body = format!(r#"{{"error":{{"code":"{code}","message":"x"}}}}"#);
            let (client, _requests) = client(status, &body);
            assert_eq!(client.download("a/b.exe").err(), Some(wanted));
        }
        // 没有登录时不发请求。
        let nobody = AccountClient::new("http://127.0.0.1:9", None, true);
        assert_eq!(nobody.download("a").err(), Some(NoDownload::SignedOut));
    }
}
