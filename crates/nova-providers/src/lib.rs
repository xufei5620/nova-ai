//! 模型接口：OpenAI 兼容的 Chat Completions 和 Images，以及 Anthropic 的 Messages。

mod anthropic;
mod files;
mod http;
mod images;
mod models;
mod openai;
mod route;
mod sse;
mod table;

pub use http::{ConfigError, HttpBackend, Protocol, ProviderConfig};
pub use images::draw;
pub use models::{ModelList, list_models};
pub use route::RequestError;
