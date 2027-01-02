//! 会话核心：不依赖界面框架。模型接口和编程智能体都实现 [`Backend`]，
//! 输出同一种 [`SessionEvent`] 流。

mod attachment;
mod backend;
mod demo;
mod drawing;
mod i18n;
mod note;
mod session;
mod video;

pub use attachment::{
    Attachment, AttachmentContent, AttachmentError, Document, DocumentKind, ImageKind,
    MAX_GENERATED_BYTES, MAX_IMAGE_BYTES, MAX_TEXT_BYTES, PageImage, decode_text,
};
pub use backend::{Backend, EventSender, EventStream, SessionEvent, event_channel};
pub use demo::DemoBackend;
pub use drawing::{Area, Backdrop, Drawing, Picture, Quality, Ratio, Scale, Shape};
pub use i18n::{Language, language, set_language, tr};
pub use note::{Note, NoteKind};
pub use session::{ChatSession, Message, MessageStatus, Role};
pub use video::{Film, Resolution};
