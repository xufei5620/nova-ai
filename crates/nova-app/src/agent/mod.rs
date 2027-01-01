//! 编程智能体的界面：会话、权限审批和改动审阅。

mod changes;
mod host;
mod labels;
mod view;

pub use host::{AgentHost, DemoHost, LocalHost};
pub use labels::brand_icon;
pub use view::{AgentEventKind, AgentView, Restored, Services};
