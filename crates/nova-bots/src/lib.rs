//! bot：把做过一次的事存下来，以后照着做。这里不含界面。
//!
//! [`Bot`] 是一份说明书；[`run`] 让它回答，期间它可以找别的 bot 帮忙。
//! 用户点头之前，bot 只能读和写草稿：发送、保存都由界面上的按钮来做。

mod bot;
mod cast;
mod check;
mod draft;
mod mail;
mod preset;
mod scan;
mod skill;

pub use bot::{Ability, Bot, Friends, MAX_NAME, ModelChoice, unique_name};
pub use cast::{BOT_CARD, Cast, Member, run};
pub use check::{CHECK_CARD, Checked, Problem, QUOTES_CARD, Quotes, WrongQuote};
pub use draft::{Draft, draft_prompt, improve_prompt, new_lines, parse_draft, parse_improved};
pub use mail::{CONNECT_CARD, MAIL_CARD, Mailbox};
pub use preset::{NOVA, presets};
pub use scan::{Warning, scan};
pub use skill::{ImportError, Pack, export, import};

pub use nova_web::Sites;
