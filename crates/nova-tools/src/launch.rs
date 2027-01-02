use std::{path::Path, process::Command, time::Duration};

use nova_core::tr;

use crate::{
    Error, Machine, Method, Tool,
    detect::{CHATGPT_FAMILY, CLAUDE_FAMILY},
    find,
};

/// 刚打开的程序。
#[derive(Debug)]
pub struct Started {
    pid: u32,
}

impl Started {
    /// 等一小会儿看它是不是马上退出了。还在运行时返回 `None`。在后台调用。
    pub fn exit_code(&self, wait: Duration) -> Option<u32> {
        #[cfg(windows)]
        return crate::windows::exit_code(self.pid, wait);
        #[cfg(not(windows))]
        {
            let _ = (self.pid, wait);
            None
        }
    }
}

/// 打开工具。这里不做任何检查，点了马上开；检查平时在后台用 `status` 做好。
pub fn open(machine: &Machine, tool: Tool, folder: &Path) -> Result<Started, Error> {
    let pid = match tool {
        // 点了马上开，不先查装没装。
        Tool::ChatGpt => desktop(&format!("{CHATGPT_FAMILY}!App"))?,
        _ => {
            let found = find(machine, tool).ok_or(Error::NotInstalled)?;
            if found.method == Method::Package {
                let pid = desktop(&format!("{CLAUDE_FAMILY}!Claude"))?;
                return Ok(Started { pid });
            }
            let mut command = Command::new(found.path);
            command.current_dir(folder);
            #[cfg(windows)]
            if tool.is_command_line() {
                use std::os::windows::process::CommandExt as _;
                // 命令行工具要有自己的窗口。
                command.creation_flags(::windows::Win32::System::Threading::CREATE_NEW_CONSOLE.0);
            }
            command.spawn()?.id()
        }
    };
    Ok(Started { pid })
}

#[cfg(windows)]
fn desktop(app: &str) -> Result<u32, Error> {
    crate::windows::activate(app)
}

#[cfg(not(windows))]
fn desktop(_: &str) -> Result<u32, Error> {
    Err(Error::Unsupported)
}

/// 用大白话解释为什么一打开就退出。正常退出时没有说明。
pub fn explain_exit(code: u32) -> Option<String> {
    let reason = match code {
        0 => return None,
        0xC000_0135 | 0xC000_0139 => tr(
            "电脑缺少微软运行库，装上 Microsoft Visual C++ 运行库后再打开",
            "A Microsoft runtime is missing. Install the Microsoft Visual C++ Redistributable, then try again",
        ),
        0xC000_0142 => tr(
            "程序没能启动，重启电脑后再试",
            "The app could not start. Restart the computer and try again",
        ),
        0xC000_0005 | 0xC000_0409 | 0x8000_0003 => tr(
            "程序自己崩溃了，多半是这个版本的问题，要等官方更新",
            "The app crashed. This is likely a problem with this version that its maker has to fix",
        ),
        _ => tr("程序打开后马上退出了", "The app closed right after opening"),
    };
    Some(format!("{reason} (0x{code:08X})"))
}
