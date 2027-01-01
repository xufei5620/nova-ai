//! 会话核心：不依赖界面框架。模型接口和编程智能体都实现 [`Backend`]，
//! 输出同一种 [`SessionEvent`] 流。

mod backend;
mod demo;
mod session;

pub use backend::{Backend, EventSender, EventStream, SessionEvent, event_channel};
pub use demo::{DemoBackend, demo_history};
pub use session::{ChatSession, Message, MessageStatus, Role};
