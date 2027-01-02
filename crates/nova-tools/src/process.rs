use std::{
    io,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use crate::Settings;

/// 正在使用这份设置的程序名字，不重复。
pub fn running(settings: Settings) -> Vec<String> {
    let wanted: &[(&str, &str)] = match settings {
        Settings::Codex => &[("codex", "Codex"), ("chatgpt", "ChatGPT")],
        Settings::ClaudeCode => &[("claude", "Claude Code")],
    };
    among(wanted)
}

/// 这些程序里正开着的，返回给用户看的名字。
pub fn among(wanted: &[(&str, &str)]) -> Vec<String> {
    let names = names();
    wanted
        .iter()
        .filter(|(program, _)| names.iter().any(|name| name == program))
        .map(|(_, label)| label.to_string())
        .collect()
}

/// 所有进程的文件名，小写，不带 `.exe`。
#[cfg(windows)]
fn names() -> Vec<String> {
    crate::windows::process_names()
        .into_iter()
        .map(|name| {
            let name = name.to_lowercase();
            name.strip_suffix(".exe").unwrap_or(&name).to_string()
        })
        .collect()
}

#[cfg(not(windows))]
fn names() -> Vec<String> {
    let entries = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    entries
        .filter_map(|entry| std::fs::read_to_string(entry.path().join("comm")).ok())
        .map(|name| name.trim().to_lowercase())
        .collect()
}

/// 运行一个命令并收集输出，不弹出窗口，超时就结束它。
pub fn run(command: &mut Command, timeout: Duration) -> io::Result<Output> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(::windows::Win32::System::Threading::CREATE_NO_WINDOW.0);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // 先开始读，否则输出占满管道后子进程会卡住。
    let stdout = child.stdout.take().map(read_all);
    let stderr = child.stderr.take().map(read_all);
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::ErrorKind::TimedOut.into());
        }
        thread::sleep(Duration::from_millis(20));
    };
    let join = |reader: Option<thread::JoinHandle<Vec<u8>>>| {
        reader.and_then(|r| r.join().ok()).unwrap_or_default()
    };
    Ok(Output {
        status,
        stdout: join(stdout),
        stderr: join(stderr),
    })
}

fn read_all(mut pipe: impl io::Read + Send + 'static) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = pipe.read_to_end(&mut buffer);
        buffer
    })
}
