//! 问一次、等回复写完。给不需要聊天界面的功能用，例如 nova-harness。
//! 自己解析回复，不经过聊天用的那一套，所以聊天那边怎么改都不影响这里。

use nova_core::tr;
use serde_json::{Value, json};

use crate::{
    Protocol, ProviderConfig, anthropic,
    http::{describe_status, runtime},
    openai,
    route::{RequestError, Route},
    sse::SseDecoder,
};

/// 接口报告的用量，单位是 token。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: u64,
    /// 包含思考过程。
    pub output: u64,
}

impl Usage {
    /// 接口分几次给出累计值，取较大的。
    fn merge(&mut self, later: Usage) {
        self.input = self.input.max(later.input);
        self.output = self.output.max(later.output);
    }
}

/// 一次问答的结果。出错时，已经收到的文字和用量仍然保留，因为钱已经花了。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Completion {
    pub text: String,
    /// 接口没有报告用量时为空。
    pub usage: Option<Usage>,
    /// 接口说是哪个模型回答的。
    pub model: Option<String>,
    pub error: Option<String>,
}

/// 问一次，等到回复写完。`max_output` 是最多写多少 token，包含思考过程。
///
/// 会阻塞当前线程，不要在界面线程上调用。
pub fn complete(config: &ProviderConfig, prompt: &str, max_output: u32) -> Completion {
    let body = request_body(config, prompt, max_output);
    let mut completion = Completion::default();
    let result = runtime().block_on(receive(config, &body, &mut completion));
    completion.error = result.err().map(|error| error.reason);
    completion
}

fn request_body(config: &ProviderConfig, prompt: &str, max_output: u32) -> Value {
    let messages = [json!({ "role": "user", "content": prompt })];
    match config.protocol() {
        Protocol::OpenAi => {
            let mut body = openai::request_body(config.model(), &messages, &[], false);
            body["stream_options"] = json!({ "include_usage": true });
            // OpenAI 的新模型只认新名字，其他兼容接口大多只认旧名字。
            let official = config.chat_endpoint().host_str() == Some("api.openai.com");
            let limit = if official {
                "max_completion_tokens"
            } else {
                "max_tokens"
            };
            body[limit] = json!(max_output);
            body
        }
        Protocol::Anthropic => {
            let mut body = anthropic::request_body(config.model(), &messages, &[], false);
            let most = body["max_tokens"].as_u64().unwrap_or(u64::MAX);
            body["max_tokens"] = json!(most.min(max_output.into()));
            body
        }
    }
}

/// 一段回复里和这里有关的内容。
#[derive(Default)]
struct Piece {
    text: String,
    usage: Usage,
    model: Option<String>,
    /// 回复不完整的原因。
    error: Option<String>,
    finished: bool,
    closed: bool,
}

type Parse = fn(&str) -> Result<Piece, String>;

fn cut_off() -> String {
    tr("回复太长，被截断了", "The reply was cut off for length").into()
}

fn count(value: &Value) -> u64 {
    value.as_u64().unwrap_or(0)
}

fn parse_openai(data: &str) -> Result<Piece, String> {
    let mut piece = Piece::default();
    if data.trim() == "[DONE]" {
        piece.closed = true;
        return Ok(piece);
    }
    let value: Value = serde_json::from_str(data).map_err(|_| crate::http::unreadable())?;
    if let Some(message) = value["error"]["message"].as_str() {
        return Err(message.into());
    }
    piece.model = value["model"].as_str().map(str::to_owned);
    if let Some(choice) = value["choices"].get(0) {
        piece.text = choice["delta"]["content"]
            .as_str()
            .unwrap_or_default()
            .into();
        match choice["finish_reason"].as_str() {
            Some("length") => piece.error = Some(cut_off()),
            Some(_) => piece.finished = true,
            None => {}
        }
    }
    let usage = &value["usage"];
    piece.usage = Usage {
        input: count(&usage["prompt_tokens"]),
        output: count(&usage["completion_tokens"]),
    };
    Ok(piece)
}

