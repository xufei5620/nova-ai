//! 按论文画图，不打开界面：
//!
//! `cargo run -p nova-research --example diagram -- 论文.pdf 输出.svg "画方法流程"`
//!
//! 接口从环境变量读，写法见 `nova-figure` 的 `draw` 例子。

use std::{env, error::Error, fs};

use futures_executor::block_on;
use nova_figure::{Fonts, Scene};
use nova_harness::Document;
use nova_providers::{HttpBackend, Protocol, ProviderConfig};
use nova_research::draw_diagram;

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [paper, output, request] = &args[..] else {
        return Err("用法：diagram 论文.pdf 输出.svg 要求".into());
    };
    let protocol = match env::var_os("NOVA_FIGURE_ANTHROPIC") {
        Some(_) => Protocol::Anthropic,
        None => Protocol::OpenAi,
    };
    let backend = HttpBackend::new(ProviderConfig::new(
        protocol,
        &env::var("NOVA_FIGURE_URL")?,
        &env::var("NOVA_FIGURE_MODEL")?,
        &env::var("NOVA_FIGURE_KEY")?,
    )?);
    let document = Document::read(fs::read(paper)?)?;
    let fonts = Fonts::system();
    let diagram = block_on(draw_diagram(&backend, &document, request, &fonts))?;
    fs::write(output, diagram.figure.to_svg())?;
    let scene = Scene::new(&diagram.figure, &fonts)?;
    fs::write(format!("{output}.png"), scene.to_png(1400.)?)?;
    for source in &diagram.sources {
        println!(
            "- {}（第 {} 页）：{}",
            source.name, source.page, source.quote
        );
    }
    println!("没有出处、去掉的：{:?}", diagram.dropped);
    for issue in &diagram.issues {
        println!("! {issue}");
    }
    Ok(())
}
