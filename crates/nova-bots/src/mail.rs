//! bot 用邮箱的工具：列出、读和写草稿。没有发送，那要用户点。

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard, PoisonError},
};

use nova_core::{EventSender, Note, NoteKind, SessionEvent, tr};
use nova_mail::{Account, Draft, Filter, Letter};
use nova_providers::Tool;
use serde_json::{Value, json};

/// 卡片的种类：一封等用户决定发不发的信。
pub const MAIL_CARD: &str = "mail";
/// 卡片的种类：还没有连接邮箱，给一个按钮。
pub const CONNECT_CARD: &str = "mail-connect";

/// 卡片的种类：这个对话里看过邮件。不显示，只用来限制以后能打开哪些网址。
pub(crate) const SEEN_CARD: &str = "mail-seen";

pub const LIST: &str = "list_mail";
pub const READ: &str = "read_mail";
pub const DRAFT: &str = "draft_mail";

/// 用户连接好的一个邮箱。
#[derive(Clone)]
pub struct Mailbox {
    pub account: Account,
    pub password: String,
}

/// 一条回复期间用的邮箱。
#[derive(Default)]
pub struct Mail {
    boxes: Vec<Mailbox>,
    /// 用户写过的话（小写），里面出现的地址才算是他给的。
    said: String,
    /// 读过的信。写回信时要用原来的收件人和编号。
    read: Mutex<HashMap<(String, u32), Letter>>,
    drafts: Mutex<usize>,
}

pub fn tools(boxes: &[Mailbox]) -> [Tool; 3] {
    let names: Vec<_> = boxes.iter().map(|one| &one.account.address).collect();
    let account = match names.is_empty() {
        true => json!({ "type": "string" }),
        false => json!({ "type": "string", "enum": names, "description": "Which mailbox" }),
    };
    [
        (
            LIST,
            "List recent mail in the inbox, newest first. Does not mark anything as read.",
            json!({
                "type": "object",
                "properties": {
                    "days": { "type": "integer", "description": "How many days back, 1 to 90" },
                    "unread": { "type": "boolean", "description": "Only unread mail" },
                    "unanswered": { "type": "boolean", "description": "Only mail the user has not replied to" },
                    "words": { "type": "string", "description": "Words that must be in the sender or subject" },
                    "account": account.clone(),
                },
            }),
        ),
        (
            READ,
            "Read one mail in full. Does not mark it as read.",
            json!({
                "type": "object",
                "properties": { "id": { "type": "integer" }, "account": account.clone() },
                "required": ["id"],
            }),
        ),
        (
            DRAFT,
            "Write a draft. It is shown to the user as a card with a send button and is not sent. \
             For a reply give reply_to_id and the recipient is filled in.",
            json!({
                "type": "object",
                "properties": {
                    "reply_to_id": { "type": "integer" },
                    "to": { "type": "array", "items": { "type": "string" }, "description": "Only for new mail: addresses the user gave" },
                    "subject": { "type": "string", "description": "Only for new mail" },
                    "body": { "type": "string", "description": "Plain text" },
                    "account": account,
                },
                "required": ["body"],
            }),
        ),
    ]
}

pub fn describe(name: &str, arguments: &Value) -> String {
    match name {
        LIST => tr("- 看收件箱", "- Looking at the inbox").into(),
        READ => format!("- {} {}", tr("读邮件", "Reading mail"), arguments["id"]),
        _ => String::new(),
    }
}

impl Mail {
    pub fn new(boxes: Vec<Mailbox>, said: String) -> Self {
        Self {
            boxes,
            said: said.to_lowercase(),
            ..Self::default()
        }
    }

    pub async fn call(&self, name: &str, arguments: &Value, tx: &EventSender) -> String {
        let wanted = arguments["account"].as_str().unwrap_or_default();
        let found = self.boxes.iter().find(|one| one.account.address == wanted);
        let Some(mailbox) = found.or(self.boxes.first()) else {
            card(tx, CONNECT_CARD.into(), CONNECT_CARD, String::new());
            return "Error: no mailbox is connected yet. A card with a button to connect one is \
                    shown right below your reply. Ask the user to use it and then ask again."
                .into();
        };
        // 先记下再去看：看到一半停下来，回复里也可能已经有邮件的内容。
        card(tx, SEEN_CARD.into(), SEEN_CARD, String::new());
        let result = match name {
            LIST => self.list(mailbox, arguments).await,
            READ => {
                let id = id(&arguments["id"]).ok_or("the id is missing".to_string());
                match id {
                    Ok(id) => self.letter(mailbox, id).await.map(|letter| show(&letter)),
                    Err(reason) => Err(reason),
                }
            }
            _ => self.draft(mailbox, arguments, tx).await,
        };
        result.unwrap_or_else(|reason| format!("Error: {reason}"))
    }

    async fn list(&self, mailbox: &Mailbox, arguments: &Value) -> Result<String, String> {
        let filter = Filter {
            days: arguments["days"].as_u64().unwrap_or(7).clamp(1, 90) as u32,
            unread: arguments["unread"].as_bool().unwrap_or(false),
            unanswered: arguments["unanswered"].as_bool().unwrap_or(false),
            words: arguments["words"].as_str().unwrap_or_default().into(),
            limit: 60,
        };
        let found = nova_mail::list(&mailbox.account, &mailbox.password, &filter).await?;
        if found.is_empty() {
            return Ok(format!("No mail matches in {}.", mailbox.account.address));
        }
        let mut out = format!("Inbox of {}:", mailbox.account.address);
        for mail in found {
            let flags = [
                (mail.unread, "unread"),
                (mail.answered, "replied"),
                (mail.bulk, "mass mail"),
            ];
            let flags: Vec<_> = flags.iter().filter(|(on, _)| *on).map(|f| f.1).collect();
            out.push_str(&format!(
                "\n- id {} | {} | {} | {} | {}",
                mail.id,
                mail.date,
                mail.from,
                mail.subject,
                flags.join(", ")
            ));
        }
        Ok(out)
    }

