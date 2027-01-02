//! 模型接口：OpenAI 兼容的 Chat Completions，以及 Anthropic 的 Messages。

mod anthropic;
mod complete;
mod http;
mod models;
mod openai;
mod route;
mod sse;

pub use complete::{Completion, complete};
pub use http::{ConfigError, HttpBackend, Protocol, ProviderConfig, Usage};
pub use models::list_models;
pub use route::RequestError;
