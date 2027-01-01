use std::time::Duration;

/// 键盘和鼠标多久没有动过，包括在其他程序里的操作。
#[cfg(windows)]
pub fn idle_time() -> Duration {
    use windows_sys::Win32::{
        System::SystemInformation::GetTickCount,
        UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
    };
    let mut info = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: 结构体大小已经填好，两个函数都没有其他要求。
    let now = unsafe {
        if GetLastInputInfo(&mut info) == 0 {
            return Duration::ZERO;
        }
        GetTickCount()
    };
    // 计数每 49.7 天回到零。
    Duration::from_millis(now.wrapping_sub(info.dwTime).into())
}

#[cfg(not(windows))]
pub fn idle_time() -> Duration {
    Duration::ZERO
}
