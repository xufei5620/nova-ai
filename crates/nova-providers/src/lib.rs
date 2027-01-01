//! 模型接口。目前支持 OpenAI 兼容的 Chat Completions，DeepSeek 也用这一格式。

mod openai;
mod sse;

pub use openai::{ConfigError, OpenAiCompatible, ProviderConfig};
