use serde::{Deserialize, Serialize};

use crate::{
    AgentEvent, FileChange, PlanStep, ToolKind, ToolStatus, ToolUpdate, TurnEnd, protocol::clip,
};

/// 对话里的一项，按发生的顺序排列。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Entry {
    User {
        text: String,
        /// 附件的名字。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<String>,
        /// 工作期间补充的，不算新的一轮。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        added: bool,
    },
    Text {
        text: String,
    },
    Thought {
        text: String,
    },
    Tool(ToolCall),
    Plan {
        steps: Vec<PlanStep>,
    },
    /// 应用自己加的说明，例如“已停止”。
    Notice {
        text: String,
        error: bool,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub title: String,
    pub kind: ToolKind,
    pub status: ToolStatus,
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub changes: Vec<FileChange>,
    pub output: String,
}

impl ToolCall {
    fn apply(&mut self, update: ToolUpdate) {
        if let Some(title) = update.title {
            self.title = title;
        }
        if let Some(kind) = update.kind {
            self.kind = kind;
        }
        if let Some(status) = update.status {
            self.status = status;
        }
        if let Some(changes) = update.changes {
            self.changes = changes;
        }
        if let Some(output) = update.output {
            self.output = output;
        }
        if let Some(delta) = update.output_delta {
            self.output.push_str(&delta);
            self.output = clip(&self.output).to_string();
        }
        if let Some(paths) = update.paths {
            self.paths = paths;
        }
        self.command = update.command.or(self.command.take());
        self.note = update.note.or(self.note.take());
        self.target = update.target.or(self.target.take());
    }

    pub fn is_finished(&self) -> bool {
        matches!(
            self.status,
            ToolStatus::Completed | ToolStatus::Failed | ToolStatus::Stopped
        )
    }
}

/// 一个智能体会话的全部内容。
#[derive(Debug, Default)]
pub struct Transcript {
    entries: Vec<Entry>,
    /// 末尾那段文字属于哪条消息。换了消息就另起一段。
    message: Option<String>,
}

