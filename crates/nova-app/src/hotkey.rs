//! 全局快捷键：在任何程序里唤起或收起窗口。目前只有 Windows 实现。

use nova_core::tr;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HotkeyChoice {
    #[default]
    CtrlShiftSpace,
    CtrlAltN,
    AltSpace,
    Off,
}

impl HotkeyChoice {
    pub const ALL: [Self; 4] = [
        Self::CtrlShiftSpace,
        Self::CtrlAltN,
        Self::AltSpace,
        Self::Off,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::CtrlShiftSpace => "Ctrl+Shift+Space",
            Self::CtrlAltN => "Ctrl+Alt+N",
            Self::AltSpace => "Alt+Space",
            Self::Off => tr("关闭", "Off"),
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::CtrlShiftSpace => "ctrl-shift-space",
            Self::CtrlAltN => "ctrl-alt-n",
            Self::AltSpace => "alt-space",
        }
    }

    pub fn from_key(key: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|c| c.key() == key)
            .unwrap_or_default()
    }
}

#[cfg(windows)]
mod platform {
    use futures_util::StreamExt as _;
    use global_hotkey::{
        GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
        hotkey::{Code, HotKey, Modifiers},
    };
    use gpui_kit::{AnyWindowHandle, App, AsyncApp};

    use super::HotkeyChoice;

    impl HotkeyChoice {
        fn hotkey(self) -> Option<HotKey> {
            let (modifiers, code) = match self {
                Self::Off => return None,
                Self::CtrlShiftSpace => (Modifiers::CONTROL | Modifiers::SHIFT, Code::Space),
                Self::CtrlAltN => (Modifiers::CONTROL | Modifiers::ALT, Code::KeyN),
                Self::AltSpace => (Modifiers::ALT, Code::Space),
            };
            Some(HotKey::new(Some(modifiers), code))
        }
    }

    /// 要在有消息循环的主线程上创建，并一直保留。
    #[derive(Default)]
    pub struct Hotkeys {
        manager: Option<GlobalHotKeyManager>,
        current: Option<HotKey>,
    }

    impl Hotkeys {
        /// 换成新的快捷键。被其他程序占用时返回 `false`，旧的也不再生效。
        pub fn set(&mut self, choice: HotkeyChoice) -> bool {
            if let (Some(manager), Some(old)) = (&self.manager, self.current.take()) {
                let _ = manager.unregister(old);
            }
            let Some(hotkey) = choice.hotkey() else {
                return true;
            };
            if self.manager.is_none() {
                self.manager = GlobalHotKeyManager::new().ok();
            }
            let registered = self
                .manager
                .as_ref()
                .is_some_and(|manager| manager.register(hotkey).is_ok());
            self.current = registered.then_some(hotkey);
            registered
        }
    }

    /// 按下快捷键时唤起窗口；窗口已经在最前面就最小化。
    pub fn listen(window: AnyWindowHandle, cx: &mut App) {
        let (tx, mut pressed) = futures_channel::mpsc::unbounded();
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            if event.state() == HotKeyState::Pressed {
                let _ = tx.unbounded_send(());
            }
        }));
        cx.spawn(async move |cx: &mut AsyncApp| {
            while pressed.next().await.is_some() {
                let toggled = window.update(cx, |_, window, _| {
                    if window.is_window_active() {
                        window.minimize_window();
                    } else {
                        window.activate_window();
                    }
                });
                if toggled.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    #[cfg(test)]
    mod tests {
        use super::{HotkeyChoice, Hotkeys};

        #[test]
        fn registers_replaces_and_releases() {
            let mut hotkeys = Hotkeys::default();
            assert!(hotkeys.set(HotkeyChoice::CtrlAltN));
            assert!(!Hotkeys::default().set(HotkeyChoice::CtrlAltN), "已占用");
            assert!(hotkeys.set(HotkeyChoice::Off));
            assert!(Hotkeys::default().set(HotkeyChoice::CtrlAltN), "已释放");
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use gpui_kit::{AnyWindowHandle, App};

    #[derive(Default)]
    pub struct Hotkeys(());

    impl Hotkeys {
        pub fn set(&mut self, _: super::HotkeyChoice) -> bool {
            true
        }
    }

    pub fn listen(_: AnyWindowHandle, _: &mut App) {}
}

pub use platform::{Hotkeys, listen};
