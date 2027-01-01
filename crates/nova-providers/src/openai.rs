use base64::{Engine as _, prelude::BASE64_STANDARD};
use nova_core::{Message, Role, SessionEvent, tr};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::http::{ApiError, Part, Progress, Usage, parts, unreadable};

pub fn request_body(model: &str, history: &[Message]) -> Value {
    let messages: Vec<Value> = parts(history)
        .map(|(role, parts)| {
            let role = match role {
                Role::User => "user",
                Role::Assistant => "assistant",
            };
            // 只有文字时用字符串，有的兼容接口不认识数组。
            let content = match parts.as_slice() {
                [Part::Text(text)] => json!(text),
                parts => parts.iter().map(part).collect(),
            };
            json!({ "role": role, "content": content })
        })
        .collect();
    json!({ "model": model, "messages": messages, "stream": true })
}

fn part(part: &Part) -> Value {
    match part {
        Part::Text(text) => json!({ "type": "text", "text": text }),
        Part::Image(kind, data) => {
            let url = format!(
                "data:{};base64,{}",
                kind.mime(),
                BASE64_STANDARD.encode(data)
            );
            json!({ "type": "image_url", "image_url": { "url": url } })
        }
    }
}

#[derive(Deserialize)]
struct Chunk {
    #[serde(default)]
    choices: Vec<Choice>,
    error: Option<ApiError>,
    usage: Option<Tokens>,
    model: Option<String>,
}

#[derive(Deserialize)]
struct Tokens {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    delta: Delta,
    finish_reason: Option<String>,
}

#[derive(Default, Deserialize)]
struct Delta {
    content: Option<String>,
    reasoning_content: Option<String>,
}

pub fn parse(data: &str) -> Result<Progress, String> {
    let mut progress = Progress::default();
    if data == "[DONE]" {
        progress.closed = true;
        return Ok(progress);
    }
    let chunk: Chunk = serde_json::from_str(data).map_err(|_| unreadable())?;
    if let Some(error) = chunk.error {
        return Err(error.message);
    }
    progress.model = chunk.model;
    if let Some(tokens) = chunk.usage {
        progress.usage = Usage {
            input: tokens.prompt_tokens,
            output: tokens.completion_tokens,
        };
    }
    let Some(choice) = chunk.choices.into_iter().next() else {
        return Ok(progress);
    };
    for (text, event) in [
        (
            choice.delta.reasoning_content,
            SessionEvent::ReasoningDelta as fn(_) -> _,
        ),
        (choice.delta.content, SessionEvent::TextDelta as fn(_) -> _),
    ] {
        if let Some(text) = text.filter(|t| !t.is_empty()) {
            progress.events.push(event(text));
        }
    }
    progress.error = match choice.finish_reason.as_deref() {
        None => return Ok(progress),
        Some("length") => Some(tr(
            "回复达到长度上限，已截断",
            "The reply was cut off at the length limit",
        )),
        Some("content_filter") => Some(tr("内容被模型服务拦截", "Blocked by the model service")),
        Some("insufficient_system_resource" | "aborted") => Some(tr(
            "模型服务中途停止，请重试",
            "The model service stopped early. Try again",
        )),
        Some(_) => None,
    };
    progress.finished = true;
    Ok(progress)
}

#[cfg(test)]
mod tests {
    use nova_core::{Attachment, Message};

    use super::*;

    #[test]
    fn sends_attachments_before_the_text() {
        let message = Message {
            attachments: vec![
                Attachment::from_bytes("a.txt", "内容".into()).unwrap(),
                Attachment::from_bytes("b.png", b"\x89PNG".to_vec()).unwrap(),
            ],
            ..Message::user("看")
        };
        let body = request_body("m", &[message]);
        let content = &body["messages"][0]["content"];
        assert_eq!(content[0]["text"], "<file name=\"a.txt\">\n内容\n</file>");
        assert_eq!(
            content[1]["image_url"]["url"],
            "data:image/png;base64,iVBORw=="
        );
        assert_eq!(content[2]["text"], "看");
    }

    #[test]
    fn keeps_text_that_arrives_with_the_length_limit() {
        let progress =
            parse(r#"{"choices":[{"delta":{"content":"半"},"finish_reason":"length"}]}"#).unwrap();
        assert_eq!(progress.events, [SessionEvent::TextDelta("半".into())]);
        assert!(progress.error.is_some());
    }
}
