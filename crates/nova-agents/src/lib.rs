//! 编程智能体。通过 ACP（Agent Client Protocol）驱动 Claude Code 和 Codex，
//! 不依赖界面框架。适配器是外部的 Node.js 进程。

mod client;
mod demo;
mod failure;
mod kind;
mod merge;
mod node;
mod patch;
mod process;
mod protocol;
mod proxy;
mod setup;
mod snapshot;
mod transcript;

pub use client::{AgentHandle, AgentRequest, SessionStart, connect};
pub use demo::connect_demo;
pub use kind::{AgentKind, Approval};
pub use merge::{Conflict, Merged};
pub use patch::{file_patch, preview_change, relative_path};
pub use protocol::{
    AgentEvent, ChoiceKind, ConfigChoice, ConfigOption, FieldAnswer, FileChange, LoginMethod,
    PermissionChoice, PermissionRequest, PlanStep, PlanStepStatus, Prompt, QuestionChoice,
    QuestionField, QuestionRequest, SlashCommand, ToolKind, ToolStatus, ToolUpdate, TurnEnd,
    question_request,
};
pub use setup::{AgentCommand, InstallStep, Setup, check, install, open_login};
pub use snapshot::{Snapshot, SnapshotError};
pub use transcript::{Entry, ToolCall, Transcript};
