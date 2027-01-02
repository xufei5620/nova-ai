#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod account;
mod account_view;
mod agent;
mod attachments;
mod brand;
mod chat_view;
mod composer;
mod handoff;
mod hotkey;
mod language;
mod messages_view;
mod model;
mod model_menu;
mod reply_text;
mod settings_view;
mod side_panel;
mod theme;
mod update;
mod workspace;

use std::{error::Error, path::PathBuf, rc::Rc};

use gpui_kit::{
    AppContext as _, Bounds, Pixels, TaskExt as _, WindowBounds, WindowOptions, px, size,
};
use nova_core::{Backend, DemoBackend, tr};
use nova_store::Store;
use nova_update::Instances;

use agent::{DemoHost, LocalHost};
use language::LanguageChoice;
use model::{ModelBackend, SharedModels};
use workspace::Workspace;

fn data_dir() -> Option<PathBuf> {
    dirs::data_local_dir().map(|dir| dir.join("nova-ai"))
}

fn open_store() -> Result<Store, Box<dyn Error>> {
    let dir = data_dir().ok_or(tr("找不到用户数据目录", "No user data folder"))?;
    std::fs::create_dir_all(&dir)?;
    Ok(Store::open(&dir.join("nova.db"))?)
}

/// 默认窗口大小。屏幕放不下时缩小，四周留出标题栏和边框的余量。
fn initial_bounds(screen: Option<Bounds<Pixels>>) -> Bounds<Pixels> {
    let wanted = size(px(1100.), px(760.));
    let Some(screen) = screen else {
        return Bounds::new(Default::default(), wanted);
    };
    let margin = size(px(48.), px(48.));
    Bounds::centered_at(screen.center(), wanted.min(&(screen.size - margin)))
}

fn main() {
    let instances = data_dir().and_then(|dir| {
        std::fs::create_dir_all(&dir).ok()?;
        Instances::join(&dir.join("running.lock")).ok()
    });
    let alone = instances.as_ref().is_some_and(Instances::alone);
    // 安装程序会带参数启动本程序，处理完直接退出，所以要在打开窗口和数据库之前。
    let updater = nova_update::startup(alone);
    let (store, notice) = match open_store() {
        Ok(store) => (store, None),
        Err(error) => (
            Store::in_memory().expect("无法创建内存数据库"),
            Some(format!(
                "{}: {error}",
                tr(
                    "打不开本地数据，本次对话不会保存",
                    "Cannot open local data; chats will not be saved this time"
                )
            )),
        ),
    };
    let minimized = std::env::args().any(|arg| arg == update::MINIMIZED);
    gpui_kit::application()
        // 默认只带组件自己用的图标，用到别的图标会显示空白，所以带上全部。
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            side_panel::init(cx);
            LanguageChoice::default().apply(cx);
            if let (Some(updater), Some(instances)) = (updater, instances) {
                update::init(updater, instances, store.clone(), cx);
            }
            let models = SharedModels::default();
            account::init(store.clone(), models.clone(), cx);
            // 设置 NOVA_DEMO 后使用本地演示模型和演示智能体，方便不联网调试界面。
            let demo = std::env::var_os("NOVA_DEMO").is_some();
            let backend: Rc<dyn Backend> = if demo {
                Rc::new(DemoBackend::default())
            } else {
                Rc::new(ModelBackend::new(models.clone()))
            };
            let dir = data_dir().unwrap_or_else(|| std::env::temp_dir().join("nova-ai"));
            let host = if demo {
                DemoHost::shared(&dir)
            } else {
                LocalHost::shared(&dir)
            };
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(initial_bounds(
                    cx.primary_display().map(|display| display.visible_bounds()),
                ))),
                window_min_size: Some(size(px(640.), px(480.))),
                ..Default::default()
            };
            let quit_store = store.clone();
            gpui_kit::open_window(options, cx, move |window, cx| {
                window.set_window_title("Nova AI");
                hotkey::listen(window.window_handle(), cx);
                if minimized {
                    window.minimize_window();
                }
                cx.new(|cx| Workspace::new(backend, models, host, store, notice, window, cx))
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
            if !minimized {
                cx.activate(true);
            }
        });
}

#[cfg(test)]
mod tests {
    use gpui_kit::{
        AssetSource as _, Bounds,
        assets::{AllAssets, IconName},
        point, px, size,
    };

    use super::initial_bounds;

    #[test]
    fn window_fits_the_screen() {
        let large = Bounds::new(point(px(0.), px(0.)), size(px(1920.), px(1040.)));
        assert_eq!(initial_bounds(Some(large)).size, size(px(1100.), px(760.)));
        let small = Bounds::new(point(px(100.), px(0.)), size(px(1024.), px(728.)));
        let window = initial_bounds(Some(small));
        assert_eq!(window.size, size(px(976.), px(680.)));
        assert_eq!(window.origin, point(px(124.), px(24.)));
    }

    #[test]
    fn bundles_icons_beyond_the_defaults() {
        let icon = AllAssets.load(&IconName::Download.path());
        assert!(icon.unwrap().is_some());
    }
}
