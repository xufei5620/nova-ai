//! 可编辑矢量图的小样：点选、看注释、改字、改颜色、让 AI 只改一处、导出。
//!
//! `cargo run --release -p nova-figure --example figure [-- 图.svg 或 表格.csv]`
//!
//! 让 AI 画图和改图要用环境变量给出接口，写法见 `draw.rs`。没有时其他功能照常可用。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod editor;

use std::{env, rc::Rc};

use gpui_kit::{AppContext as _, TaskExt as _, WindowBounds, WindowOptions, px, size};
use nova_core::Backend;
use nova_figure::Figure;
use nova_providers::{HttpBackend, Protocol, ProviderConfig};

use editor::Editor;

const SAMPLE: &str = include_str!("sample.svg");

fn backend() -> Option<Rc<dyn Backend>> {
    let protocol = match env::var_os("NOVA_FIGURE_ANTHROPIC") {
        Some(_) => Protocol::Anthropic,
        None => Protocol::OpenAi,
    };
    let config = ProviderConfig::new(
        protocol,
        &env::var("NOVA_FIGURE_URL").ok()?,
        &env::var("NOVA_FIGURE_MODEL").ok()?,
        &env::var("NOVA_FIGURE_KEY").ok()?,
    );
    Some(Rc::new(HttpBackend::new(config.ok()?)))
}

fn main() {
    let opened = env::args()
        .nth(1)
        .and_then(|path| editor::load(path.as_ref()).ok());
    let (figure, table) = match opened {
        Some((figure, table, _)) => (figure, table),
        None => (Figure::parse(SAMPLE).expect("样例是好的"), None),
    };
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(1180.), px(760.)), cx)),
                window_min_size: Some(size(px(760.), px(480.))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                window.set_window_title("Nova 矢量图小样");
                cx.new(|cx| Editor::new(figure, table, backend(), window, cx))
            })
            .detach_and_log_err(cx);
            cx.on_window_closed(|cx, _| cx.quit()).detach();
            cx.activate(true);
        });
}
