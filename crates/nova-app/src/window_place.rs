//! 窗口的大小和位置：第一次按屏幕来，之后记住用户上次的。

use std::{cell::RefCell, time::Duration};

use gpui_kit::{App, Bounds, Context, DisplayId, Pixels, Window, WindowBounds, point, px, size};
use nova_store::Store;

const KEY: &str = "window";

/// 四周留出标题栏和边框的余量。
const MARGIN: f32 = 48.;

/// 打开时用的大小、位置和屏幕。
pub fn restore(store: &Store, cx: &App) -> (WindowBounds, Option<DisplayId>) {
    let saved = futures_executor::block_on(store.setting(KEY));
    let saved = saved.ok().and_then(Result::ok).flatten();
    let mut screens = Vec::new();
    for display in cx.primary_display().into_iter().chain(cx.displays()) {
        screens.push((display.visible_bounds(), display.id()));
    }
    let areas: Vec<_> = screens.iter().map(|(area, _)| *area).collect();
    let (bounds, screen) = place(saved.as_deref().and_then(parse), &areas);
    (bounds, screen.map(|index| screens[index].1))
}

/// 窗口移动或改变大小后保存。拖动时会连续变化，停下来才写。
pub fn remember<T: 'static>(store: Store, window: &mut Window, cx: &mut Context<T>) {
    // 换成新的任务时，旧的会被取消。
    let saving = RefCell::new(None);
    cx.observe_window_bounds(window, move |_, window, cx| {
        let store = store.clone();
        saving.replace(Some(cx.spawn_in(window, async move |_, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            let _ = cx.update(|window, _| {
                if let Some(text) = format(window.window_bounds()) {
                    drop(store.set_setting(KEY, text));
                }
            });
        })));
    })
    .detach();
}

/// 第一块屏幕是主屏幕。上次的位置已经不在任何屏幕上时，回到主屏幕中间。
fn place(
    saved: Option<(Bounds<Pixels>, bool)>,
    screens: &[Bounds<Pixels>],
) -> (WindowBounds, Option<usize>) {
    let Some(main) = screens.first() else {
        let wanted = size(px(1100.), px(760.));
        let bounds = Bounds::new(Default::default(), wanted);
        return (WindowBounds::Windowed(bounds), None);
    };
    if let Some((bounds, maximized)) = saved {
        let middle = bounds.center();
        if let Some(index) = screens.iter().position(|area| area.contains(&middle)) {
            let bounds = fit(bounds, screens[index]);
            let bounds = match maximized {
                true => WindowBounds::Maximized(bounds),
                false => WindowBounds::Windowed(bounds),
            };
            return (bounds, Some(index));
        }
    }
    let wanted = size(
        (main.size.width * 0.8).clamp(px(1100.), px(1680.)),
        (main.size.height * 0.88).clamp(px(760.), px(1120.)),
    );
    let room = main.size - size(px(MARGIN), px(MARGIN));
    let bounds = Bounds::centered_at(main.center(), wanted.min(&room));
    (WindowBounds::Windowed(bounds), Some(0))
}

/// 缩小或挪动，让整个窗口都在屏幕里。
fn fit(bounds: Bounds<Pixels>, area: Bounds<Pixels>) -> Bounds<Pixels> {
    let size = bounds.size.min(&area.size);
    let last = area.bottom_right() - point(size.width, size.height);
    let origin = bounds.origin.max(&area.origin).min(&last);
    Bounds::new(origin, size)
}

/// 全屏不记，下次还是普通窗口。
fn format(bounds: WindowBounds) -> Option<String> {
    let (bounds, maximized) = match bounds {
        WindowBounds::Windowed(bounds) => (bounds, 0),
        WindowBounds::Maximized(bounds) => (bounds, 1),
        WindowBounds::Fullscreen(_) => return None,
    };
    let (x, y) = (bounds.origin.x.as_f32(), bounds.origin.y.as_f32());
    let (w, h) = (bounds.size.width.as_f32(), bounds.size.height.as_f32());
    Some(format!("{x} {y} {w} {h} {maximized}"))
}

fn parse(text: &str) -> Option<(Bounds<Pixels>, bool)> {
    let numbers: Vec<f32> = text.split(' ').map_while(|n| n.parse().ok()).collect();
    let [x, y, w, h, maximized] = numbers[..] else {
        return None;
    };
    let usable = numbers.iter().all(|n| n.is_finite()) && w >= 200. && h >= 200.;
    let bounds = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
    usable.then_some((bounds, maximized == 1.))
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Bounds, Pixels, WindowBounds, point, px, size};

    use super::{format, parse, place};

    fn area(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn first_window_follows_the_screen() {
        let first = |screen| place(None, &[screen]).0.get_bounds();
        assert_eq!(
            first(area(0., 0., 1920., 1000.)),
            area(192., 60., 1536., 880.)
        );
        assert_eq!(
            first(area(0., 0., 3840., 2100.)).size,
            size(px(1680.), px(1120.))
        );
        let small = first(area(100., 0., 1024., 728.));
        assert_eq!(small, area(124., 24., 976., 680.), "不能超出小屏幕");
    }

    #[test]
    fn returns_to_the_last_place() {
        let screens = [area(0., 0., 1920., 1040.), area(1920., 0., 1280., 720.)];
        let saved = |text| place(parse(text), &screens);
        let second = WindowBounds::Maximized(area(2000., 50., 1000., 600.));
        assert_eq!(format(second).as_deref(), Some("2000 50 1000 600 1"));
        assert_eq!(saved("2000 50 1000 600 1"), (second, Some(1)));
        // 屏幕变小后要缩回来。
        let shrunk = saved("1900 -20 1500 800 0");
        assert_eq!(
            shrunk,
            (
                WindowBounds::Windowed(area(1920., 0., 1280., 720.)),
                Some(1)
            )
        );
        for gone in ["5000 50 1000 600 0", "-32000 -32000 1000 600 0", "坏的", ""] {
            assert_eq!(saved(gone), place(None, &screens), "{gone}");
        }
    }
}
