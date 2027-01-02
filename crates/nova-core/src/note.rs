use serde::{Deserialize, Serialize};

/// 写回复的过程中发生的、要单独显示的一件事。随回复一起保存。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    /// 在这条回复里不重复。同一编号再来一次就是更新。
    pub id: String,
    pub kind: NoteKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteKind {
    /// 一个 bot 给另一个 bot 传话。
    Relay {
        from: String,
        to: String,
        text: String,
        /// 对方的回答。还没回答时为空，没能回答时是原因。
        answer: Option<Result<String, String>>,
    },
    /// 给用户看的一张卡片，例如一封邮件草稿。`data` 由做它的功能自己解释。
    Card { kind: String, data: String },
}
