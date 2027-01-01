//! 编程智能体。通过 ACP（Agent Client Protocol）驱动 Claude Code 和 Codex，
//! 不依赖界面框架。适配器是外部的 Node.js 进程。

mod client;
mod demo;
mod kind;
mod patch;
mod process;
mod protocol;
mod setup;
mod snapshot;
mod transcript;

pub use client::{AgentHandle, AgentRequest, connect};
pub use demo::connect_demo;
pub use kind::{AgentKind, Gateway};
pub use patch::{file_patch, preview_change, relative_path};
pub use protocol::{
    AgentEvent, ChoiceKind, ConfigChoice, ConfigOption, FileChange, LoginMethod, PermissionChoice,
    PermissionRequest, PlanStep, PlanStepStatus, ToolKind, ToolStatus, ToolUpdate, TurnEnd,
};
pub use setup::{AgentCommand, Setup, check, install, open_login};
pub use snapshot::{Snapshot, SnapshotError};
pub use transcript::{Entry, ToolCall, Transcript};
