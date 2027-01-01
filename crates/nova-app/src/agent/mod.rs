//! Claude Code 和 Codex 的界面：会话、权限审批和改动审阅。

mod changes;
mod commands;
mod host;
mod labels;
mod question;
mod steps;
mod view;

pub use changes::{ChangesEvent, ChangesView};
pub use host::{AgentHost, DemoHost, LocalHost};
pub use labels::brand_icon;
pub use view::{AgentEventKind, AgentView, Restored};
