//! 草稿和发信。发信只由用户点“发送”触发，bot 碰不到这里。

use std::time::Duration;

use lettre::{
    Address,
    message::{Mailbox, Message},
    transport::smtp::{
        authentication::{Credentials, DEFAULT_MECHANISMS},
        client::{AsyncSmtpConnection, TlsParameters},
        extension::ClientId,
    },
};
use nova_core::tr;
use serde::{Deserialize, Serialize};
use tokio::time::timeout;

use crate::{Account, connect::connect};

const LIMIT: Duration = Duration::from_secs(60);

/// bot 写好、等用户决定的信。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Draft {
    /// 用哪个邮箱发。
    pub account: String,
    pub to: Vec<String>,
    pub subject: String,
    pub body: String,
    /// 回的是哪封信，这样对方看到的是同一串往来。
    pub in_reply_to: String,
    pub references: Vec<String>,
    /// 要提醒用户的事，例如回信会寄到另一个地址。
    pub warning: String,
    /// 发出去的时间。有它就不能再发。
    pub sent: Option<String>,
}

impl Draft {
    /// 收件人里写得不对的。
    pub fn bad_address(&self) -> Option<&str> {
        let bad = |to: &&String| to.parse::<Address>().is_err();
        self.to.iter().find(bad).map(String::as_str)
    }

    fn message(&self) -> Result<Message, String> {
        let address = |text: &str| {
            let address = text.trim().parse::<Address>();
            address.map_err(|_| format!("{}: {text}", tr("收件地址不对", "Not a valid address")))
        };
        if self.to.is_empty() {
            return Err(tr("还没有写收件人", "There is no recipient").into());
        }
        let mut builder = Message::builder()
            .from(Mailbox::new(None, address(&self.account)?))
            .subject(self.subject.replace(['\r', '\n'], " "));
        for to in &self.to {
            builder = builder.to(Mailbox::new(None, address(to)?));
        }
        let id = |id: &str| format!("<{}>", id.trim_matches(['<', '>']));
        if !self.in_reply_to.is_empty() {
            let mut references: Vec<_> = self.references.iter().map(|one| id(one)).collect();
            references.push(id(&self.in_reply_to));
            references.dedup();
            builder = builder
                .in_reply_to(id(&self.in_reply_to))
                .references(references.join(" "));
        }
        builder.body(self.body.clone()).map_err(|e| e.to_string())
    }
}

/// 发出去。
pub async fn send(account: &Account, password: &str, draft: &Draft) -> Result<(), String> {
    let message = draft.message()?;
    let work = async {
        let implicit = account.smtp_port != 587;
        let line = connect(
            &account.smtp_host,
            account.smtp_port,
            implicit && !account.plain,
        )
        .await?;
        let hello = ClientId::default();
        let lost = |_| {
            tr(
                "和发信服务器的连接中断，信没有发出去",
                "The connection was lost and the mail was not sent",
            )
            .to_string()
        };
        let mut smtp = AsyncSmtpConnection::connect_with_transport(Box::new(line), &hello)
            .await
            .map_err(lost)?;
        if !implicit && !account.plain {
            let tls = TlsParameters::new(account.smtp_host.clone()).map_err(lost)?;
            // 服务器不肯加密就到此为止，密码不能明着发。
            smtp.starttls(tls, &hello).await.map_err(lost)?;
        }
        let login = Credentials::new(account.address.clone(), password.into());
        smtp.auth(DEFAULT_MECHANISMS, &login).await.map_err(|_| {
            tr(
                "发信服务器没有接受密码。请重新生成授权码，再连接一次邮箱",
                "The server did not accept the password. Create a new app password and connect the mailbox again",
            )
            .to_string()
        })?;
        smtp.send(message.envelope(), &message.formatted())
            .await
            .map_err(|error| {
                format!(
                    "{}: {error}",
                    tr("邮箱没有发出这封信", "The mailbox did not send this mail")
                )
            })?;
        // 已经发出去了，道别失败也不算失败。
        let _ = smtp.quit().await;
        Ok(())
    };
    timeout(LIMIT, work).await.unwrap_or_else(|_| {
        // 不知道对方收没收到，不能说没发出去，否则用户会再发一遍。
        Err(tr(
            "邮箱太久没有回应，不确定有没有发出去。请先看一下“已发送”再决定要不要重发",
            "The server took too long, so it is unclear whether this was sent. Check your Sent folder before trying again",
        )
        .into())
    })
}
