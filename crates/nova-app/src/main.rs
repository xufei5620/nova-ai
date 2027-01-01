#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod chat_view;
mod model;
mod settings_view;
mod theme;
mod workspace;

use std::{error::Error, rc::Rc};

use gpui_kit::{AppContext as _, Bounds, TaskExt as _, WindowBounds, WindowOptions, px, size};
use nova_core::{Backend, DemoBackend};
use nova_store::Store;

use model::{ModelBackend, SharedConfig};
use workspace::Workspace;

fn open_store() -> Result<Store, Box<dyn Error>> {
    let dir = dirs::data_local_dir()
        .ok_or("找不到用户数据目录")?
        .join("nova-ai");
    std::fs::create_dir_all(&dir)?;
    Ok(Store::open(&dir.join("nova.db"))?)
}

fn main() {
    let (store, notice) = match open_store() {
        Ok(store) => (store, None),
        Err(error) => (
            Store::in_memory().expect("无法创建内存数据库"),
            Some(format!("打不开本地数据，本次对话不会保存：{error}")),
        ),
    };
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            gpui_kit::component::set_locale("zh-CN");
            let config = SharedConfig::default();
            // 设置 NOVA_DEMO 后使用本地演示模型，方便不联网调试界面。
            let backend: Rc<dyn Backend> = if std::env::var_os("NOVA_DEMO").is_some() {
                Rc::new(DemoBackend::default())
            } else {
                Rc::new(ModelBackend::new(config.clone()))
            };
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1100.), px(760.)),
                    cx,
                ))),
                ..Default::default()
            };
            let quit_store = store.clone();
            gpui_kit::open_window(options, cx, move |window, cx| {
                window.set_window_title("Nova AI");
                cx.new(|cx| Workspace::new(backend, config, store, notice, window, cx))
            })
            .detach_and_log_err(cx);
            cx.on_app_quit(move |_| {
                let flushed = quit_store.flush();
                async move {
                    let _ = flushed.await;
                }
            })
            .detach();
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            cx.activate(true);
        });
}
