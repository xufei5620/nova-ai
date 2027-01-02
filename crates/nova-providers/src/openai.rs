use base64::{Engine as _, prelude::BASE64_STANDARD};
use nova_core::{Message, Role, SessionEvent, tr};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    files::{Call, Files, Found},
    http::{self, ApiError, Part, Progress, page, parts, unreadable},
};

pub fn messages<'a>(
    model: &str,
    history: &'a [Message],
    files: &mut Files<'a>,
    tools: bool,
) -> Vec<Value> {
    // DeepSeek 提供工具时，要求带上以前每条回复的思考内容。
    let reasoning = tools && needs_reasoning(model);
    let messages = parts(history, files).into_iter();
    messages
        .map(|(message, parts)| {
            let role = match message.role {
                Role::User => "user",
                Role::Assistant => "assistant",
            };
            // 只有文字时用字符串，有的兼容接口不认识数组。
            let content = match parts.as_slice() {
                [Part::Text(text)] => json!(text),
                parts => parts.iter().map(part).collect(),
            };
            let mut value = json!({ "role": role, "content": content });
            if reasoning && message.role == Role::Assistant {
                value["reasoning_content"] = message.reasoning.as_str().into();
            }
            value
        })
        .collect()
}

fn needs_reasoning(model: &str) -> bool {
    model.to_lowercase().contains("deepseek")
}

pub fn request_body(
    model: &str,
    messages: &[Value],
    tools: &[(&str, &str, Value)],
    last: bool,
) -> Value {
    let mut body = json!({ "model": model, "messages": messages, "stream": true });
    if !tools.is_empty() {
        let tool = |(name, description, parameters): &(&str, &str, Value)| {
            let function =
                json!({ "name": name, "description": description, "parameters": parameters });
            json!({ "type": "function", "function": function })
        };
        body["tools"] = tools.iter().map(tool).collect();
        if last {
            body["tool_choice"] = "none".into();
        }
    }
    body
}

/// 收到的一条回复。
pub struct Reply {
    text: String,
    reasoning: String,
    needs_reasoning: bool,
    /// 按接口的原样保存，有的服务会附带自己的字段，也要发回去。
    calls: Vec<Value>,
}

impl Reply {
    pub fn new(model: &str) -> Self {
        Self {
            text: String::new(),
            reasoning: String::new(),
            needs_reasoning: needs_reasoning(model),
            calls: Vec::new(),
        }
    }

    /// 参数是一小段一小段来的，接在同一个要求后面。
    fn add(&mut self, piece: &Value) {
        let index = piece["index"].as_u64();
        let id = piece["id"].as_str().filter(|id| !id.is_empty());
        let same = |call: &Value| match id {
            Some(id) => call["id"] == id,
            None => index.is_none() || call["index"].as_u64() == index,
        };
        let Some(call) = self.calls.iter_mut().rfind(|call| same(call)) else {
            let mut call = piece.clone();
            if !call["function"]["arguments"].is_string() {
                call["function"]["arguments"] = "".into();
            }
            self.calls.push(call);
            return;
        };
        if let Some(more) = piece["function"]["arguments"].as_str() {
            let arguments = call["function"]["arguments"].as_str().unwrap_or_default();
            call["function"]["arguments"] = format!("{arguments}{more}").into();
        }
    }
}

impl http::Reply for Reply {
    fn push(&mut self, data: &str) -> Result<Progress, String> {
        let progress = parse(data)?;
        for event in &progress.events {
            match event {
                SessionEvent::TextDelta(text) => self.text.push_str(text),
                SessionEvent::ReasoningDelta(text) => self.reasoning.push_str(text),
                _ => {}
            }
        }
        if data.contains("tool_calls")
            && let Ok(chunk) = serde_json::from_str::<Value>(data)
            && let Some(calls) = chunk["choices"][0]["delta"]["tool_calls"].as_array()
        {
            calls.iter().for_each(|piece| self.add(piece));
        }
        Ok(progress)
    }

    fn calls(&self) -> Vec<Call> {
        let call = |call: &Value| {
            let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
            let function = &call["function"];
            Call {
                id: text(&call["id"]),
                name: text(&function["name"]),
                arguments: serde_json::from_str(&text(&function["arguments"])).unwrap_or_default(),
            }
        };
        self.calls.iter().map(call).collect()
    }

    fn answer(mut self: Box<Self>, found: Vec<Found>) -> Vec<Value> {
        let ids: Vec<_> = self.calls().into_iter().map(|call| call.id).collect();
        for call in &mut self.calls {
            if let Some(call) = call.as_object_mut() {
                call.remove("index");
                call.insert("type".into(), "function".into());
            }
        }
        let text = (!self.text.is_empty()).then_some(self.text);
        let mut call = json!({ "role": "assistant", "content": text, "tool_calls": self.calls });
        if self.needs_reasoning || !self.reasoning.is_empty() {
            call["reasoning_content"] = self.reasoning.into();
        }
        let mut messages = vec![call];
        for (id, found) in ids.iter().zip(&found) {
            messages.push(json!({ "role": "tool", "tool_call_id": id, "content": found.text }));
        }
        // 工具的结果只能是文字，图片放在后面的消息里。
        let images: Vec<_> = found.iter().flat_map(|found| &found.images).collect();
        if !images.is_empty() {
            let parts = images.into_iter().flat_map(page);
            let content: Vec<_> = parts.map(|image| part(&image)).collect();
            messages.push(json!({ "role": "user", "content": content }));
        }
        messages
    }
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
        return Err(error.reason());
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
        let history = [message];
        let messages = messages("m", &history, &mut Files::new(&history, "m"), false);
        let content = &messages[0]["content"];
        assert_eq!(content[0]["text"], "<file name=\"a.txt\">\n内容\n</file>");
        assert_eq!(
            content[1]["image_url"]["url"],
            "data:image/png;base64,iVBORw=="
        );
        assert_eq!(content[2]["text"], "看");
    }

    /// 接口不接受回复里带图片，只告诉模型画过一张。
    #[test]
    fn mentions_drawn_images_without_sending_them() {
        let drawn = Message {
            attachments: vec![Attachment::generated(b"\x89PNG".to_vec()).unwrap()],
            ..Message::assistant("")
        };
        let history = [Message::user("画猫"), drawn, Message::user("谢谢")];
        let messages = messages("m", &history, &mut Files::new(&history, "m"), false);
        let content = &messages[1]["content"];
        assert!(content.as_str().unwrap().contains("image was generated"));
    }

    #[test]
    fn keeps_text_that_arrives_with_the_length_limit() {
        let progress =
            parse(r#"{"choices":[{"delta":{"content":"半"},"finish_reason":"length"}]}"#).unwrap();
        assert_eq!(progress.events, [SessionEvent::TextDelta("半".into())]);
        assert!(progress.error.is_some());
    }
}
