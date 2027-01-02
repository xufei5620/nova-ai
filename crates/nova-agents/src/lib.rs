//! 编程智能体。通过 ACP（Agent Client Protocol）驱动 Claude Code、Codex、Grok Build、
//! DeepSeek、WorkBuddy 和 Antigravity，不依赖界面框架。它们都是外部进程。

mod adapt;
mod client;
mod demo;
mod failure;
mod guard;
mod history;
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
mod trust;

pub use client::{AgentHandle, AgentRequest, SessionStart, connect};
pub use demo::connect_demo;
pub use history::{History, Preview, Turn, Undone};
pub use kind::{AgentKind, Approval, Gateway};
pub use merge::{Conflict, Merged};
pub use patch::{file_patch, preview_change, relative_path};
pub use process::stop_all;
pub use protocol::{
    AgentEvent, ChoiceKind, ConfigChoice, ConfigOption, FieldAnswer, FileChange, LoginMethod,
    PermissionChoice, PermissionRequest, PlanStep, PlanStepStatus, Prompt, QuestionChoice,
    QuestionField, QuestionRequest, SlashCommand, ToolKind, ToolStatus, ToolUpdate, TurnEnd,
    question_request,
};
pub use setup::{AgentCommand, InstallStep, Setup, check, install, open_login};
pub use snapshot::{Snapshot, SnapshotError};
pub use transcript::{Entry, ToolCall, Transcript};
pub use trust::{AutoRun, auto_run};
