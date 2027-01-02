use crate::{Attachment, Note, NoteKind, SessionEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageStatus {
    Streaming,
    Done,
    Stopped,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub role: Role,
    pub text: String,
    pub reasoning: String,
    /// 用户添加的文件，或模型生成的图片。
    pub attachments: Vec<Attachment>,
    pub status: MessageStatus,
    /// 写这条回复的模型。用户消息和旧版本留下的回复没有。
    pub model: Option<String>,
    /// 写这条回复时发生的事，按先后排列。
    pub notes: Vec<Note>,
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            text: text.into(),
            reasoning: String::new(),
            attachments: Vec::new(),
            status: MessageStatus::Done,
            model: None,
            notes: Vec::new(),
        }
    }

    pub fn assistant(text: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            text: text.into(),
            reasoning: String::new(),
            attachments: Vec::new(),
            status: MessageStatus::Done,
            model: None,
            notes: Vec::new(),
        }
    }
}

/// 一段对话。同一时间最多有一条正在生成的回复，且总在末尾。
#[derive(Debug, Default)]
pub struct ChatSession {
    messages: Vec<Message>,
}

impl ChatSession {
    pub fn with_history(messages: Vec<Message>) -> Self {
        Self { messages }
    }

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    pub fn is_streaming(&self) -> bool {
        self.messages
            .last()
            .is_some_and(|m| m.status == MessageStatus::Streaming)
    }

    /// 加入用户消息和一条空的回复。空白内容或正在生成时不接受，返回 `false`。
    pub fn submit(&mut self, text: &str) -> bool {
        self.submit_with(text, Vec::new())
    }

    /// 同 [`submit`](Self::submit)，带附件。有附件时文字可以为空。
    pub fn submit_with(&mut self, text: &str, attachments: Vec<Attachment>) -> bool {
        let text = text.trim();
        if (text.is_empty() && attachments.is_empty()) || self.is_streaming() {
            return false;
        }
        self.messages.push(Message {
            attachments,
            ..Message::user(text)
        });
        self.messages.push(Message {
            status: MessageStatus::Streaming,
            ..Message::assistant("")
        });
        true
    }

    /// 只保留前 `len` 条消息，用于编辑后重发。正在生成时不接受。
    pub fn truncate(&mut self, len: usize) -> bool {
        if self.is_streaming() {
            return false;
        }
        self.messages.truncate(len);
        true
    }

    /// 换掉一个附件，例如改过的图。位置上没有附件时返回 `false`。
    pub fn replace_attachment(&mut self, message: usize, at: usize, new: Attachment) -> bool {
        let message = self.messages.get_mut(message);
        match message.and_then(|message| message.attachments.get_mut(at)) {
            Some(old) => {
                *old = new;
                true
            }
            None => false,
        }
    }

    /// 清空最后一条回复，准备重新生成。
    pub fn regenerate(&mut self) -> bool {
        match self.messages.last_mut() {
            Some(last)
                if last.role == Role::Assistant && last.status != MessageStatus::Streaming =>
            {
                *last = Message {
                    status: MessageStatus::Streaming,
                    ..Message::assistant("")
                };
                true
            }
            _ => false,
        }
    }

    /// 记下正在生成的回复出自哪个模型。
    pub fn set_model(&mut self, model: Option<String>) {
        if let Some(message) = self.streaming_mut() {
            message.model = model;
        }
    }

    /// 换掉正在生成的回复的正文，例如把图的代码变成图之后。
    pub fn set_text(&mut self, text: String) {
        if let Some(message) = self.streaming_mut() {
            message.text = text;
        }
    }

    /// 应用后端事件。停止之后才到的事件会被忽略。
    pub fn apply(&mut self, event: SessionEvent) {
        let Some(message) = self.streaming_mut() else {
            return;
        };
        match event {
            SessionEvent::TextDelta(delta) => message.text.push_str(&delta),
            SessionEvent::ReasoningDelta(delta) => message.reasoning.push_str(&delta),
            SessionEvent::Attachment(attachment) => message.attachments.push(attachment),
            SessionEvent::Note(note) => {
                match message.notes.iter_mut().find(|old| old.id == note.id) {
                    Some(old) => *old = note,
                    None => message.notes.push(note),
                }
            }
            SessionEvent::Undelivered { .. } => {}
            SessionEvent::Completed => message.status = MessageStatus::Done,
            SessionEvent::Failed(reason) | SessionEvent::ProxyFailed(reason) => {
                message.status = MessageStatus::Failed(reason);
            }
        }
    }

