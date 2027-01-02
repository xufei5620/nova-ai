//! 写完以后的检查。引用的原句由程序去原文里找，不花钱；再独立查一遍由模型来做，用户打开了才做。

use std::sync::Arc;

use futures_util::{StreamExt as _, future::join};
use nova_core::{
    AttachmentContent, EventSender, Message, Note, NoteKind, Role, SessionEvent, event_channel,
};
use nova_harness::{Index, QuoteError};
use nova_providers::{RequestError, pages};
use serde::{Deserialize, Serialize};

use crate::{
    Ability, Bot, Friends, Member,
    cast::{self, Job},
};

/// 卡片的种类：程序核对了回复里的原句和页码。
pub const QUOTES_CARD: &str = "quotes";
/// 卡片的种类：另外查了一遍。
pub const CHECK_CARD: &str = "check";

/// 太短的回复没有什么可查的，例如“好的，要多长？”。
const MIN_ANSWER: usize = 120;
/// 查的时候带上最近这么多句用户说的话。
const MAX_ASKED: usize = 6;

/// 程序核对原句的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Quotes {
    /// 找到而且页码也对的。
    pub right: usize,
    pub wrong: Vec<WrongQuote>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WrongQuote {
    pub text: String,
    /// 回复里写的页码。
    pub page: usize,
    /// 实际在哪一页。整份文件里都没有时为空。
    pub found: Option<usize>,
}

/// 再查一遍的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Checked {
    /// 哪个模型查的。
    pub by: String,
    pub running: bool,
    /// 没查成的原因。
    pub failed: Option<String>,
    pub problems: Vec<Problem>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Problem {
    /// 回复里有问题的那句。
    pub claim: String,
    pub problem: String,
    /// 依据：文件里的原句，或者网页的地址。
    pub evidence: String,
    /// 依据在第几页。由程序找到后填上。
    pub page: Option<usize>,
}

fn card(tx: &EventSender, kind: &str, data: &impl Serialize) {
    let _ = tx.unbounded_send(SessionEvent::Note(Note {
        id: kind.into(),
        kind: NoteKind::Card {
            kind: kind.into(),
            data: serde_json::to_string(data).unwrap_or_default(),
        },
    }));
}

/// 回答，然后检查。检查没做成不影响回答。
pub(crate) async fn answer(
    job: Arc<Job>,
    member: Member,
    history: &[Message],
    tx: &EventSender,
) -> Result<(), RequestError> {
    let (inner, mut events) = event_channel();
    let (answering, checking) = (job.clone(), job);
    let (bot, checker) = (member.bot.clone(), member.checker.clone());
    let work = async move { cast::answer(answering, member, Vec::new(), history, &inner).await };
    let listen = async {
        let mut text = String::new();
        while let Some(event) = events.next().await {
            if let SessionEvent::TextDelta(delta) = &event {
                text.push_str(delta);
            }
            let _ = tx.unbounded_send(event);
        }
        text
    };
    let (result, text) = join(work, listen).await;
    result?;
    checking.keep_links(&text, tx);
    let sources = Sources::new(&checking);
    if let Some(quotes) = sources.verify(&text) {
        card(tx, QUOTES_CARD, &quotes);
    }
    let long = text.chars().count() >= MIN_ANSWER;
    if let Some((model, by)) = checker.filter(|_| bot.check && long) {
        let mut checked = Checked {
            by,
            running: true,
            ..Checked::default()
        };
        card(tx, CHECK_CARD, &checked);
        let checker = Member {
            bot: reviewer(&bot),
            model: Ok(model),
            checker: None,
        };
        match review(checking, checker, history, &text).await {
            Ok(problems) => checked.problems = sources.back_up(problems),
            Err(reason) => checked.failed = Some(reason),
        }
        checked.running = false;
        card(tx, CHECK_CARD, &checked);
    }
    Ok(())
}

