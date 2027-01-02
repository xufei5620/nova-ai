use futures_channel::mpsc;

use crate::{Attachment, Drawing, Message, Note};

/// 后端在一次回复中发出的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    TextDelta(String),
    /// 模型的思考过程，与正文分开显示，也不会发回给模型。
    ReasoningDelta(String),
    /// 模型生成的图片。
    Attachment(Attachment),
    /// 图片画好了，但没能从这个链接取下来，不用重画就能再取。后面一定还有失败的原因。
    Undelivered {
        link: String,
        reason: String,
    },
    /// 新的一件事，或者对同一编号的更新。
    Note(Note),
    Completed,
    Failed(String),
    /// 系统代理用不了。用户同意后可以改为直连再试。
    ProxyFailed(String),
}

pub type EventStream = mpsc::UnboundedReceiver<SessionEvent>;
pub type EventSender = mpsc::UnboundedSender<SessionEvent>;

pub fn event_channel() -> (EventSender, EventStream) {
    mpsc::unbounded()
}

/// 产生回复的一方。丢弃返回的流就是取消，后端发送失败后应立即停止工作。
pub trait Backend: 'static {
    fn start(&self, history: &[Message]) -> EventStream;

    /// 下一条回复会由哪个模型写，用来显示在回复旁边。
    fn model(&self) -> Option<String> {
        None
    }

    /// 给对话起一个简短的标题。不支持时返回 `None`。
    fn title(&self, _history: &[Message]) -> Option<EventStream> {
        None
    }

    /// 下一张图片会由哪个模型画。没有能画图的模型时返回 `None`。
    fn drawing_model(&self) -> Option<String> {
        None
    }

    /// `model` 是否是画图的模型，写法和 [`drawing_model`](Self::drawing_model) 一样。
    fn can_draw(&self, model: &str) -> bool {
        self.drawing_model().as_deref() == Some(model)
    }

    /// 画图的模型能不能照着给的图片改。
    fn can_rework(&self) -> bool {
        false
    }

    /// 按要求画图或改图。没有能画图的模型时返回 `None`。
    fn draw(&self, _drawing: Drawing) -> Option<EventStream> {
        None
    }
}
