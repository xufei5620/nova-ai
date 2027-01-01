use gpui_kit::{
    App, Hsla, Window,
    component::{ActiveTheme as _, Theme, ThemeMode, button::ButtonCustomVariant},
};
use nova_core::tr;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Self::System => tr("跟随系统", "System"),
            Self::Light => tr("浅色", "Light"),
            Self::Dark => tr("深色", "Dark"),
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn from_key(key: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|c| c.key() == key)
            .unwrap_or_default()
    }

    pub fn apply(self, window: &mut Window, cx: &mut App) {
        match self {
            Self::System => Theme::sync_system_appearance(Some(window), cx),
            Self::Light => Theme::change(ThemeMode::Light, Some(window), cx),
            Self::Dark => Theme::change(ThemeMode::Dark, Some(window), cx),
        }
        // 系统主题变化时，GPUI 在通知应用之后才按系统设置标题栏，所以等到下一帧再改。
        #[cfg(all(windows, not(test)))]
        window.on_next_frame(|window, cx| set_title_bar_dark(window, cx.theme().is_dark()));
    }
}

/// GPUI 的标题栏只跟随系统，这里让它跟随应用主题。失败时只影响标题栏颜色。
///
/// Windows 10 改了属性也不重画标题栏，要等窗口的激活状态变化。所以再让标题栏按
/// 相反的状态和实际状态各画一次。用 `PostMessageW` 是为了不在 GPUI 处理事件时重入窗口过程。
#[cfg(all(windows, not(test)))]
fn set_title_bar_dark(window: &Window, dark: bool) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::{
        Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute},
        UI::WindowsAndMessaging::{PostMessageW, WM_NCACTIVATE},
    };

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let hwnd = handle.hwnd.get() as _;
    let active = window.is_window_active();
    let dark = i32::from(dark);
    // SAFETY：窗口在本次调用期间有效；属性值是一个 BOOL，大小与类型一致；消息不带指针。
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&raw const dark).cast(),
            size_of::<i32>() as u32,
        );
        for active in [!active, active] {
            PostMessageW(hwnd, WM_NCACTIVATE, usize::from(active), 0);
        }
    }
}

/// 侧边栏最下面一行的按钮：平时和侧边栏融为一体，鼠标放上去才有底色。
pub fn quiet(color: Hsla, cx: &App) -> ButtonCustomVariant {
    let fill = cx.theme().foreground;
    ButtonCustomVariant::new(cx)
        .foreground(color)
        .hover(fill.opacity(0.08))
        .active(fill.opacity(0.14))
}