impl Transcript {
    /// 上次退出时没跑完的工具，读出来算停下了。
    pub fn with_entries(mut entries: Vec<Entry>) -> Self {
        for entry in &mut entries {
            if let Entry::Tool(tool) = entry
                && !tool.is_finished()
            {
                tool.status = ToolStatus::Stopped;
            }
        }
        Self {
            entries,
            message: None,
        }
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn push(&mut self, entry: Entry) -> usize {
        self.entries.push(entry);
        self.entries.len() - 1
    }

    /// 应用一个事件，返回新增或改动的那一项的位置。
    pub fn apply(&mut self, event: AgentEvent) -> Option<usize> {
        match event {
            AgentEvent::Text { message, text } => {
                // 说到一半用户补充了一句，同一条消息接着写在原来那段，不拆成两截。
                let last = self
                    .entries
                    .iter()
                    .rposition(|entry| !matches!(entry, Entry::User { added: true, .. }));
                if self.message == message
                    && let Some(index) = last
                    && let Entry::Text { text: last } = &mut self.entries[index]
                {
                    last.push_str(&text);
                    return Some(index);
                }
                // 段首的空白没有意义，纯空白不单独成段。
                let text = text.trim_start();
                if text.is_empty() {
                    return None;
                }
                self.message = message;
                Some(self.push(Entry::Text { text: text.into() }))
            }
            AgentEvent::Thought(text) => {
                if let Some(Entry::Thought { text: last }) = self.entries.last_mut() {
                    last.push_str(&text);
                    return Some(self.entries.len() - 1);
                }
                (!text.trim().is_empty()).then(|| self.push(Entry::Thought { text }))
            }
            AgentEvent::Tool(update) => Some(self.apply_tool(update)),
            AgentEvent::Permission(request) => Some(self.apply_tool(request.tool)),
            AgentEvent::Plan(steps) => {
                // 同一轮里的计划只有一份，原地更新。
                let turn = self.turn_start();
                let existing = self.entries[turn..]
                    .iter()
                    .position(|entry| matches!(entry, Entry::Plan { .. }));
                match existing {
                    Some(offset) => {
                        self.entries[turn + offset] = Entry::Plan { steps };
                        Some(turn + offset)
                    }
                    None => Some(self.push(Entry::Plan { steps })),
                }
            }
            _ => None,
        }
    }

    /// 这一轮从哪一项开始。
    pub fn turn_start(&self) -> usize {
        self.entries
            .iter()
            .rposition(|entry| matches!(entry, Entry::User { added: false, .. }))
            .unwrap_or(0)
    }

    fn apply_tool(&mut self, update: ToolUpdate) -> usize {
        let found = |entry: &Entry| matches!(entry, Entry::Tool(tool) if tool.id == update.id);
        let turn = self.turn_start();
        // 编号在新的一轮里可能重复。带标题的是新的调用，不能和旧的合在一起，
        // 否则审批时会显示旧的内容。
        let existing = self
            .entries
            .iter()
            .rposition(found)
            .filter(|index| *index >= turn || update.title.is_none());
        let index = existing.unwrap_or_else(|| {
            self.push(Entry::Tool(ToolCall {
                id: update.id.clone(),
                ..Default::default()
            }))
        });
        if let Entry::Tool(tool) = &mut self.entries[index] {
            tool.apply(update);
        }
        index
    }

    pub fn tool(&self, id: &str) -> Option<&ToolCall> {
        self.entries.iter().rev().find_map(|entry| match entry {
            Entry::Tool(tool) if tool.id == id => Some(tool),
            _ => None,
        })
    }

    /// 一轮结束。还没完成的工具不会再有更新，标明结果。返回改动过的位置。
    pub fn end_turn(&mut self, end: TurnEnd) -> Vec<usize> {
        self.message = None;
        let start = self.turn_start();
        let mut changed = Vec::new();
        for (index, entry) in self.entries.iter_mut().enumerate().skip(start) {
            if let Entry::Tool(tool) = entry
                && !tool.is_finished()
            {
                tool.status = match end {
                    TurnEnd::Done => ToolStatus::Completed,
                    TurnEnd::Failed => ToolStatus::Failed,
                    _ => ToolStatus::Stopped,
                };
                changed.push(index);
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(message: &str, text: &str) -> AgentEvent {
        AgentEvent::Text {
            message: Some(message.into()),
            text: text.into(),
        }
    }

    fn user(text: &str, added: bool) -> Entry {
        Entry::User {
            text: text.into(),
            files: Vec::new(),
            added,
        }
    }

    fn tool(id: &str) -> ToolUpdate {
        ToolUpdate {
            id: id.into(),
            ..Default::default()
        }
    }

    #[test]
    fn splits_text_by_message_and_merges_tool_updates() {
        let mut log = Transcript::default();
        log.apply(text("1", "你"));
        log.apply(text("1", "好"));
        log.apply(text("2", "\n\n"));
        log.apply(text("2", "再见"));
        assert_eq!(log.entries().len(), 2);

        log.apply(AgentEvent::Tool(ToolUpdate {
            title: Some("echo".into()),
            command: Some("echo 1".into()),
            ..tool("t")
        }));
        log.apply(text("3", "中间"));
        let index = log.apply(AgentEvent::Tool(ToolUpdate {
            output_delta: Some("1\n".into()),
            status: Some(ToolStatus::Completed),
            ..tool("t")
        }));
        assert_eq!(index, Some(2));
        let call = log.tool("t").unwrap();
        assert_eq!((call.title.as_str(), call.output.as_str()), ("echo", "1\n"));
        assert_eq!(call.command.as_deref(), Some("echo 1"));
    }

    #[test]
    fn reused_tool_ids_start_a_new_entry_in_the_next_turn() {
        let call = |title: &str| {
            AgentEvent::Tool(ToolUpdate {
                title: Some(title.into()),
                ..tool("t")
            })
        };
        let mut log = Transcript::default();
        log.push(user("一", false));
        assert_eq!(log.apply(call("a")), Some(1));
        log.push(user("二", false));
        assert_eq!(log.apply(AgentEvent::Tool(tool("t"))), Some(1));
        assert_eq!(log.apply(call("b")), Some(3));
        assert_eq!(log.tool("t").unwrap().title, "b");
    }

    #[test]
    fn additions_stay_in_the_same_turn() {
        let call = || {
            AgentEvent::Tool(ToolUpdate {
                title: Some("a".into()),
                ..tool("t")
            })
        };
        let mut log = Transcript::default();
        log.push(user("一", false));
        log.apply(call());
        log.apply(text("1", "正在"));
        log.push(user("再加一点", true));
        assert_eq!(log.apply(text("1", "做")), Some(2));
        assert_eq!(log.apply(call()), Some(1));
        assert_eq!(log.entries().len(), 4);

        // 以前保存的内容没有新字段。
        let old: Entry = serde_json::from_str(r#"{"type":"user","text":"旧"}"#).unwrap();
        assert_eq!(old, user("旧", false));
    }

    #[test]
    fn plan_is_updated_within_a_turn() {
        let step = |content: &str| PlanStep {
            content: content.into(),
            status: Default::default(),
        };
        let mut log = Transcript::default();
        log.push(user("一", false));
        assert_eq!(log.apply(AgentEvent::Plan(vec![step("a")])), Some(1));
        assert_eq!(log.apply(AgentEvent::Plan(vec![step("b")])), Some(1));
        log.push(user("二", false));
        assert_eq!(log.apply(AgentEvent::Plan(vec![step("c")])), Some(3));
    }

    #[test]
    fn unfinished_tools_are_closed() {
        let mut log = Transcript::default();
        log.apply(AgentEvent::Tool(tool("t")));
        assert_eq!(log.end_turn(TurnEnd::Cancelled), [0]);
        assert_eq!(log.tool("t").unwrap().status, ToolStatus::Stopped);

        let saved = serde_json::to_string(&Entry::Tool(ToolCall::default())).unwrap();
        let log = Transcript::with_entries(vec![serde_json::from_str(&saved).unwrap()]);
        assert!(matches!(&log.entries()[0], Entry::Tool(t) if t.status == ToolStatus::Stopped));
    }
}
