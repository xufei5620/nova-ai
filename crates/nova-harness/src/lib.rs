//! Nova 自己的执行器，试验阶段，应用还没有用到它。
//!
//! 模型只负责写和查，没有任何工具可用。读文件、核对出处、算钱、判断算不算做完，
//! 都由这里的代码完成，不听模型自己的说法。

mod budget;
mod document;
mod locate;
mod paper;
mod prompt;
mod receipt;
mod worker;

pub use budget::{Money, Price, count_tokens};
pub use document::{Document, Page, ReadError};
pub use locate::{Place, QuoteError};
pub use paper::{
    Brief, Change, Claim, ClaimState, Depth, Dispute, Estimate, Explanation, Familiarity, Outcome,
    Section, Step, Stop, StopReason, estimate, explain,
};
pub use receipt::{show_amount, show_money};
pub use worker::{HttpWorker, Reply, Worker};
