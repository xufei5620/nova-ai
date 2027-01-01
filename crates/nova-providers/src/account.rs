//! Nova 账号服务的接口：登录、余额、关联已有账号、消息。

use std::time::Duration;

use nova_core::tr;
use reqwest::{Method, header};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{
    http::{Protocol, endpoint, runtime, unreadable},
    route::{RequestError, Route},
};

const TIMEOUT: Duration = Duration::from_secs(40);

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
    pub async fn verify(&self, email: &str, code: &str) -> Result<SignedIn> {
        let body = json!({"email": email, "code": code, "device": std::env::consts::OS});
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
}
