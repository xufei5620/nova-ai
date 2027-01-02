//! 对照试验用的小工具：量一量“另一家 AI 核对”比“同一家自己核对”多抓多少错。两轮共 84 条人为改错，没有量出差别。
//!
//! `compare draft <论文.pdf> <配置.json> <讲解.json>`：让配置里的 writer 写讲解，只留下出处找得到的，存成 JSON。
//! `compare check <论文.pdf> <配置.json> <讲解.json> <结果.json>`：不再写，让配置里的 checker 核对这份讲解。
//!
//! 环境变量 `PAPER_PAGES=10-19` 只用其中几页。
//!
//! 在讲解 JSON 里人为改错几条，再分别让两家核对，就能数出各自抓到几条、错怪几条。

use std::{env, error, fs};

use nova_harness::{
    Access, Checker, Document, Doubt, Draft, HttpWorker, Manifest, Need, Paper, Price, Question,
    QuoteChecker, Revision, SecondOpinion, Skill, StopReason, Task, Tokens,
};
use nova_providers::{Protocol, ProviderConfig};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
struct Config {
    writer: Model,
    checker: Model,
}

#[derive(Deserialize)]
struct Model {
    protocol: String,
    url: String,
    model: String,
    key_env: String,
    price_in: f64,
    price_out: f64,
}

impl Model {
    fn worker(self) -> Result<HttpWorker, Box<dyn error::Error>> {
        let protocol = match self.protocol.as_str() {
            "openai" => Protocol::OpenAi,
            "anthropic" => Protocol::Anthropic,
            other => return Err(format!("不认识的 protocol：{other}").into()),
        };
        let key = env::var(&self.key_env).map_err(|_| format!("没有设置 {}", self.key_env))?;
        Ok(HttpWorker {
            config: ProviderConfig::new(protocol, &self.url, &self.model, &key)?,
            price: Price {
                input: self.price_in,
                output: self.price_out,
            },
        })
    }
}

/// 把存好的讲解原样交出来，不提问，也不改。
struct Replay(Draft);

impl Skill for Replay {
    fn manifest(&self) -> Manifest {
        Manifest {
            id: "nova.replay",
            name: "重放讲解",
            needs: &[Need::Document],
        }
    }

    fn questions(&self) -> Vec<Question> {
        Vec::new()
    }

    fn describe(&self, _: &[usize]) -> String {
        "核对一份已有的讲解".into()
    }

    fn not_checked(&self) -> &'static str {
        ""
    }

    fn expect(&self, _: &Access, _: &[usize]) -> Result<(Tokens, u64), StopReason> {
        let points = self
            .0
            .sections
            .iter()
            .map(|section| section.points.len())
            .sum::<usize>();
        Ok((
            Tokens {
                input: 0,
                output: 0,
            },
            points as u64,
        ))
    }

    fn draft(&self, _: &mut Access, _: &[usize]) -> Result<Draft, StopReason> {
        Ok(self.0.clone())
    }

    fn revise(&self, _: &mut Access, _: &[Doubt]) -> Result<Vec<Revision>, StopReason> {
        Ok(Vec::new())
    }
}

fn main() -> Result<(), Box<dyn error::Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    let (mode, pdf, config, rest) = match args.as_slice() {
        [mode, pdf, config, rest @ ..] => (mode.as_str(), pdf, config, rest),
        _ => return Err("用法见文件开头".into()),
    };
    let config: Config = serde_json::from_str(&fs::read_to_string(config)?)?;
    let (writer, checker) = (config.writer.worker()?, config.checker.worker()?);
    let mut document = Document::read(fs::read(pdf)?)?;
    // 只用其中几页，例如双语论文里的中文部分：PAPER_PAGES=10-19。页码会从 1 重新数。
    if let Ok(range) = env::var("PAPER_PAGES") {
        let (first, last) = range.split_once('-').ok_or("PAPER_PAGES 要写成 10-19")?;
        let (first, last): (usize, usize) = (first.parse()?, last.parse()?);
        let pages = document
            .pages
            .drain(..)
            .filter(|page| (first..=last).contains(&page.number));
        document = Document::from_pages(pages.map(|page| page.text).collect())?;
    }
    let language = env::var("PAPER_LANGUAGE").unwrap_or("Simplified Chinese".into());
    let quotes: [&dyn Checker; 1] = [&QuoteChecker];
    let both: [&dyn Checker; 2] = [&QuoteChecker, &SecondOpinion];
    let replay;
    let (task, out) = match (mode, rest) {
        ("draft", [out]) => (
            Task {
                skill: &Paper,
                checkers: &quotes,
                document: &document,
                writer: &writer,
                checker: &checker,
                answers: &[0, 0],
                language: &language,
            },
            out,
        ),
        ("check", [draft, out]) => {
            replay = Replay(serde_json::from_str(&fs::read_to_string(draft)?)?);
            (
                Task {
                    skill: &replay,
                    checkers: &both,
                    document: &document,
                    writer: &checker,
                    checker: &checker,
                    answers: &[],
                    language: &language,
                },
                out,
            )
        }
        _ => return Err("用法见文件开头".into()),
    };
    let limit = task
        .estimate()
        .map_err(|reason| reason.to_string())?
        .limit
        .max(1.0);
    let outcome = task
        .run(limit, &mut |_, _| {})
        .map_err(|stop| format!("停下了：{}", stop.reason))?;
    let sections: Vec<Value> = outcome
        .explanation
        .sections
        .iter()
        .map(|section| {
            let points: Vec<Value> = section
                .claims
                .iter()
                .map(|state| {
                    let quotes: Vec<Value> = state
                        .claim
                        .places
                        .iter()
                        .map(|place| {
                            let text = &document.pages[place.page - 1].text[place.range.clone()];
                            json!({ "page": place.page, "text": text })
                        })
                        .collect();
                    let mut point = json!({
                        "text": state.claim.text,
                        "background": state.claim.background,
                        "quotes": quotes,
                    });
                    if mode == "check" {
                        point["flagged"] = json!(state.dispute.is_some());
                        point["reason"] = json!(state.dispute.as_ref().map(|d| d.reason.as_str()));
                    }
                    point
                })
                .collect();
            json!({ "heading": section.heading, "points": points })
        })
        .collect();
    let result = json!({
        "title": outcome.explanation.title,
        "writer": outcome.writer,
        "checker": outcome.checker,
        "spent": outcome.money.spent,
        "check_problem": outcome.check_problem,
        "dropped": outcome.changes.iter().filter(|change| change.after.is_none()).count(),
        "sections": sections,
    });
    fs::write(out, serde_json::to_string_pretty(&result)?)?;
    println!(
        "{mode}: {} 条，花了约 {:.3}",
        outcome.claims().count(),
        outcome.money.spent
    );
    Ok(())
}
