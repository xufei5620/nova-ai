//! Nova 自己的执行器，试验阶段，应用还没有用到它。
//!
//! 核心（`run`）管步骤、花费上限、检查和验收单；模型、技能和检查者是插件，见 [`Skill`] 和 [`Checker`]。
//! 模型只负责写和查，没有任何工具可用。读文件、核对出处、算钱、判断算不算做完，
//! 都由这里的代码完成，不听模型自己的说法。

mod budget;
mod checkers;
mod document;
mod locate;
mod paper;
mod plugin;
mod receipt;
mod run;
mod vendor;
mod worker;

pub use budget::{Money, Price, count_tokens};
pub use checkers::{QuoteChecker, SecondOpinion};
pub use document::{Document, Page, ReadError};
pub use locate::{Index, Place, QuoteError};
pub use paper::Paper;
pub use plugin::{
    Access, Checker, Doubt, Draft, DraftPoint, DraftSection, Finding, Manifest, Need, Point,
    Question, Quote, Revision, Role, Skill, Tokens,
};
pub use receipt::{show_amount, show_money};
pub use run::{
    Change, Claim, ClaimState, Dispute, Estimate, Explanation, Outcome, Section, Status, Step,
    Stop, StopReason, Task,
};
pub use vendor::{Independence, vendor_of};
pub use worker::{HttpWorker, Reply, Worker};
