//! 用真实模型画一张图，或改图里的一个部分，不打开界面：
//!
//! `cargo run -p nova-figure --example draw -- 输出.svg "要求" [原图.svg "部分的名字" 或 表格.csv]`
//!
//! 接口从环境变量读：`NOVA_FIGURE_URL`、`NOVA_FIGURE_MODEL`、`NOVA_FIGURE_KEY`，
//! 用 Anthropic 格式时再加 `NOVA_FIGURE_ANTHROPIC=1`。

use std::{env, error::Error, fs, time::Instant};

use futures_executor::block_on;
use nova_figure::{
    Figure, Fonts, Reply, Scene, Table, choose_chart, draw_chart, edit_part, generate,
};
use nova_providers::{HttpBackend, Protocol, ProviderConfig};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    let (output, request) = match &args[..] {
        [output, request, ..] => (output, request),
        _ => return Err("用法：draw 输出.svg 要求 [原图.svg 部分的名字]".into()),
    };
    let protocol = if env::var_os("NOVA_FIGURE_ANTHROPIC").is_some() {
        Protocol::Anthropic
    } else {
        Protocol::OpenAi
    };
    let backend = HttpBackend::new(ProviderConfig::new(
        protocol,
        &env::var("NOVA_FIGURE_URL")?,
        &env::var("NOVA_FIGURE_MODEL")?,
        &env::var("NOVA_FIGURE_KEY")?,
    )?);
    let fonts = Fonts::system();
    let started = Instant::now();
    let figure = if let [_, _, source, title] = &args[..] {
        let figure = Figure::parse(&fs::read_to_string(source)?)?;
        let parts = figure.parts();
        let part = parts
            .iter()
            .find(|part| part.title == *title)
            .ok_or("没有这个部分")?;
        block_on(edit_part(&backend, &figure, part.key, request))?
    } else if let [_, _, source] = &args[..] {
        let table = Table::read(&fs::read(source)?)?;
        let spec = block_on(choose_chart(&backend, &table, request))?;
        println!("{spec:?}");
        draw_chart(&table, &spec)?.figure
    } else {
        match block_on(generate(&backend, request, &fonts))? {
            Reply::Figure(figure, _) => *figure,
            Reply::NeedsData => {
                println!("要用数据画的图，AI 没有画");
                return Ok(());
            }
        }
    };
    let scene = Scene::new(&figure, &fonts)?;
    fs::write(output, figure.to_svg())?;
    fs::write(format!("{output}.png"), scene.to_png(1400.)?)?;
    println!("{} 秒", started.elapsed().as_secs());
    println!(
        "{} 个部分，去掉了 {:?}",
        figure.parts().len(),
        figure.removed()
    );
    for part in figure.parts() {
        println!("- {}：{}", part.title, part.note);
    }
    for issue in scene.issues(&figure) {
        println!("! {issue}");
    }
    Ok(())
}
