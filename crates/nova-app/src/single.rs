//! 再次打开 Nova AI 时，把已经开着的窗口叫到前面，不开第二个。

use nova_update::Instances;

pub const TITLE: &str = "Nova AI";

/// 已经有一个在运行，并且把它的窗口叫出来了，这个就该退出。
#[cfg(windows)]
pub fn shown_by_another(instances: &Instances) -> bool {
    use std::{thread::sleep, time::Duration};

    // 另一个可能刚启动、窗口还没出来，也可能正在退出，所以等一会儿。
    for _ in 0..30 {
        if instances.alone() {
            return false;
        }
        if platform::show_other(TITLE) {
            return true;
        }
        sleep(Duration::from_millis(100));
    }
    false
}

#[cfg(not(windows))]
pub fn shown_by_another(_: &Instances) -> bool {
    false
}

#[cfg(windows)]
mod platform {
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::{
        Foundation::{CloseHandle, HWND},
        System::Threading::{
            GetCurrentProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
        UI::WindowsAndMessaging::{
            FindWindowExW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SW_RESTORE,
            SetForegroundWindow, ShowWindow,
        },
    };

    /// 找到另一个同样程序的窗口，恢复并放到最前面。
    pub fn show_other(title: &str) -> bool {
        let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
        let mut window: HWND = null_mut();
        loop {
            // SAFETY: 标题以 0 结尾，其余参数可以为空。
            window = unsafe { FindWindowExW(null_mut(), window, null(), title.as_ptr()) };
            if window.is_null() {
                return false;
            }
            if !is_ours(window) {
                continue;
            }
            // SAFETY: 窗口即使刚关掉，这几个调用也只会失败。
            unsafe {
                if IsIconic(window) != 0 {
                    ShowWindow(window, SW_RESTORE);
                }
                SetForegroundWindow(window);
            }
            return true;
        }
    }

    /// 别的程序的窗口也可能叫这个名字，所以还要看是不是同一个程序。
    fn is_ours(window: HWND) -> bool {
        let mut process = 0;
        // SAFETY: `process` 在调用期间有效。
        unsafe { GetWindowThreadProcessId(window, &mut process) };
        // SAFETY: 没有参数。
        if process == 0 || process == unsafe { GetCurrentProcessId() } {
            return false;
        }
        // SAFETY: 只读取窗口的状态。
        if unsafe { IsWindowVisible(window) } == 0 {
            return false;
        }
        let name = |path: &str| path.rsplit('\\').next().unwrap_or(path).to_lowercase();
        let own = std::env::current_exe().unwrap_or_default();
        program(process).is_some_and(|path| name(&path) == name(&own.to_string_lossy()))
    }

    fn program(process: u32) -> Option<String> {
        let mut path = [0u16; 1024];
        let mut length = path.len() as u32;
        // SAFETY: 缓冲区和长度对应，句柄用完就关。
        let found = unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process);
            if handle.is_null() {
                return None;
            }
            let found = QueryFullProcessImageNameW(handle, 0, path.as_mut_ptr(), &mut length);
            CloseHandle(handle);
            found
        };
        (found != 0).then(|| String::from_utf16_lossy(&path[..length as usize]))
    }

    #[cfg(test)]
    mod tests {
        use super::{program, show_other};

        #[test]
        fn finds_only_windows_of_the_same_program() {
            let own = program(std::process::id()).unwrap();
            assert!(own.to_lowercase().ends_with(".exe"), "{own}");
            assert!(!show_other("Nova AI test window that does not exist"));
        }
    }
}
