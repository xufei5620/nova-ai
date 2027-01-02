//! 收信。只用不改动邮箱的命令：看过的信不会变成已读，更不会删除或移动。

use std::time::Duration;

use async_imap::{Session, error::Error};
use futures_util::TryStreamExt as _;
use mail_parser::{Message, MessageParser};
use nova_core::tr;
use tokio::time::timeout;

use crate::{
    Account,
    connect::{Line, connect},
};

const LIMIT: Duration = Duration::from_secs(60);
/// 从最近的这么多封里挑。
const MAX_SCAN: usize = 300;
/// 一封信只取前面这么多，再往后都是附件。
const MAX_BYTES: u32 = 3_000_000;
const MAX_TEXT: usize = 20_000;

/// 邮件列表里的一行。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    pub id: u32,
    pub from: String,
    pub subject: String,
    pub date: String,
    pub unread: bool,
    pub answered: bool,
    /// 群发的：广告、通知和订阅。
    pub bulk: bool,
}

/// 一封信。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Letter {
    pub from: String,
    pub from_address: String,
    /// 回信该寄到哪里。对方可以指定和发件人不同的地址。
    pub reply_to: String,
    pub to: String,
    pub subject: String,
    pub date: String,
    pub text: String,
    pub attachments: Vec<String>,
    pub message_id: String,
    pub references: Vec<String>,
}

/// 列邮件时的条件。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub days: u32,
    pub unread: bool,
    pub unanswered: bool,
    /// 发件人或标题里要有的字。
    pub words: String,
    pub limit: usize,
}

fn explain(error: Error) -> String {
    match error {
        Error::No(reason) | Error::Bad(reason) => format!(
            "{}: {reason}",
            tr("邮箱拒绝了这个操作", "The mail server refused")
        ),
        _ => tr(
            "和邮箱的连接中断，请再试一次",
            "The connection to the mailbox was lost. Try again",
        )
        .into(),
    }
}

async fn limited<T>(work: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    timeout(LIMIT, work).await.unwrap_or_else(|_| {
        Err(tr("邮箱太久没有回应", "The mailbox took too long to answer").into())
    })
}

async fn open(account: &Account, password: &str) -> Result<Session<Line>, String> {
    let line = connect(&account.imap_host, account.imap_port, !account.plain).await?;
    let mut client = async_imap::Client::new(line);
    let greeting = client.read_response().await;
    if !matches!(greeting, Ok(Some(_))) {
        return Err(explain(Error::ConnectionLost));
    }
    let mut session = client
        .login(&account.address, password)
        .await
        .map_err(|(error, _)| match error {
            Error::No(_) | Error::Bad(_) => tr(
                "邮箱没有接受这个地址和密码。这里要填授权码或应用专用密码，不是登录密码；也请确认已经打开 IMAP 服务",
                "The mailbox did not accept this address and password. Use an app password, not your normal one, and make sure IMAP is turned on",
            )
            .to_string(),
            Error::Validate(_) => tr("密码里有不能用的字符", "The password contains characters that cannot be used").into(),
            error => explain(error),
        })?;
    // 网易的邮箱要先报上名字，否则后面什么都不给看。
    let named = session.capabilities().await.map_err(explain)?;
    if named.has_str("ID") {
        let _ = session
            .id([
                ("name", Some("Nova")),
                ("version", Some("1")),
                ("vendor", Some("Nova")),
            ])
            .await;
    }
    session.examine("INBOX").await.map_err(explain)?;
    Ok(session)
}

/// 试一下能不能登录。
pub async fn check(account: &Account, password: &str) -> Result<(), String> {
    limited(async {
        let mut session = open(account, password).await?;
        let _ = session.logout().await;
        Ok(())
    })
    .await
}

