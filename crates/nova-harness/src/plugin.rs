//! 插件和核心之间的约定。
//!
//! 插件只能通过 [`Access`] 拿东西，而 [`Access`] 只给它在 [`Manifest`] 里写明的。
//! 密钥、花费上限和验收单都留在核心，插件碰不到。

use nova_core::tr;
use serde::{Deserialize, de::DeserializeOwned};

use crate::{
    Document, Place, StopReason, Worker,
    budget::{Meter, OverLimit},
    vendor_of,
};

/// 由哪一边的 AI 回答。具体是哪家由用户选，插件不用知道。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Writer,
    Checker,
}

/// 插件要用的东西。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// 读用户选的那一个文件。
    Document,
    /// 让 AI 回答，会花钱。
    Ask(Role),
}

impl Need {
    /// 给用户看的说明。
    pub fn describe(self) -> &'static str {
        match self {
            Self::Document => tr("读你选的文件", "Read the file you picked"),
            Self::Ask(Role::Writer) => tr(
                "让负责写的 AI 回答（会花钱）",
                "Ask the writing AI (costs money)",
            ),
            Self::Ask(Role::Checker) => tr(
                "让负责核对的 AI 回答（会花钱）",
                "Ask the checking AI (costs money)",
            ),
        }
    }
}

/// 插件的说明书。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Manifest {
    /// 不随语言变化，用来保存设置。
    pub id: &'static str,
    /// 给用户看的名字。
    pub name: &'static str,
    pub needs: &'static [Need],
}

/// 开始前问用户的一个选择题。第一个选项是默认的。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub text: &'static str,
    pub options: Vec<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Quote {
    #[serde(default)]
    pub page: usize,
    pub text: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DraftPoint {
    pub text: String,
    #[serde(default)]
    pub background: bool,
    #[serde(default)]
    pub quotes: Vec<Quote>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DraftSection {
    pub heading: String,
    pub points: Vec<DraftPoint>,
}

/// 技能写出来的初稿。还没检查过，不能直接给用户。
#[derive(Debug, Clone, Deserialize)]
pub struct Draft {
    #[serde(default)]
    pub title: String,
    pub sections: Vec<DraftSection>,
}

/// 交给检查者的一条说法。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Point {
    pub id: usize,
    pub text: String,
    /// 原文里没有的常识。
    pub background: bool,
    pub quotes: Vec<Quote>,
    /// 引文在原文里的位置，出处检查通过后才有。
    pub places: Vec<Place>,
}

/// 检查者对一条说法的结论。没有给结论的，算没查过。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub id: usize,
    /// 为空表示没有问题。
    pub problem: Option<String>,
    /// 找到的出处。只采用严格检查者给的。
    pub places: Vec<Place>,
}

/// 检查没通过、要改的一条。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Doubt {
    pub point: Point,
    pub problem: String,
}

/// 改过的一条。文字为空表示去掉。
#[derive(Debug, Clone, Deserialize)]
pub struct Revision {
    pub id: usize,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub quotes: Vec<Quote>,
}

/// 预计用多少 token。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
}

/// 技能：这类事按什么步骤做。检查由核心安排，技能跳不过去。
pub trait Skill {
    fn manifest(&self) -> Manifest;
    fn questions(&self) -> Vec<Question>;
    /// 复述用户要什么。`answers` 是每个问题选了第几项，从 0 开始。
    fn describe(&self, answers: &[usize]) -> String;
    /// 检查管不到的地方，写进验收单。
    fn not_checked(&self) -> &'static str;
    /// 预计写和改要用多少，以及会写出多少条。不能提问。
    fn expect(&self, access: &Access, answers: &[usize]) -> Result<(Tokens, u64), StopReason>;
    fn draft(&self, access: &mut Access, answers: &[usize]) -> Result<Draft, StopReason>;
    fn revise(&self, access: &mut Access, doubts: &[Doubt]) -> Result<Vec<Revision>, StopReason>;
}

/// 检查者：做得对不对。
pub trait Checker {
    fn manifest(&self) -> Manifest;
    /// 严格的检查不通过就不保留，由程序来做。其余是意见，改过仍不同意时两边的说法都给用户看。
    fn is_strict(&self) -> bool;
    /// 预计检查这么多条要用多少。不提问就是 0。
    fn expect(&self, points: u64) -> Tokens;
    fn check(&self, access: &mut Access, points: &[Point]) -> Result<Vec<Finding>, StopReason>;
}

