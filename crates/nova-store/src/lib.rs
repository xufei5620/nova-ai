//! 本地存储。会话和普通设置存 SQLite，API 密钥只存系统凭据管理器。

mod agents;
mod bots;
mod places;
mod secrets;
mod store;
mod works;

pub use agents::AgentRecord;
pub use places::{Place, Project};
pub use secrets::{delete_api_key, load_api_key, save_api_key};
pub use store::{Error, SessionSummary, Store};
pub use works::{Work, WorkKind, WorkState};