/// 列出收件箱里最近的邮件，新的在前。
pub async fn list(
    account: &Account,
    password: &str,
    filter: &Filter,
) -> Result<Vec<Summary>, String> {
    limited(async {
        let mut session = open(account, password).await?;
        let since = jiff::ZonedDateTime::now()
            .checked_sub(jiff::Span::new().days(i64::from(filter.days)))
            .map_err(|e| e.to_string())?;
        let mut query = format!("SINCE {}", since.strftime("%-d-%b-%Y"));
        if filter.unread {
            query.push_str(" UNSEEN");
        }
        if filter.unanswered {
            query.push_str(" UNANSWERED");
        }
        let found = session.uid_search(query).await.map_err(explain)?;
        let mut ids: Vec<u32> = found.into_iter().collect();
        ids.sort_unstable_by(|a, b| b.cmp(a));
        ids.truncate(MAX_SCAN);
        let mut letters = Vec::new();
        // 有的邮箱对中文的搜索不管用，所以取回来自己找。
        for chunk in ids.chunks(50) {
            let set: Vec<_> = chunk.iter().map(u32::to_string).collect();
            let fields = "(UID FLAGS BODY.PEEK[HEADER])";
            let fetched = session.uid_fetch(set.join(","), fields).await;
            let fetched: Vec<_> = fetched
                .map_err(explain)?
                .try_collect()
                .await
                .map_err(explain)?;
            for mail in &fetched {
                let (Some(id), Some(head)) = (mail.uid, mail.header()) else {
                    continue;
                };
                let flags: Vec<_> = mail.flags().collect();
                let has = |flag| flags.contains(&flag);
                let Some(head) = MessageParser::default().parse_headers(head) else {
                    continue;
                };
                let summary = Summary {
                    id,
                    unread: !has(async_imap::types::Flag::Seen),
                    answered: has(async_imap::types::Flag::Answered),
                    ..summary(&head)
                };
                let words = filter.words.to_lowercase();
                let text = format!("{} {}", summary.from, summary.subject).to_lowercase();
                if words.split_whitespace().all(|word| text.contains(word)) {
                    letters.push(summary);
                }
            }
            if letters.len() >= filter.limit {
                break;
            }
        }
        let _ = session.logout().await;
        letters.sort_by_key(|letter| std::cmp::Reverse(letter.id));
        letters.truncate(filter.limit);
        Ok(letters)
    })
    .await
}

/// 读一封信。
pub async fn read(account: &Account, password: &str, id: u32) -> Result<Letter, String> {
    limited(async {
        let mut session = open(account, password).await?;
        let query = format!("(UID BODY.PEEK[]<0.{MAX_BYTES}>)");
        let fetched = session.uid_fetch(id.to_string(), query).await;
        let fetched: Vec<_> = fetched
            .map_err(explain)?
            .try_collect()
            .await
            .map_err(explain)?;
        let _ = session.logout().await;
        let mail = fetched.iter().find(|mail| mail.uid == Some(id));
        mail.and_then(|mail| mail.body())
            .and_then(parse)
            .ok_or_else(|| {
                tr(
                    "没有找到这封信，它可能刚被移走",
                    "This mail was not found. It may have been moved",
                )
                .into()
            })
    })
    .await
}

fn summary(head: &Message) -> Summary {
    let (name, address) = sender(head);
    Summary {
        from: person(&name, &address),
        subject: line(head.subject().unwrap_or_default()),
        date: date(head),
        bulk: head.headers().contains("List-Unsubscribe") || head.headers().contains("List-Id"),
        ..Summary::default()
    }
}

fn sender(mail: &Message) -> (String, String) {
    let from = mail.from().and_then(|from| from.first());
    from.map_or_else(Default::default, |from| {
        (
            line(from.name().unwrap_or_default()),
            line(from.address().unwrap_or_default()),
        )
    })
}

fn person(name: &str, address: &str) -> String {
    match name.is_empty() {
        true => address.into(),
        false => format!("{name} <{address}>"),
    }
}

/// 标题和名字里的换行会让模型误会，也会弄乱发出去的信。
fn line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn date(mail: &Message) -> String {
    let date = mail.date().map(|date| date.to_timestamp());
    let date = date.and_then(|seconds| jiff::Timestamp::from_second(seconds).ok());
    date.map_or_else(String::new, |date| {
        let local = date.to_zoned_datetime(jiff::tz::TimeZone::system());
        local.strftime("%Y-%m-%d %H:%M").to_string()
    })
}

fn parse(raw: &[u8]) -> Option<Letter> {
    let mail = MessageParser::default().parse(raw)?;
    let (name, address) = sender(&mail);
    let reply_to = mail.reply_to().and_then(|to| to.first());
    let reply_to = reply_to.and_then(|to| to.address()).map(line);
    let to = mail.to().map(|to| {
        let to = to.mailboxes().filter_map(|to| to.address().map(line));
        to.collect::<Vec<_>>().join(", ")
    });
    let text: Vec<_> = mail.text_bodies().map(|text| text.into_owned()).collect();
    let text = text.join("\n\n");
    let references = mail.headers().references();
    Some(Letter {
        from: person(&name, &address),
        reply_to: reply_to.unwrap_or_else(|| address.clone()),
        from_address: address,
        to: to.unwrap_or_default(),
        subject: line(mail.subject().unwrap_or_default()),
        date: date(&mail),
        text: match text.char_indices().nth(MAX_TEXT) {
            Some((end, _)) => format!("{}…", &text[..end]),
            None => text.trim().into(),
        },
        attachments: mail
            .attachments()
            .map(|part| line(part.attachment_name().unwrap_or("?")))
            .collect(),
        message_id: line(mail.headers().message_id().unwrap_or_default()),
        references: references.map_or_else(Vec::new, |ids| ids.iter().map(line).collect()),
    })
}