    /// 用户写过这个完整的地址。
    fn was_given(&self, address: &str) -> bool {
        let address = address.to_lowercase();
        let part = |c: char| c.is_ascii_alphanumeric() || "._%+-@".contains(c);
        self.said.match_indices(&address).any(|(at, _)| {
            let before = self.said[..at].chars().next_back();
            let mut after = self.said[at + address.len()..].chars();
            // 句子末尾的点不算地址的一部分。
            let after = match after.next() {
                Some('.') => after.next(),
                other => other,
            };
            !before.is_some_and(part) && !after.is_some_and(part)
        })
    }

    fn known(&self) -> MutexGuard<'_, HashMap<(String, u32), Letter>> {
        self.read.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn letter(&self, mailbox: &Mailbox, id: u32) -> Result<Letter, String> {
        let key = (mailbox.account.address.clone(), id);
        if let Some(letter) = self.known().get(&key) {
            return Ok(letter.clone());
        }
        let letter = nova_mail::read(&mailbox.account, &mailbox.password, id).await?;
        self.known().insert(key, letter.clone());
        Ok(letter)
    }

    async fn draft(
        &self,
        mailbox: &Mailbox,
        arguments: &Value,
        tx: &EventSender,
    ) -> Result<String, String> {
        let text = |field: &str| arguments[field].as_str().unwrap_or_default().trim();
        if text("body").is_empty() {
            return Err("the text is missing".into());
        }
        let mut draft = Draft {
            account: mailbox.account.address.clone(),
            body: text("body").into(),
            ..Draft::default()
        };
        if let Some(id) = id(&arguments["reply_to_id"]) {
            let letter = self.letter(mailbox, id).await?;
            if !same_party(&letter.reply_to, &letter.from_address) {
                draft.warning = tr(
                    "来信的是 {from}，但回信会寄到 {to}。不认识这个地址就先别发。",
                    "This came from {from}, but the reply goes to {to}. Do not send it unless you know that address.",
                )
                .replace("{from}", &letter.from_address)
                .replace("{to}", &letter.reply_to);
            }
            draft.to = vec![letter.reply_to];
            draft.subject = match letter.subject.to_lowercase().starts_with("re:") {
                true => letter.subject,
                false => format!("Re: {}", letter.subject),
            };
            draft.in_reply_to = letter.message_id;
            draft.references = letter.references;
        } else {
            let to = arguments["to"].as_array().into_iter().flatten();
            let to = to.filter_map(Value::as_str).map(str::trim);
            draft.to = to.filter(|to| !to.is_empty()).map(Into::into).collect();
            draft.subject = text("subject").into();
            if let Some(bad) = draft.bad_address() {
                return Err(format!("{bad} is not a mail address. Ask the user for it"));
            }
            let strange = draft.to.iter().filter(|to| !self.was_given(to));
            let strange: Vec<_> = strange.map(String::as_str).collect();
            if !strange.is_empty() {
                draft.warning = tr(
                    "你没有写过这个收件地址：{to}。先核对是不是你要寄的人，再发送。",
                    "You did not write this address yourself: {to}. Check that it is the right person before sending.",
                )
                .replace("{to}", &strange.join(", "));
            }
        }
        let number = {
            let mut drafts = self.drafts.lock().unwrap_or_else(PoisonError::into_inner);
            *drafts += 1;
            *drafts
        };
        let data = serde_json::to_string(&draft).unwrap_or_default();
        card(tx, format!("mail-{number}"), MAIL_CARD, data);
        Ok(
            "The draft is shown right below your reply with a send button. It has not been sent. \
            Do not repeat its text."
                .into(),
        )
    }
}

/// 两个地址是不是同一方的。公司用不同的地址收发很常见；gmail.com、qq.com 这样谁都能注册的，
/// 域名一样也可能是另一个人。
fn same_party(a: &str, b: &str) -> bool {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    let host = |address: &str| address.rsplit('@').next().map(String::from);
    let shared = Account::is_known(&a) || Account::is_microsoft(&a);
    a == b || (!shared && host(&a) == host(&b))
}

/// 有的模型把数字写成文字，把不用的写成 0 或空。
fn id(value: &Value) -> Option<u32> {
    let id = value
        .as_u64()
        .or_else(|| value.as_str()?.trim().parse().ok())?;
    u32::try_from(id).ok().filter(|id| *id > 0)
}

fn card(tx: &EventSender, id: String, kind: &str, data: String) {
    let _ = tx.unbounded_send(SessionEvent::Note(Note {
        id,
        kind: NoteKind::Card {
            kind: kind.into(),
            data,
        },
    }));
}

fn show(letter: &Letter) -> String {
    let mut out = format!(
        "From: {}\nTo: {}\nDate: {}\nSubject: {}\n",
        letter.from, letter.to, letter.date, letter.subject
    );
    if letter.reply_to != letter.from_address {
        out.push_str(&format!("Replies go to: {}\n", letter.reply_to));
    }
    if !letter.attachments.is_empty() {
        out.push_str(&format!(
            "Attachments (not readable here): {}\n",
            letter.attachments.join(", ")
        ));
    }
    format!("{out}\n{}", letter.text)
}
