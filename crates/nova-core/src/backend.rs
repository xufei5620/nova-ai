use futures_channel::mpsc;

use crate::Message;

/// 后端在一次回复中发出的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    TextDelta(String),
    Completed,
    Failed(String),
}

pub type EventStream = mpsc::UnboundedReceiver<SessionEvent>;
pub type EventSender = mpsc::UnboundedSender<SessionEvent>;

pub fn event_channel() -> (EventSender, EventStream) {
    mpsc::unbounded()
}

/// 产生回复的一方。丢弃返回的流就是取消，后端发送失败后应立即停止工作。
pub trait Backend: 'static {
    fn start(&self, history: &[Message]) -> EventStream;
}