    /// 改一张已经显示的卡片，例如邮件发出之后。找不到时返回 `false`。
    pub fn update_card(&mut self, message: usize, id: &str, new: String) -> bool {
        let notes = self.messages.get_mut(message).map(|m| &mut m.notes);
        let note = notes.and_then(|notes| notes.iter_mut().find(|note| note.id == id));
        match note.map(|note| &mut note.kind) {
            Some(NoteKind::Card { data, .. }) => {
                *data = new;
                true
            }
            _ => false,
        }
    }

    pub fn stop(&mut self) {
        if let Some(message) = self.streaming_mut() {
            message.status = MessageStatus::Stopped;
        }
    }

    fn streaming_mut(&mut self) -> Option<&mut Message> {
        self.messages
            .last_mut()
            .filter(|m| m.status == MessageStatus::Streaming)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_into_the_last_message() {
        let mut session = ChatSession::default();
        assert!(session.submit("  你好  "));
        session.apply(SessionEvent::TextDelta("你".into()));
        session.apply(SessionEvent::TextDelta("好！".into()));
        session.apply(SessionEvent::ReasoningDelta("想".into()));
        assert!(session.is_streaming());
        session.apply(SessionEvent::Completed);
        assert_eq!(session.messages()[1].reasoning, "想");
        session.messages[1].reasoning.clear();
        assert_eq!(
            session.messages(),
            [Message::user("你好"), Message::assistant("你好！")]
        );
    }

    #[test]
    fn regenerates_only_a_finished_reply() {
        let mut session = ChatSession::with_history(vec![Message::user("一")]);
        assert!(!session.regenerate());
        session.messages.push(Message::assistant("旧"));
        assert!(session.regenerate());
        assert_eq!(session.messages()[1].text, "");
        assert!(
            !session.regenerate() && !session.truncate(0),
            "生成中不能改动"
        );
        session.apply(SessionEvent::TextDelta("新".into()));
        session.apply(SessionEvent::Completed);
        assert!(session.truncate(0));
        assert!(session.messages().is_empty());
    }

    #[test]
    fn rejects_blank_and_concurrent_submits() {
        let mut session = ChatSession::default();
        assert!(!session.submit(" \n"));
        assert!(session.submit("一"));
        assert!(!session.submit("二"));
        assert_eq!(session.messages().len(), 2);
    }

    #[test]
    fn a_note_with_the_same_id_replaces_the_old_one() {
        let note = |id: &str, data: &str| Note {
            id: id.into(),
            kind: NoteKind::Card {
                kind: "mail".into(),
                data: data.into(),
            },
        };
        let mut session = ChatSession::default();
        session.submit("一");
        for (id, data) in [("a", "1"), ("b", "2"), ("a", "3")] {
            session.apply(SessionEvent::Note(note(id, data)));
        }
        session.apply(SessionEvent::Completed);
        assert_eq!(
            session.messages()[1].notes,
            [note("a", "3"), note("b", "2")]
        );
        assert!(session.update_card(1, "b", "4".into()));
        assert!(!session.update_card(1, "c", "4".into()));
        assert_eq!(session.messages()[1].notes[1], note("b", "4"));
    }

    #[test]
    fn ignores_events_after_stop() {
        let mut session = ChatSession::default();
        session.submit("一");
        session.apply(SessionEvent::TextDelta("部分".into()));
        session.stop();
        session.apply(SessionEvent::TextDelta("迟到".into()));
        session.apply(SessionEvent::Completed);
        let last = session.messages().last().unwrap();
        assert_eq!(
            (last.text.as_str(), &last.status),
            ("部分", &MessageStatus::Stopped)
        );
        assert!(session.submit("二"));
    }

    #[test]
    fn failure_keeps_partial_text() {
        let mut session = ChatSession::default();
        session.submit("一");
        session.apply(SessionEvent::TextDelta("部分".into()));
        session.apply(SessionEvent::Failed("断网".into()));
        let last = session.messages().last().unwrap();
        assert_eq!(last.text, "部分");
        assert_eq!(last.status, MessageStatus::Failed("断网".into()));
    }
}