/// 来查的是另一个角色：看不到写的过程和做法，只看问题、材料和写好的东西。
fn reviewer(bot: &Bot) -> Bot {
    Bot {
        name: "Reviewer".into(),
        purpose: "Check another assistant's answer before the user relies on it.".into(),
        instructions: "\
1. You did not write the answer. Check it against the files and, when you can go online, the pages it links to. Do not take its word for anything.
2. Look for: facts, numbers, dates, names and quotes that are wrong or that the material does not say; parts of the request that were missed; conclusions that do not follow.
3. Report only real problems that matter to the user. Style, wording and missing extras are not problems. Well-known background marked as such is fine. If you cannot verify something, that alone is not a problem.
4. Reply with JSON only: {\"problems\":[{\"claim\":\"the sentence from the answer\",\"problem\":\"what is wrong and what is right, in plain words, in the language of the answer\",\"evidence\":\"a sentence copied exactly from the file, or the address of the page\"}]}. An empty list means you found nothing wrong."
            .into(),
        abilities: bot.abilities.iter().copied().filter(|ability| *ability == Ability::Web).collect(),
        friends: Friends::Nobody,
        sources: bot.sources.clone(),
        ..Bot::default()
    }
}

async fn review(
    job: Arc<Job>,
    checker: Member,
    history: &[Message],
    answer: &str,
) -> Result<Vec<Problem>, String> {
    let asked = history.iter().filter(|message| message.role == Role::User);
    let asked: Vec<_> = asked.map(|message| message.text.as_str()).collect();
    let asked = asked[asked.len().saturating_sub(MAX_ASKED)..].join("\n---\n");
    let prompt = format!(
        "What the user said, oldest first:\n<request>\n{asked}\n</request>\n\nThe answer to check:\n<answer>\n{answer}\n</answer>"
    );
    let question = Message {
        attachments: job.files.clone(),
        ..Message::user(prompt)
    };
    let text = cast::collect(job, checker, &[question]).await?;
    parse(&text)
        .ok_or_else(|| nova_core::tr("查的结果看不懂", "The result could not be understood").into())
}

fn parse(text: &str) -> Option<Vec<Problem>> {
    #[derive(Deserialize)]
    struct Reply {
        problems: Vec<Problem>,
    }
    let json = text.get(text.find('{')?..=text.rfind('}')?)?;
    let mut problems = serde_json::from_str::<Reply>(json).ok()?.problems;
    problems.retain(|problem| !problem.problem.trim().is_empty());
    Some(problems)
}

/// 用户放进来的文件。
struct Sources(Vec<Index>);

impl Sources {
    fn new(job: &Job) -> Self {
        let texts = job.files.iter().filter_map(|file| match &file.content {
            AttachmentContent::Text(text) => Some(&**text),
            AttachmentContent::Document(document) => Some(document.text.as_str()),
            _ => None,
        });
        Self(
            texts
                .map(|text| {
                    let pages = pages(text);
                    Index::of_pages(pages.iter().map(|(number, text)| (*number, text.as_str())))
                })
                .collect(),
        )
    }

    /// 核对回复里写明了页码的原句。没有这样的句子，或者没有文件时不说话。
    fn verify(&self, text: &str) -> Option<Quotes> {
        if self.0.is_empty() {
            return None;
        }
        let mut quotes = Quotes::default();
        for (text, page) in cited(text) {
            let found: Vec<_> = self.0.iter().map(|index| index.find(&text)).collect();
            if found.contains(&Err(QuoteError::TooShort)) {
                continue;
            }
            let on: Vec<_> = found.iter().flatten().map(|place| place.page).collect();
            // 同一句可能出现在好几页，写的那一页有就算对。
            let right = on.contains(&page)
                || (!on.is_empty() && self.0.iter().any(|index| index.is_on(&text, page)));
            match right {
                true => quotes.right += 1,
                false => quotes.wrong.push(WrongQuote {
                    text,
                    page,
                    found: on.first().copied(),
                }),
            }
        }
        (quotes.right + quotes.wrong.len() > 0).then_some(quotes)
    }

    /// 查出来的问题也要有依据：说是文件里的原句，程序找不到就不写出处。
    fn back_up(&self, mut problems: Vec<Problem>) -> Vec<Problem> {
        for problem in &mut problems {
            if problem.evidence.trim().starts_with("http") {
                continue;
            }
            let place = self
                .0
                .iter()
                .find_map(|index| index.find(&problem.evidence).ok());
            match place {
                Some(place) => problem.page = Some(place.page).filter(|page| *page > 0),
                None => problem.evidence.clear(),
            }
        }
        problems
    }
}

/// 回复里“原句”（第 3 页）这样的地方。
fn cited(text: &str) -> Vec<(String, usize)> {
    let mut found = Vec::new();
    for (open, close) in [('“', '”'), ('「', '」'), ('"', '"')] {
        let mut rest = text;
        while let Some(start) = rest.find(open) {
            let after = &rest[start + open.len_utf8()..];
            let Some(end) = after.find(close) else { break };
            let tail = &after[end + close.len_utf8()..];
            match page_after(tail) {
                Some(page) => {
                    found.push((after[..end].to_string(), page));
                    rest = tail;
                }
                // 直引号分不出开头和结尾，从下一个接着试。
                None => rest = after,
            }
        }
    }
    found
}

/// 紧跟在后面的页码，例如“（第 3 页）”“(p. 3)”。
fn page_after(text: &str) -> Option<usize> {
    let text = text.trim_start_matches(|c: char| c.is_whitespace() || "*_。，,.".contains(c));
    let inner = text.strip_prefix(['（', '('])?;
    let inner = &inner[..inner.find(['）', ')'])?];
    let lower = inner.to_lowercase();
    if !["第", "page", "p.", "p ", "页", "頁", "ページ"]
        .iter()
        .any(|mark| lower.contains(mark))
    {
        return None;
    }
    let digits = inner.find(|c: char| c.is_ascii_digit())?;
    let digits = &inner[digits..];
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    digits[..end].parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_quotes_that_name_a_page() {
        let text = "1. “方法甲比乙快两倍” （第 3 页）；他说“大概”就走了。\n\
                    2. \"It works.\" and \"We found a clear effect.\" (page 12)\n「結果は良好」(p. 4)";
        assert_eq!(
            cited(text),
            [
                ("方法甲比乙快两倍".to_string(), 3),
                ("結果は良好".into(), 4),
                ("We found a clear effect.".into(), 12),
            ]
        );
    }

    #[test]
    fn checks_quotes_against_the_pages() {
        let text = "[第 1 页]\n本文提出一种新的排序方法，速度更快。\n[第 2 页]\n实验在三个数据集上\n进行，误差为 5%。\n";
        let pages = pages(text);
        assert_eq!(pages.len(), 2);
        let pages = pages.iter().map(|(number, text)| (*number, text.as_str()));
        let sources = Sources(vec![Index::of_pages(pages)]);
        let quotes = sources
            .verify(
                "“实验在三个数据集上进行”（第 2 页）“提出一种新的排序方法”（第 2 页）\
                 “实验在五个数据集上进行”（第 2 页）“误差”（第 1 页）",
            )
            .unwrap();
        assert_eq!(quotes.right, 1);
        let wrong: Vec<_> = quotes
            .wrong
            .iter()
            .map(|q| (q.text.as_str(), q.found))
            .collect();
        assert_eq!(
            wrong,
            [
                ("提出一种新的排序方法", Some(1)),
                ("实验在五个数据集上进行", None)
            ]
        );
        assert_eq!(sources.verify("没有引用"), None);
    }

    #[test]
    fn reads_the_review() {
        let text = "```json\n{\"problems\":[{\"claim\":\"a\",\"problem\":\"b\"},{\"problem\":\" \"}]}\n```";
        assert_eq!(parse(text).unwrap().len(), 1);
        assert_eq!(parse("{\"problems\":[]}").unwrap(), []);
        assert_eq!(parse("没有问题"), None);
    }
}
