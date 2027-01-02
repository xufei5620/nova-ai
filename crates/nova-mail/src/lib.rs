//! 邮箱：收信、写草稿和发信。没有界面。

mod account;
mod connect;
mod read;
mod send;

pub use account::{Account, Help};
pub use read::{Filter, Letter, Summary, check, list, read};
pub use send::{Draft, send};
