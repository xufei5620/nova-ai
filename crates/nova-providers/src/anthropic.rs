use base64::{Engine as _, prelude::BASE64_STANDARD};
use nova_core::{Message, Role, SessionEvent, tr};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    files::{Call, Files, Found},
    http::{self, ApiError, Part, Progress, page, parts, unreadable},
};

pub const VERSION: &str = "2026-10-21";
const MAX_TOKENS: u32 = 64_000;
/// 旧模型的输出上限较低，也不支持自适应思考。
const OLD_MAX_TOKENS: u32 = 4_096;

pub fn messages<'a>(history: &'a [Message], files: &mut Files<'a>) -> Vec<Value> {
    let messages = parts(history, files).into_iter();
    messages
        .map(|(message, parts)| {
            let role = match message.role {
                Role::User => "user",
                Role::Assistant => "assistant",
            };
            let content: Vec<_> = parts.iter().map(part).collect();
            json!({ "role": role, "content": content })
        })
        .collect()
}

pub fn request_body(
    model: &str,
    messages: &[Value],
    tools: &[(&str, &str, Value)],
    last: bool,
) -> Value {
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
    if !tools.is_empty() {
        let tool = |(name, description, schema): &(&str, &str, Value)| json!({ "name": name, "description": description, "input_schema": schema });
        body["tools"] = tools.iter().map(tool).collect();
        if last {
            body["tool_choice"] = json!({ "type": "none" });
        }
        // 每查一次都要重发前面的内容，缓存后便宜得多。
        let content = body["messages"].as_array_mut().and_then(|m| m.last_mut());
        let content = content.and_then(|message| message["content"].as_array_mut());
        if let Some(block) = content.and_then(|content| content.last_mut()) {
            block["cache_control"] = json!({ "type": "ephemeral" });
        }
    }
    body
}

/// 收到的一条回复，每段内容按原样保存。思考内容带有签名，发回去时不能改。
#[derive(Default)]
pub struct Reply {
    blocks: Vec<Value>,
}

impl http::Reply for Reply {
    fn push(&mut self, data: &str) -> Result<Progress, String> {
        let progress = parse(data)?;
        let event: Value = serde_json::from_str(data).map_err(|_| unreadable())?;
        if event["type"] == "content_block_start" {
            self.blocks.push(event["content_block"].clone());
        }
        let Some(block) = self.blocks.last_mut() else {
            return Ok(progress);
        };
        let delta = &event["delta"];
        for (from, to) in [
            ("text", "text"),
            ("thinking", "thinking"),
            ("signature", "signature"),
            ("partial_json", "json"),
        ] {
            if let Some(more) = delta[from].as_str() {
                let text = block[to].as_str().unwrap_or_default();
                block[to] = format!("{text}{more}").into();
            }
        }
        if event["type"] == "content_block_stop" || event["type"] == "message_delta" {
            self.blocks.iter_mut().for_each(finish);
        }
        Ok(progress)
    }

    fn calls(&self) -> Vec<Call> {
        let calls = self
            .blocks
            .iter()
            .filter(|block| block["type"] == "tool_use");
        let call = |block: &Value| {
            let text = |key: &str| block[key].as_str().unwrap_or_default().to_string();
            Call {
                id: text("id"),
                name: text("name"),
                arguments: block["input"].clone(),
            }
        };
        calls.map(call).collect()
    }

    fn answer(self: Box<Self>, found: Vec<Found>) -> Vec<Value> {
        let results = self.calls().into_iter().zip(&found).map(|(call, found)| {
            let mut content = vec![json!({ "type": "text", "text": found.text })];
            content.extend(found.images.iter().flat_map(page).map(|image| part(&image)));
            json!({ "type": "tool_result", "tool_use_id": call.id, "content": content })
        });
        let results: Vec<_> = results.collect();
        // 空的文字会被接口拒绝。
        let blocks = self.blocks.into_iter();
        let blocks: Vec<_> = blocks
            .filter(|block| block["type"] != "text" || block["text"] != "")
            .collect();
        vec![
            json!({ "role": "assistant", "content": blocks }),
            json!({ "role": "user", "content": results }),
        ]
    }
}

/// 工具的参数是一小段一小段来的，收齐后再解析。
fn finish(block: &mut Value) {
    let Some(block) = block.as_object_mut() else {
        return;
    };
    if let Some(Value::String(input)) = block.remove("json") {
        let empty = || json!({});
        let input = serde_json::from_str(&input).unwrap_or_else(|_| empty());
        block.insert("input".into(), input);
    }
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
    ContentBlockDelta {
        delta: Delta,
    },
    MessageDelta {
        delta: Stop,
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
struct Stop {
    stop_reason: Option<String>,
}

pub fn parse(data: &str) -> Result<Progress, String> {
    let mut progress = Progress::default();
    match serde_json::from_str(data).map_err(|_| unreadable())? {
        Event::ContentBlockDelta { delta } => match delta {
            Delta::Text { text } if !text.is_empty() => {
                progress.events.push(SessionEvent::TextDelta(text));
            }
            Delta::Thinking { thinking } if !thinking.is_empty() => {
                progress.events.push(SessionEvent::ReasoningDelta(thinking));
            }
            _ => {}
        },
        Event::MessageDelta { delta } => {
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
        Event::Error { error } => return Err(error.reason()),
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
        let history = [message];
        let messages = messages(&history, &mut Files::new(&history, ""));
        let body = request_body("claude-opus-5-6", &messages, &[], false);
        let content = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(content.len(), 1, "不发送空文字");
        assert_eq!(content[0]["source"]["data"], "iVBORw==");
        assert_eq!(body["thinking"]["type"], "adaptive");
        assert!(request_body("claude-haiku-4-5", &[], &[], false)["thinking"].is_null());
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
