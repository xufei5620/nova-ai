use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
};

use futures_channel::mpsc::UnboundedReceiver;
use nova_agents::{
    AgentCommand, AgentEvent, AgentHandle, AgentKind, InstallStep, SessionStart, Setup, Snapshot,
    check, connect, connect_demo, install,
};
use nova_store::load_api_key;

use crate::model::Provider;

/// Claude Code、Codex 等工具从哪里来。换成演示或测试用的实现时，界面不变。
pub trait AgentHost: Send + Sync + 'static {
    /// 检查能否启动，会运行外部程序，在后台线程上调用。
    fn check(&self, kind: AgentKind) -> Setup;
    /// 下载适配器，在后台线程上调用。`progress` 返回 `false` 就停下。
    fn install(
        &self,
        kind: AgentKind,
        reuse: bool,
        progress: &dyn Fn(InstallStep) -> bool,
    ) -> Result<(), String>;
    fn connect(
        &self,
        kind: AgentKind,
        command: AgentCommand,
        cwd: PathBuf,
        start: SessionStart,
    ) -> (AgentHandle, UnboundedReceiver<AgentEvent>);
    /// 演示用的模型名不能和真实的记在一起。
    fn is_demo(&self) -> bool {
        false
    }
    /// 存放各会话改动记录的文件夹。
    fn snapshots(&self) -> &Path;

    /// 用户信任的是哪个文件夹。
    fn trusted<'a>(&'a self, cwd: &'a Path) -> &'a Path {
        cwd
    }

    /// 存放分工协作的副本的文件夹。名字要短，Windows 上路径太长时有的工具会出错。
    fn copies(&self) -> PathBuf {
        self.snapshots().with_file_name("teams")
    }

    fn snapshot(&self, session: &str, cwd: &Path) -> Snapshot {
        Snapshot::new(self.snapshots().join(session), cwd.to_path_buf())
    }
}

/// 在本机运行这些工具。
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
        progress: &dyn Fn(InstallStep) -> bool,
    ) -> Result<(), String> {
        install(kind, &self.adapters, reuse, progress)
    }

    fn connect(
        &self,
        kind: AgentKind,
        mut command: AgentCommand,
        cwd: PathBuf,
        start: SessionStart,
    ) -> (AgentHandle, UnboundedReceiver<AgentEvent>) {
        if kind == AgentKind::DeepSeek {
            command.env.extend(deepseek_key());
        }
        connect(kind, command, cwd, start)
    }

    fn snapshots(&self) -> &Path {
        &self.snapshots
    }
}

/// DeepSeek 没有登录，用户在设置里为官方接口填过的密钥直接给它用。
/// 电脑上已经配好环境变量时不插手，免得把密钥发到别的地址。
fn deepseek_key() -> Option<(OsString, OsString)> {
    const KEY: &str = "DEEPSEEK_API_KEY";
    if [KEY, "DEEPSEEK_BASE_URL"]
        .iter()
        .any(|name| env::var_os(name).is_some())
    {
        return None;
    }
    let key = load_api_key(Provider::DeepSeek.default_url()).ok()??;
    (!key.is_empty()).then(|| (KEY.into(), key.into()))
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
    fn is_demo(&self) -> bool {
        true
    }

    fn check(&self, _: AgentKind) -> Setup {
        Setup::Ready(AgentCommand {
            program: PathBuf::new(),
            args: Vec::new(),
            env: Vec::new(),
        })
    }

    fn install(
        &self,
        _: AgentKind,
        _: bool,
        _: &dyn Fn(InstallStep) -> bool,
    ) -> Result<(), String> {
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
