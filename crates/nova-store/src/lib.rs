//! 本地存储。会话和普通设置存 SQLite，API 密钥只存系统凭据管理器。

mod agents;
mod secrets;
mod store;

pub use agents::AgentRecord;
pub use secrets::{load_api_key, save_api_key};
pub use store::{Error, SessionSummary, Store};
