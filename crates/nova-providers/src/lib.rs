//! 模型接口：OpenAI 兼容的 Chat Completions、Images 和 Videos，以及 Anthropic 的 Messages。

mod anthropic;
mod files;
mod http;
mod images;
mod models;
mod openai;
mod route;
mod sse;
mod table;
mod videos;

pub use http::{ConfigError, HttpBackend, Protocol, ProviderConfig};
pub use images::{DrawingOptions, draw, draw_with};
pub use models::{ModelList, list_models};
pub use route::RequestError;
pub use videos::{FilmEvent, FilmOptions, FilmStream, extend, film, follow};