fn parse_anthropic(data: &str) -> Result<Piece, String> {
    let mut piece = Piece::default();
    let value: Value = serde_json::from_str(data).map_err(|_| crate::http::unreadable())?;
    // 读缓存和写缓存的部分也是输入。
    let input = |usage: &Value| {
        [
            "input_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
        ]
        .iter()
        .map(|key| count(&usage[*key]))
        .sum()
    };
    match value["type"].as_str() {
        Some("message_start") => {
            let message = &value["message"];
            piece.model = message["model"].as_str().map(str::to_owned);
            piece.usage = Usage {
                input: input(&message["usage"]),
                output: count(&message["usage"]["output_tokens"]),
            };
        }
        Some("content_block_delta") if value["delta"]["type"] == "text_delta" => {
            piece.text = value["delta"]["text"].as_str().unwrap_or_default().into();
        }
        Some("message_delta") => {
            piece.usage = Usage {
                input: input(&value["usage"]),
                output: count(&value["usage"]["output_tokens"]),
            };
            match value["delta"]["stop_reason"].as_str() {
                Some("max_tokens" | "model_context_window_exceeded") => {
                    piece.error = Some(cut_off());
                }
                Some(_) => piece.finished = true,
                None => {}
            }
        }
        Some("message_stop") => piece.closed = true,
        Some("error") => {
            let message = value["error"]["message"].as_str();
            return Err(message.map_or_else(crate::http::unreadable, str::to_owned));
        }
        _ => {}
    }
    Ok(piece)
}

async fn receive(
    config: &ProviderConfig,
    body: &Value,
    completion: &mut Completion,
) -> Result<(), RequestError> {
    let endpoint = config.chat_endpoint();
    let route = Route::to(endpoint, config.is_direct())?;
    let request = route.client.post(endpoint.clone()).json(body);
    let (request, parse): (_, Parse) = match config.protocol() {
        Protocol::OpenAi => (request.bearer_auth(config.api_key()), parse_openai),
        Protocol::Anthropic => (
            request
                .header("x-api-key", config.api_key())
                .header("anthropic-version", anthropic::VERSION),
            parse_anthropic,
        ),
    };
    let mut response = match request.send().await {
        Ok(response) => response,
        Err(error) => return Err(route.explain(error).await),
    };
    if !response.status().is_success() {
        return Err(describe_status(response).await.into());
    }
    let mut decoder = SseDecoder::default();
    let mut finished = false;
    let mut failure = None;
    'reply: loop {
        let bytes = match response.chunk().await {
            Ok(Some(bytes)) => bytes,
            Ok(None) => break,
            Err(error) => return Err(route.explain(error).await),
        };
        for data in decoder.push(&bytes) {
            let piece = parse(&data)?;
            completion.text.push_str(&piece.text);
            if piece.usage != Usage::default() {
                completion.usage.get_or_insert_default().merge(piece.usage);
            }
            completion.model = piece
                .model
                .filter(|model| !model.is_empty())
                .or(completion.model.take());
            finished |= piece.finished;
            // 用量可能在结束原因之后才到，所以先记下，不马上返回。
            failure = failure.or(piece.error);
            if piece.closed {
                finished = true;
                break 'reply;
            }
        }
    }
    match failure {
        Some(reason) => Err(reason.into()),
        None if finished => Ok(()),
        None => Err(tr(
            "连接中断，回复不完整",
            "Connection lost; the reply is incomplete",
        )
        .into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::tests::serve_once;

    fn ask(protocol: Protocol, body: &str) -> (Completion, Value) {
        let (url, requests) = serve_once("200 OK", body);
        let config = ProviderConfig::new(protocol, &url, "m", "k").unwrap();
        let completion = complete(&config, "问", 50);
        let request = requests.recv().unwrap();
        let sent = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
        (completion, sent)
    }

    #[test]
    fn keeps_the_usage_of_a_reply_that_was_cut_off() {
        let (completion, sent) = ask(
            Protocol::OpenAi,
            "data: {\"model\":\"m-1\",\"choices\":[{\"delta\":{\"content\":\"半\"},\"finish_reason\":\"length\"}]}\n\n\
             data: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":50}}\n\n\
             data: [DONE]\n\n",
        );
        assert_eq!(completion.text, "半");
        assert_eq!(completion.model.as_deref(), Some("m-1"));
        assert!(completion.error.is_some());
        assert_eq!(
            completion.usage,
            Some(Usage {
                input: 7,
                output: 50
            })
        );
        assert_eq!(sent["max_tokens"], 50);
        assert_eq!(sent["stream_options"]["include_usage"], true);
    }

    #[test]
    fn adds_up_cached_input_from_anthropic() {
        let (completion, sent) = ask(
            Protocol::Anthropic,
            "data: {\"type\":\"message_start\",\"message\":{\"model\":\"m-1\",\"usage\":{\"input_tokens\":3,\"cache_read_input_tokens\":4,\"output_tokens\":1}}}\n\n\
             data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"好\"}}\n\n\
             data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":9}}\n\n\
             data: {\"type\":\"message_stop\"}\n\n",
        );
        assert_eq!(
            completion,
            Completion {
                text: "好".into(),
                usage: Some(Usage {
                    input: 7,
                    output: 9
                }),
                model: Some("m-1".into()),
                error: None
            }
        );
        assert_eq!(sent["max_tokens"], 50);
    }
}
