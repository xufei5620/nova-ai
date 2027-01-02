use base64::{Engine as _, prelude::BASE64_STANDARD};
use nova_core::{Message, Role, SessionEvent, tr};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::http::{ApiError, Part, Progress, Usage, parts, unreadable};

pub const VERSION: &str = "2026-10-21";
const MAX_TOKENS: u32 = 64_000;
/// 旧模型的输出上限较低，也不支持自适应思考。
const OLD_MAX_TOKENS: u32 = 4_096;

pub fn request_body(model: &str, history: &[Message]) -> Value {
    let messages: Vec<Value> = parts(history)
        .map(|(role, parts)| {
            let role = match role {
                Role::User => "user",
                Role::Assistant => "assistant",
            };
            let content: Vec<_> = parts.iter().map(part).collect();
            json!({ "role": role, "content": content })
        })
        .collect();
    let old = is_old(model);
    let mut body = json!({
        "model": model,
        "messages": messages,
        "stream": true,
        "max_tokens": if old { OLD_MAX_TOKENS } else { MAX_TOKENS },
    });
    if !old {
        // 默认不返回思考内容，要明确请求摘要。
        body["thinking"] = json!({ "type": "adaptive", "display": "summarized" });
    }
    body
}

/// 4.6 之前的模型。
fn is_old(model: &str) -> bool {
    ["claude-3", "-4-0", "-4-1", "-4-2025", "-4-5"]
        .iter()
        .any(|part| model.contains(part))
}

fn part(part: &Part) -> Value {
    match part {
        Part::Text(text) => json!({ "type": "text", "text": text }),
        Part::Image(kind, data) => json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": kind.mime(),
                "data": BASE64_STANDARD.encode(data),
            },
        }),
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    MessageStart {
        message: Start,
    },
    ContentBlockDelta {
        delta: Delta,
    },
    MessageDelta {
        delta: Stop,
        #[serde(default)]
        usage: Tokens,
    },
    MessageStop,
    Error {
        error: ApiError,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Delta {
    #[serde(rename = "text_delta")]
    Text { text: String },
    #[serde(rename = "thinking_delta")]
    Thinking { thinking: String },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Start {
    model: Option<String>,
    #[serde(default)]
    usage: Tokens,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Tokens {
    input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

impl From<Tokens> for Usage {
    fn from(tokens: Tokens) -> Self {
        let input = [
            tokens.input_tokens,
            tokens.cache_creation_input_tokens,
            tokens.cache_read_input_tokens,
        ];
        Self {
            input: input.into_iter().flatten().sum(),
            output: tokens.output_tokens.unwrap_or_default(),
        }
    }
}

#[derive(Deserialize)]
struct Stop {
    stop_reason: Option<String>,
}

pub fn parse(data: &str) -> Result<Progress, String> {
    let mut progress = Progress::default();
    match serde_json::from_str(data).map_err(|_| unreadable())? {
        Event::MessageStart { message } => {
            progress.usage = message.usage.into();
            progress.model = message.model;
        }
        Event::ContentBlockDelta { delta } => match delta {
            Delta::Text { text } if !text.is_empty() => {
                progress.events.push(SessionEvent::TextDelta(text));
            }
            Delta::Thinking { thinking } if !thinking.is_empty() => {
                progress.events.push(SessionEvent::ReasoningDelta(thinking));
            }
            _ => {}
        },
        Event::MessageDelta { delta, usage } => {
            progress.usage = usage.into();
            progress.finished = delta.stop_reason.is_some();
            progress.error = match delta.stop_reason.as_deref() {
                Some("max_tokens" | "model_context_window_exceeded") => Some(tr(
                    "回复达到长度上限，已截断",
                    "The reply was cut off at the length limit",
                )),
                Some("refusal") => {
                    Some(tr("模型拒绝了这个请求", "The model declined this request"))
                }
                _ => None,
            };
        }
        Event::MessageStop => progress.closed = true,
        Event::Error { error } => return Err(error.message),
        Event::Other => {}
    }
    Ok(progress)
}

#[cfg(test)]
mod tests {
    use nova_core::Attachment;

    use super::*;

    #[test]
    fn builds_requests_for_new_and_old_models() {
        let message = Message {
            attachments: vec![Attachment::from_bytes("b.png", b"\x89PNG".to_vec()).unwrap()],
            ..Message::user("")
        };
        let body = request_body("claude-opus-5-6", &[message]);
        let content = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(content.len(), 1, "不发送空文字");
        assert_eq!(content[0]["source"]["data"], "iVBORw==");
        assert_eq!(body["thinking"]["type"], "adaptive");
        assert!(request_body("claude-haiku-4-5", &[])["thinking"].is_null());
    }

    #[test]
    fn reports_why_a_reply_stopped() {
        let stop = |reason| {
            parse(&format!(
                r#"{{"type":"message_delta","delta":{{"stop_reason":"{reason}"}},"usage":{{}}}}"#
            ))
            .unwrap()
        };
        assert!(stop("end_turn").error.is_none() && stop("end_turn").finished);
        assert!(stop("refusal").error.is_some());
        let overloaded = r#"{"type":"error","error":{"type":"overloaded_error","message":"忙"}}"#;
        assert_eq!(parse(overloaded).err().unwrap(), "忙");
    }
}
