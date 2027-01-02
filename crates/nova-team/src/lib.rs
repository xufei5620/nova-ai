//! 让几家 AI 分工做一件事：主 AI 把活分开，其他 AI 各在一份副本里做，做完合到一起，
//! 再由另一家检查。
//!
//! 这里只决定下一步该谁做什么，不启动任何 AI，也不依赖界面。谁来执行由调用方决定，
//! 工人用一个编号表示，现在是 [`AgentKind::key`](nova_agents::AgentKind::key)。

mod disk;
mod parse;
mod prompt;
mod rule;
mod team;

pub use disk::{Applied, Disk, Keep, MergeOutcome, Undone};
pub use rule::EditRule;
pub use team::{
    Action, CheckedBy, Checker, Duty, Member, Roster, Run, Status, Team, Verdict, vendor,
};
