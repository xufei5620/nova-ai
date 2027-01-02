//! 模型接口：OpenAI 兼容的 Chat Completions，以及 Anthropic 的 Messages。

mod anthropic;
mod files;
mod http;
mod models;
mod openai;
mod route;
mod sse;
mod table;

pub use http::{ConfigError, HttpBackend, Protocol, ProviderConfig};
pub use models::list_models;
pub use route::RequestError;
