//! 模型接口：OpenAI 兼容的 Chat Completions，以及 Anthropic 的 Messages。

mod anthropic;
mod http;
mod models;
mod openai;
mod sse;

pub use http::{ConfigError, HttpBackend, Protocol, ProviderConfig};
pub use models::list_models;
