use std::{
    path::Path,
    process::{Output, Stdio},
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use nova_core::tr;
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use tokio::runtime::Runtime;

use crate::AgentCommand;

pub(crate) fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("nova-agents")
            .enable_all()
            .build()
            .expect("无法启动智能体线程")
    })
}

/// 启动适配器。结束时连同它启动的子进程一起结束。
pub(crate) fn spawn(command: &AgentCommand, cwd: &Path) -> std::io::Result<Box<dyn ChildWrapper>> {
    if !cwd.is_dir() {
        return Err(std::io::Error::other(format!(
            "{} ({})",
            tr(
                "找不到这个文件夹，可能已经改名、移走或删除",
                "This folder cannot be found. It may have been renamed, moved or deleted",
            ),
            cwd.display()
        )));
    }
    let mut wrap = CommandWrap::with_new(&command.program, |process| {
        process
            .args(&command.args)
            .envs(command.env.iter().map(|(key, value)| (key, value)))
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
    });
    #[cfg(windows)]
    {
        use process_wrap::tokio::{CreationFlags, JobObject};
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        wrap.wrap(CreationFlags(CREATE_NO_WINDOW.0)).wrap(JobObject);
    }
    #[cfg(unix)]
    wrap.wrap(process_wrap::tokio::ProcessGroup::leader());
    wrap.wrap(KillOnDrop).spawn()
}

/// 程序要退出了，[`run_while`] 里的命令马上结束。
static LEAVING: AtomicBool = AtomicBool::new(false);

/// 退出前调用：停下正在运行的安装，否则它会留在后台，下次打开时和新的安装抢同一个文件夹。
/// 等到它们都停下，最多等 `limit`。
pub fn stop_all(limit: Duration) {
    LEAVING.store(true, Ordering::Relaxed);
    let deadline = Instant::now() + limit;
    while RUNNING.load(Ordering::Relaxed) > 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
}

/// 正在运行的命令有几个。
static RUNNING: AtomicUsize = AtomicUsize::new(0);

struct Running;

impl Running {
    fn start() -> Self {
        RUNNING.fetch_add(1, Ordering::Relaxed);
        Self
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::Relaxed);
    }
}

/// 同步运行一个命令并收集输出，不弹出控制台窗口。超时就结束它。
pub(crate) fn run(
    command: &mut std::process::Command,
    timeout: Duration,
) -> std::io::Result<Output> {
    run_while(command, timeout, &|| true)
}

/// 同 [`run`]，运行期间反复调用 `wanted`，返回 `false` 就结束它。
pub(crate) fn run_while(
    command: &mut std::process::Command,
    timeout: Duration,
    wanted: &dyn Fn() -> bool,
) -> std::io::Result<Output> {
    hide_console(command);
    let running = Running::start();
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
        let late = Instant::now() >= deadline;
        if late || LEAVING.load(Ordering::Relaxed) || !wanted() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(if late {
                std::io::ErrorKind::TimedOut.into()
            } else {
                std::io::ErrorKind::Interrupted.into()
            });
        }
        thread::sleep(Duration::from_millis(10));
    };
    drop(running);
    let join = |reader: Option<thread::JoinHandle<Vec<u8>>>| {
        reader.and_then(|r| r.join().ok()).unwrap_or_default()
    };
    Ok(Output {
        status,
        stdout: join(stdout),
        stderr: join(stderr),
    })
}

fn read_all(mut pipe: impl std::io::Read + Send + 'static) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = pipe.read_to_end(&mut buffer);
        buffer
    })
}

/// 刚写好的文件可能正被安全软件检查，Windows 上这时改名会失败，稍等再试。
pub(crate) fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    for _ in 0..20 {
        match std::fs::rename(from, to) {
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                thread::sleep(Duration::from_millis(500));
            }
            result => return result,
        }
    }
    std::fs::rename(from, to)
}

#[cfg(windows)]
fn hide_console(command: &mut std::process::Command) {
    use std::os::windows::process::CommandExt as _;
    command.creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0);
}

#[cfg(not(windows))]
fn hide_console(_: &mut std::process::Command) {}
