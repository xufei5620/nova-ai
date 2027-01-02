//! 用真实模型和自带的 bot 说一句话，看它怎么做：
//! `NOVA_URL=… NOVA_KEY=… cargo run -p nova-bots --example talk -- nova "帮我……"`
//! `NOVA_PROTOCOL=anthropic` 换成 Claude 的接口，`NOVA_MODEL` 换模型。

use std::env;

use futures_executor::block_on_stream;
use nova_bots::{Cast, Member, Sites, presets, run};
use nova_core::{Attachment, Message, SessionEvent};
use nova_providers::{Protocol, ProviderConfig};

fn main() {
    let var = |name: &str, default: &str| env::var(name).unwrap_or(default.into());
    let protocol = match var("NOVA_PROTOCOL", "openai").as_str() {
        "anthropic" => Protocol::Anthropic,
        _ => Protocol::OpenAi,
    };
    let model = var("NOVA_MODEL", "gpt-6.3-astra");
    let config = ProviderConfig::new(
        protocol,
        &var("NOVA_URL", ""),
        &model,
        &var("NOVA_KEY", "x"),
    );
    let config = config.expect("NOVA_URL");
    let members = presets().into_iter().map(|bot| Member {
        bot,
        model: Ok(config.clone()),
        checker: Some((config.clone(), model.clone())),
    });
    let cast = Cast {
        members: members.collect(),
        language: "Simplified Chinese".into(),
        now: var("NOVA_NOW", "Saturday 2027-01-02 12:00"),
        sites: Sites::default(),
        mail: Vec::new(),
    };
    let mut args = env::args().skip(1);
    let bot = args.next().expect("bot");
    let history: Vec<_> = args
        .enumerate()
        .map(|(index, text)| match index % 2 {
            0 => Message::user(text),
            _ => Message::assistant(text),
        })
        .collect();
    // `NOVA_FILE` 随最后一句话一起发。文字里可以写 `[第 1 页]` 来分页。
    let mut history = history;
    if let (Ok(path), Some(last)) = (env::var("NOVA_FILE"), history.last_mut()) {
        let data = std::fs::read(&path).expect("NOVA_FILE");
        last.attachments = vec![Attachment::from_bytes("论文.txt", data).expect("文字文件")];
    }
    for event in block_on_stream(run(cast, &bot, &history)) {
        match event {
            SessionEvent::TextDelta(text) => print!("{text}"),
            SessionEvent::ReasoningDelta(text) => eprint!("{text}"),
            other => println!("\n>> {other:?}"),
        }
    }
}
