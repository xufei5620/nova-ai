//! 命令行试验：看懂一篇论文。
//!
//! `cargo run -p nova-harness --example paper -- 论文.pdf 配置.json 输出文件夹`
//!
//! 配置里写两家模型，价格按每一百万 token 算，密钥放在环境变量里：
//!
//! ```json
//! {
//!   "currency": "USD",
//!   "writer": { "vendor": "A", "protocol": "openai", "url": "https://…/v1", "model": "…",
//!               "key_env": "WRITER_KEY", "price_in": 1.0, "price_out": 4.0 },
//!   "checker": { "vendor": "B", "protocol": "anthropic", … }
//! }
//! ```

use std::{
    env, error, fs,
    io::{self, Write as _},
    path::Path,
};

use nova_harness::{
    Brief, Depth, Document, Familiarity, HttpWorker, Price, Step, estimate, explain, show_amount,
    show_money,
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
    vendor: String,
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
            vendor: self.vendor,
            price: Price {
                input: self.price_in,
                output: self.price_out,
            },
        })
    }
}

/// 让用户选一个。直接回车选第一个。
fn choose<T: Copy>(question: &str, options: &[(&str, T)]) -> io::Result<T> {
    println!("\n{question}");
    for (index, (name, _)) in options.iter().enumerate() {
        println!("  {}. {name}", index + 1);
    }
    print!("选几（回车选 1）：");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let picked = line.trim().parse::<usize>().unwrap_or(1);
    Ok(options[picked.clamp(1, options.len()) - 1].1)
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
    let unreadable = document.unreadable_pages();
    println!("已读出 {} 页，还没有花钱。", document.pages.len());
    if !unreadable.is_empty() {
        println!("这些页没有读出文字：{unreadable:?}");
    }

    let brief = Brief {
        depth: choose(
            "你想了解到什么程度？",
            &[("快速看懂", Depth::Quick), ("逐段讲解", Depth::Full)],
        )?,
        familiarity: choose(
            "你熟悉这个领域吗？",
            &[
                ("完全不懂", Familiarity::New),
                ("懂一点", Familiarity::Some),
                ("内行", Familiarity::Expert),
            ],
        )?,
        language: env::var("PAPER_LANGUAGE").unwrap_or("Simplified Chinese".into()),
    };
    let estimate = estimate(&document, &brief, &writer, &checker);
    println!(
        "\n大约花 {}，最多 {}。\n{} 来讲解，{} 来核对。论文内容会发给这两家。",
        show_amount(estimate.likely, &config.currency),
        show_amount(estimate.limit, &config.currency),
        writer.config.model(),
        checker.config.model(),
    );
    if !choose("开始吗？", &[("开始", true), ("不开始", false)])? {
        return Ok(());
    }

    let result = explain(
        &document,
        &brief,
        &writer,
        &checker,
        estimate.limit,
        &mut |step, money| {
            let name = match step {
                Step::Explaining => "正在写讲解",
                Step::Locating => "正在原文里找出处",
                Step::Checking => "正在核对",
                Step::Fixing => "正在对照原文改",
            };
            println!("{name}…（已花 {}）", show_money(money, &config.currency));
        },
    );
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(stop) => {
            let spent = show_money(stop.money, &config.currency);
            return Err(format!("停下了：{}。已花 {spent}。", stop.reason).into());
        }
    };
    let out = Path::new(out);
    fs::create_dir_all(out)?;
    let receipt = outcome.receipt_markdown(&brief, &estimate, &config.currency);
    fs::write(out.join("讲解.md"), outcome.explanation_markdown(&document))?;
    fs::write(out.join("验收单.md"), &receipt)?;
    println!("\n{receipt}");
    if fs::read(pdf)? != original {
        return Err("原来的 PDF 在过程中变了".into());
    }
    println!("原来的 PDF 没有动过。讲解和验收单在 {}。", out.display());
    Ok(())
}
