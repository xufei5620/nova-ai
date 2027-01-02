//! 模型接口：OpenAI 兼容的 Chat Completions、Images 和 Videos，以及 Anthropic 的 Messages。

mod account;
mod anthropic;
mod complete;
mod extras;
mod files;
mod http;
mod images;
mod models;
mod openai;
mod route;
mod sse;
mod table;
mod videos;

pub use account::{
    AccountClient, AccountError, AccountInfo, AccountState, Balance, Download, InboxItem,
    InviteOffer, Invites, Level, Link, NoDownload, NovaKey, TopUp, TopUps,
};
pub use complete::{Completion, Usage, complete};
pub use extras::{Answer, Extras, Tool, Tools, reply};
pub use files::pages;
pub use http::{ConfigError, HttpBackend, Protocol, ProviderConfig, runtime, stream};
pub use images::{DrawingOptions, draw, draw_with, fetch_drawn};
pub use models::{ModelList, list_models};
pub use reqwest::Url;
pub use route::{RequestError, system_proxy};
pub use videos::{FilmEvent, FilmOptions, FilmStream, extend, film, follow};
