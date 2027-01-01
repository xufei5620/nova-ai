use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use futures_channel::mpsc::UnboundedReceiver;
use nova_agents::{
    AgentCommand, AgentEvent, AgentHandle, AgentKind, InstallStep, SessionStart, Setup, Snapshot,
    check, connect, connect_demo, install,
};

/// Claude Code 和 Codex 从哪里来。换成演示或测试用的实现时，界面不变。
pub trait AgentHost: Send + Sync + 'static {
    /// 检查能否启动，会运行外部程序，在后台线程上调用。
    fn check(&self, kind: AgentKind) -> Setup;
    /// 下载适配器，在后台线程上调用。
    fn install(
        &self,
        kind: AgentKind,
        reuse: bool,
        progress: &dyn Fn(InstallStep),
    ) -> Result<(), String>;
    fn connect(
        &self,
        kind: AgentKind,
        command: AgentCommand,
        cwd: PathBuf,
        start: SessionStart,
    ) -> (AgentHandle, UnboundedReceiver<AgentEvent>);
    /// 存放各会话改动记录的文件夹。
    fn snapshots(&self) -> &Path;

    /// 存放分工协作的副本的文件夹。名字要短，Windows 上路径太长时有的工具会出错。
    fn copies(&self) -> PathBuf {
        self.snapshots().with_file_name("teams")
    }

    fn snapshot(&self, session: &str, cwd: &Path) -> Snapshot {
        Snapshot::new(self.snapshots().join(session), cwd.to_path_buf())
    }
}

/// 在本机运行 Claude Code 和 Codex。
pub struct LocalHost {
    adapters: PathBuf,
    snapshots: PathBuf,
}

impl LocalHost {
    pub fn shared(data_dir: &Path) -> Arc<dyn AgentHost> {
        Arc::new(Self {
            adapters: data_dir.join("agents"),
            snapshots: data_dir.join("snapshots"),
        })
    }
}

impl AgentHost for LocalHost {
    fn check(&self, kind: AgentKind) -> Setup {
        check(kind, &self.adapters)
    }

    fn install(
        &self,
        kind: AgentKind,
        reuse: bool,
        progress: &dyn Fn(InstallStep),
    ) -> Result<(), String> {
        install(kind, &self.adapters, reuse, progress)
    }

    fn connect(
        &self,
        kind: AgentKind,
        command: AgentCommand,
        cwd: PathBuf,
        start: SessionStart,
    ) -> (AgentHandle, UnboundedReceiver<AgentEvent>) {
        connect(kind, command, cwd, start)
    }

    fn snapshots(&self) -> &Path {
        &self.snapshots
    }
}

/// 演示模式：不需要安装和登录。
pub struct DemoHost {
    snapshots: PathBuf,
}

impl DemoHost {
    pub fn shared(data_dir: &Path) -> Arc<dyn AgentHost> {
        Arc::new(Self {
            snapshots: data_dir.join("snapshots"),
        })
    }
}

impl AgentHost for DemoHost {
    fn check(&self, _: AgentKind) -> Setup {
        Setup::Ready(AgentCommand {
            program: PathBuf::new(),
            args: Vec::new(),
            env: Vec::new(),
        })
    }

    fn install(&self, _: AgentKind, _: bool, _: &dyn Fn(InstallStep)) -> Result<(), String> {
        Ok(())
    }

    fn connect(
        &self,
        _: AgentKind,
        _: AgentCommand,
        cwd: PathBuf,
        _: SessionStart,
    ) -> (AgentHandle, UnboundedReceiver<AgentEvent>) {
        connect_demo(cwd)
    }

    fn snapshots(&self) -> &Path {
        &self.snapshots
    }
}
