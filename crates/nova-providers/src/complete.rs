use nova_core::{Message, SessionEvent, tr};
use serde_json::{Value, json};

use crate::{
    Protocol, ProviderConfig, Usage, anthropic,
    http::{Progress, open, runtime},
    openai,
    route::RequestError,
    sse::SseDecoder,
};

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
    let history = [Message::user(prompt)];
    match config.protocol {
        Protocol::OpenAi => {
            let mut body = openai::request_body(&config.model, &history);
            body["stream_options"] = json!({ "include_usage": true });
            // OpenAI 的新模型只认新名字，其他兼容接口大多只认旧名字。
            let official = config.endpoint.host_str() == Some("api.openai.com");
            let limit = if official {
                "max_completion_tokens"
            } else {
                "max_tokens"
            };
            body[limit] = json!(max_output);
            body
        }
        Protocol::Anthropic => {
            let mut body = anthropic::request_body(&config.model, &history);
            let most = body["max_tokens"].as_u64().unwrap_or(u64::MAX);
            body["max_tokens"] = json!(most.min(max_output.into()));
            body
        }
    }
}

async fn receive(
    config: &ProviderConfig,
    body: &Value,
    completion: &mut Completion,
) -> Result<(), RequestError> {
    let (route, mut response, parse) = open(config, body).await?;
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
            let progress: Progress = parse(&data)?;
            for event in progress.events {
                if let SessionEvent::TextDelta(delta) = event {
                    completion.text.push_str(&delta);
                }
            }
            if progress.usage != Usage::default() {
                let usage = completion.usage.get_or_insert_default();
                usage.merge(progress.usage);
            }
            completion.model = progress
                .model
                .filter(|model| !model.is_empty())
                .or(completion.model.take());
            finished |= progress.finished;
            // 用量可能在结束原因之后才到，所以先记下，不马上返回。
            failure = failure.or(progress.error);
            if progress.closed {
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
