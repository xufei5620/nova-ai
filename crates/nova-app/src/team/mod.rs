//! 几个 AI 分工的界面：安排人、看进度、处理审批、看结果并放进文件夹。

mod form;
mod view;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use futures_channel::mpsc::UnboundedReceiver;
use nova_agents::{
    AgentCommand, AgentEvent, AgentHandle, AgentKind, InstallStep, SessionStart, Setup, Snapshot,
};
use nova_team::Disk;

use crate::agent::AgentHost;

pub use view::{TeamEvent, TeamView};

/// 存在数据库里的“智能体”名字，和 Claude Code、Codex 的会话用同一张表。
pub const KEY: &str = "team";

/// 这次协作用的文件夹，由会话编号决定。
pub fn disk(host: &dyn AgentHost, id: &str, folder: PathBuf) -> Disk {
    let short = id.get(..8).unwrap_or(id);
    Disk::new(host.copies().join(short), host.snapshots().join(id), folder)
}

/// 成员的改动记录和整个团队存在一起，相同的文件不重复存。
struct MemberHost {
    inner: Arc<dyn AgentHost>,
    store: PathBuf,
    /// 用户选的文件夹。成员在它的副本里工作，信任过它就不用每个成员再问。
    folder: PathBuf,
}

impl AgentHost for MemberHost {
    fn check(&self, kind: AgentKind) -> Setup {
        self.inner.check(kind)
    }

    fn install(
        &self,
        kind: AgentKind,
        reuse: bool,
        progress: &dyn Fn(InstallStep) -> bool,
    ) -> Result<(), String> {
        self.inner.install(kind, reuse, progress)
    }

    fn connect(
        &self,
        kind: AgentKind,
        command: AgentCommand,
        cwd: PathBuf,
        start: SessionStart,
    ) -> (AgentHandle, UnboundedReceiver<AgentEvent>) {
        self.inner.connect(kind, command, cwd, start)
    }

    fn is_demo(&self) -> bool {
        self.inner.is_demo()
    }

    fn snapshots(&self) -> &Path {
        &self.store
    }

    fn trusted<'a>(&'a self, _: &'a Path) -> &'a Path {
        &self.folder
    }

    fn snapshot(&self, session: &str, cwd: &Path) -> Snapshot {
        Snapshot::new(self.store.clone(), cwd.to_path_buf()).named(&format!("view-{session}"))
    }
}
