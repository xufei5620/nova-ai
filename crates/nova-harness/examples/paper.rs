//! 命令行试验：看懂一篇论文。
//!
//! `cargo run -p nova-harness --example paper -- 论文.pdf 配置.json 输出文件夹`
//!
//! 配置里写两家模型，价格按每一百万 token 算，密钥放在环境变量里：
//!
//! ```json
//! {
//!   "currency": "USD",
//!   "writer": { "protocol": "openai", "url": "https://…/v1", "model": "…",
//!               "key_env": "WRITER_KEY", "price_in": 1.0, "price_out": 4.0 },
//!   "checker": { "protocol": "anthropic", … }
//! }
//! ```

use std::{
    env, error, fs,
    io::{self, Write as _},
    path::Path,
};

use nova_harness::{
    Checker, Document, HttpWorker, Paper, Price, QuoteChecker, SecondOpinion, Skill, Step, Task,
    show_amount, show_money, vendor_of,
};
use nova_providers::{Protocol, ProviderConfig};
use serde::Deserialize;

#[derive(Deserialize)]
struct Config {
    currency: String,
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

/// 让用户选一个，返回第几项。直接回车选第一个。
fn choose(question: &str, options: &[&str]) -> io::Result<usize> {
    println!("\n{question}");
    for (index, name) in options.iter().enumerate() {
        println!("  {}. {name}", index + 1);
    }
    print!("选几（回车选 1）：");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let picked = line.trim().parse::<usize>().unwrap_or(1);
    Ok(picked.clamp(1, options.len()) - 1)
}

fn main() -> Result<(), Box<dyn error::Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    let [pdf, config, out] = args.as_slice() else {
        return Err("用法：paper <论文.pdf> <配置.json> <输出文件夹>".into());
    };
    let config: Config = serde_json::from_str(&fs::read_to_string(config)?)?;
    let (writer, checker) = (config.writer.worker()?, config.checker.worker()?);

    let original = fs::read(pdf)?;
    let document = Document::read(original.clone())?;
    println!("已读出 {} 页，还没有花钱。", document.pages.len());
    for (problem, pages) in [
        ("是乱码", document.garbled_pages()),
        ("几乎没有文字", document.sparse_pages()),
    ] {
        if !pages.is_empty() {
            println!("这些页{problem}：{pages:?}");
        }
    }

    let checkers: [&dyn Checker; 2] = [&QuoteChecker, &SecondOpinion];
    println!("\n会用到这些插件：");
    for manifest in [Paper.manifest()]
        .into_iter()
        .chain(checkers.iter().map(|checker| checker.manifest()))
    {
        let needs: Vec<_> = manifest.needs.iter().map(|need| need.describe()).collect();
        println!("  {}：{}", manifest.name, needs.join("、"));
    }
    let answers = Paper
        .questions()
        .iter()
        .map(|question| choose(question.text, &question.options))
        .collect::<io::Result<Vec<_>>>()?;
    let task = Task {
        skill: &Paper,
        checkers: &checkers,
        document: &document,
        writer: &writer,
        checker: &checker,
        answers: &answers,
        language: &env::var("PAPER_LANGUAGE").unwrap_or("Simplified Chinese".into()),
    };
    let estimate = task.estimate().map_err(|reason| reason.to_string())?;
    println!(
        "\n大约花 {}，最多 {}。\n{} 来讲解，{} 来核对。论文内容会发给这两家。",
        show_amount(estimate.likely, &config.currency),
        show_amount(estimate.limit, &config.currency),
        writer.config.model(),
        checker.config.model(),
    );
    let vendors = [&writer, &checker].map(|worker| vendor_of(worker.config.model()));
    if vendors[0].is_none() || vendors[0] == vendors[1] || vendors[1].is_none() {
        println!("注意：看模型名不能确定这是两家不同的 AI，验收单不会亮绿灯。");
    }
    if choose("开始吗？", &["开始", "不开始"])? != 0 {
        return Ok(());
    }

    let result = task.run(estimate.limit, &mut |step, money| {
        let name = match step {
            Step::Explaining => "正在写讲解",
            Step::Locating => "正在原文里找出处",
            Step::Checking => "正在核对",
            Step::Fixing => "正在对照原文改",
        };
        println!("{name}…（已花 {}）", show_money(money, &config.currency));
    });
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(stop) => {
            let spent = show_money(stop.money, &config.currency);
            return Err(format!("停下了：{}。已花 {spent}。", stop.reason).into());
        }
    };
    let out = Path::new(out);
    fs::create_dir_all(out)?;
    let receipt = outcome.receipt_markdown(&estimate, &config.currency);
    fs::write(out.join("讲解.md"), outcome.explanation_markdown(&document))?;
    fs::write(out.join("验收单.md"), &receipt)?;
    println!("\n{receipt}");
    if fs::read(pdf)? != original {
        return Err("原来的 PDF 在过程中变了".into());
    }
    println!("原来的 PDF 没有动过。讲解和验收单在 {}。", out.display());
    Ok(())
}