/// 一次任务里由核心保管的东西。
pub(crate) struct Host<'a> {
    pub document: &'a Document,
    pub language: &'a str,
    pub writer: &'a dyn Worker,
    pub checker: &'a dyn Worker,
    pub meter: Meter,
    /// 回答过的模型各是哪家。认不出的是 `None`。
    pub writers: Vec<Option<&'static str>>,
    pub checkers: Vec<Option<&'static str>>,
}

impl<'a> Host<'a> {
    pub fn access(&mut self, manifest: &Manifest) -> Access<'_, 'a> {
        Access {
            host: self,
            needs: manifest.needs,
        }
    }

    pub fn worker(&self, role: Role) -> &'a dyn Worker {
        match role {
            Role::Writer => self.writer,
            Role::Checker => self.checker,
        }
    }
}

/// 插件能用的东西。没在说明书里写明的，一律拿不到。
pub struct Access<'h, 'a> {
    host: &'h mut Host<'a>,
    needs: &'static [Need],
}

impl<'a> Access<'_, 'a> {
    fn allow(&self, need: Need) -> Result<(), StopReason> {
        if self.needs.contains(&need) {
            Ok(())
        } else {
            Err(StopReason::NotAllowed(need))
        }
    }

    pub fn document(&self) -> Result<&'a Document, StopReason> {
        self.allow(Need::Document)?;
        Ok(self.host.document)
    }

    /// 给用户看的文字用什么语言，例如 `Simplified Chinese`。
    pub fn language(&self) -> &'a str {
        self.host.language
    }

    /// 提问并解析回答里的 JSON，格式不对时再问一次。钱由核心记，超过上限就不发。
    /// `least` 是至少要留多少 token 才值得问，`most` 是最多让它写多少。
    pub fn ask<T: DeserializeOwned>(
        &mut self,
        role: Role,
        prompt: &str,
        least: u32,
        most: u32,
    ) -> Result<T, StopReason> {
        self.allow(Need::Ask(role))?;
        let worker = self.host.worker(role);
        let mut prompt = prompt.to_string();
        for _ in 0..2 {
            let reply = self
                .host
                .meter
                .ask(worker, &prompt, least, most)
                .map_err(|OverLimit| StopReason::OverLimit)?;
            if !reply.text.is_empty() {
                // 平台可能换了模型，以它报告的为准。
                let vendor = vendor_of(reply.model.as_deref().unwrap_or(worker.name()));
                match role {
                    Role::Writer => self.host.writers.push(vendor),
                    Role::Checker => self.host.checkers.push(vendor),
                }
            }
            if let Some(reason) = reply.error {
                return Err(StopReason::Worker(reason));
            }
            if let Some(parsed) = parse(&reply.text) {
                return Ok(parsed);
            }
            prompt.push_str("\n\nReply with the JSON object only, complete and valid.");
        }
        Err(StopReason::Worker(
            tr(
                "AI 两次都没有按格式回答",
                "The AI did not answer in the expected format, twice",
            )
            .into(),
        ))
    }
}

/// 取出回复里的 JSON。模型常在前后加说明、代码框或思考过程，里面也可能有大括号。
/// 有几段都符合时用最后一段，前面的多半是草稿。
fn parse<T: DeserializeOwned>(reply: &str) -> Option<T> {
    let mut found = None;
    let mut from = 0;
    while let Some(start) = reply[from..].find('{').map(|at| from + at) {
        let mut values = serde_json::Deserializer::from_str(&reply[start..]).into_iter::<T>();
        if let Some(Ok(value)) = values.next() {
            found = Some(value);
            from = start + values.byte_offset();
        } else {
            from = start + 1;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_json_among_other_text() {
        #[derive(Deserialize)]
        struct Reply {
            points: Vec<u32>,
        }
        let points = |text: &str| parse::<Reply>(text).map(|reply| reply.points);
        let draft = r#"<think>格式是 {"points": [...]}，先写 {"points": [1]}</think>"#;
        let reply = format!("{draft}\n```json\n{{\"points\": [2, 3]}}\n```\n以上 {{完}}");
        assert_eq!(points(&reply), Some(vec![2, 3]));
        assert_eq!(points(r#"{"points": [2, 3"#), None, "截断的不能当完整的用");
    }
}
