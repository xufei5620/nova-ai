use std::{fmt, sync::OnceLock, time::Duration};

use futures_util::future::join_all;
use nova_core::{
    AttachmentContent, Backend, EventSender, EventStream, ImageKind, Message, PageImage, Role,
    SessionEvent, event_channel, tr,
};
use reqwest::{RequestBuilder, Response, StatusCode, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::runtime::Runtime;

use crate::{
    anthropic,
    extras::Extras,
    files::{Call, Files, Found},
    openai,
    route::{RequestError, Route},
    sse::SseDecoder,
};

const CANCEL_POLL: Duration = Duration::from_millis(100);

/// 请求和回复的格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    /// OpenAI 兼容的 Chat Completions，DeepSeek 也用这一格式。
    OpenAi,
    /// Anthropic 的 Messages。
    Anthropic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    InvalidUrl,
    InsecureUrl,
    EmptyModel,
    EmptyKey,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidUrl => tr("接口地址格式不对", "The API address is not valid"),
            Self::InsecureUrl => tr(
                "接口地址要用 https，只有本机地址可以用 http",
                "The API address must use https; http is only for this computer",
            ),
            Self::EmptyModel => tr("请先选一个模型", "Choose a model first"),
            Self::EmptyKey => tr("请填写 API 密钥", "Enter an API key"),
        })
    }
}

impl std::error::Error for ConfigError {}

/// 拼出完整地址。Anthropic 的接口地址可以不带 `/v1`。
pub fn endpoint(protocol: Protocol, base_url: &str, path: &str) -> Result<Url, ConfigError> {
    let base = base_url.trim().trim_end_matches('/');
    let version = match protocol {
        Protocol::Anthropic if !base.ends_with("/v1") => "/v1",
        _ => "",
    };
    let url = Url::parse(&format!("{base}{version}{path}")).map_err(|_| ConfigError::InvalidUrl)?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    match url.scheme() {
        "https" => {}
        "http" if local => {}
        "http" => return Err(ConfigError::InsecureUrl),
        _ => return Err(ConfigError::InvalidUrl),
    }
    Ok(url)
}

#[derive(Clone)]
pub struct ProviderConfig {
    protocol: Protocol,
    endpoint: Url,
    model: String,
    api_key: String,
    /// 不走系统代理。
    direct: bool,
}

/// 密钥不进入调试输出。
impl fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderConfig")
            .field("endpoint", &self.endpoint.as_str())
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

impl ProviderConfig {
    pub fn new(
        protocol: Protocol,
        base_url: &str,
        model: &str,
        api_key: &str,
    ) -> Result<Self, ConfigError> {
        let path = match protocol {
            Protocol::OpenAi => "/chat/completions",
            Protocol::Anthropic => "/messages",
        };
        let endpoint = endpoint(protocol, base_url, path)?;
        let (model, api_key) = (model.trim(), api_key.trim());
        if model.is_empty() {
            return Err(ConfigError::EmptyModel);
        }
        if api_key.is_empty() {
            return Err(ConfigError::EmptyKey);
        }
        Ok(Self {
            protocol,
            endpoint,
            model: model.into(),
            api_key: api_key.into(),
            direct: false,
        })
    }

    /// 改为直连，或改回跟随系统代理。
    pub fn with_direct(self, direct: bool) -> Self {
        Self { direct, ..self }
    }

    /// 同一个接口里的另一个地址，例如画图的 `/images/generations`。Anthropic 没有这些。
    pub(crate) fn sibling(&self, path: &str) -> Option<Url> {
        let base = self.endpoint.path().strip_suffix("/chat/completions")?;
        let mut url = self.endpoint.clone();
        url.set_path(&format!("{base}{path}"));
        Some(url)
    }

    pub(crate) fn protocol(&self) -> Protocol {
        self.protocol
    }

    /// 聊天接口的完整地址。
    pub(crate) fn chat_endpoint(&self) -> &Url {
        &self.endpoint
    }

    pub(crate) fn api_key(&self) -> &str {
        &self.api_key
    }

    pub(crate) fn is_direct(&self) -> bool {
        self.direct
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    /// 同一个接口和密钥，换一个模型。
    pub fn with_model(&self, model: &str) -> Self {
        Self {
            model: model.into(),
            ..self.clone()
        }
    }
}

/// 向配置好的接口请求回复。
pub struct HttpBackend {
    config: ProviderConfig,
}

impl HttpBackend {
    pub fn new(config: ProviderConfig) -> Self {
        Self { config }
    }
}

impl Backend for HttpBackend {
    fn start(&self, history: &[Message]) -> EventStream {
        let config = self.config.clone();
        let history = history.to_vec();
        stream(|tx| async move { run(&config, &history, &Extras::default(), &tx).await })
    }
}

/// 在网络线程上执行一次请求，结束时发出完成或失败。丢弃返回的流就是取消。
pub fn stream<F>(request: impl FnOnce(EventSender) -> F) -> EventStream
where
    F: Future<Output = Result<(), RequestError>> + Send + 'static,
{
    let (tx, rx) = event_channel();
    let request = request(tx.clone());
    runtime().spawn(async move {
        tokio::select! {
            result = request => {
                let event = match result {
                    Ok(()) => SessionEvent::Completed,
                    Err(error) if error.proxy => SessionEvent::ProxyFailed(error.reason),
                    Err(error) => SessionEvent::Failed(error.reason),
                };
                let _ = tx.unbounded_send(event);
            }
            // 接收方离开后立即断开连接，不等下一段数据。
            _ = cancelled(&tx) => {}
        }
    });
    rx
}

pub fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("nova-net")
            .enable_all()
            .build()
            .expect("无法启动网络线程")
    })
}

async fn cancelled(tx: &EventSender) {
    while !tx.is_closed() {
        tokio::time::sleep(CANCEL_POLL).await;
    }
}

/// 更大的矢量图不发给模型，太费钱。
const MAX_FIGURE: usize = 32 * 1024;

/// 一条消息里的一段内容。
pub enum Part<'a> {
    Text(String),
    Image(ImageKind, &'a [u8]),
}

/// 附件放在正文前面。没有内容的消息不发送，各家接口都会拒绝它。
/// 模型画过的图片只说明有这么一张：接口不接受回复里带图片，不少聊天模型也看不了图。
pub fn parts<'a>(
    history: &'a [Message],
    files: &mut Files<'a>,
) -> Vec<(&'a Message, Vec<Part<'a>>)> {
    let question = history.iter().rfind(|message| message.role == Role::User);
    let question = question.map_or("", |message| &message.text);
    let mut index = 0;
    let mut messages = Vec::new();
    for message in history {
        if message.role == Role::Assistant && !message.attachments.is_empty() {
            let figure =
                message
                    .attachments
                    .iter()
                    .find_map(|attachment| match &attachment.content {
                        AttachmentContent::Figure(svg) => Some(svg),
                        _ => None,
                    });
            let note = match figure {
                // 矢量图就是文字，给模型看，用户才能接着问图里的内容。
                Some(svg) if svg.len() <= MAX_FIGURE => {
                    format!("[A figure was drawn for the request above, as SVG:]\n{svg}")
                }
                Some(_) => "[A large figure was drawn for the request above.]".into(),
                None => "[An image was generated for the request above.]".into(),
            };
            messages.push((message, vec![Part::Text(note)]));
            continue;
        }
        let mut parts = Vec::new();
        for attachment in &message.attachments {
            match &attachment.content {
                AttachmentContent::Text(text) | AttachmentContent::Figure(text) => {
                    parts.push(Part::Text(format!(
                        "<file name=\"{}\">\n{text}\n</file>",
                        attachment.name.replace('"', "'")
                    )))
                }
                AttachmentContent::Image(kind, data) => parts.push(Part::Image(*kind, data)),
                AttachmentContent::Document(_) => {
                    let (text, images) = files.show(index, question);
                    index += 1;
                    parts.push(Part::Text(text));
                    parts.extend(images.iter().flat_map(page));
                }
            }
        }
        if !message.text.trim().is_empty() {
            parts.push(Part::Text(message.text.clone()));
        }
        if !parts.is_empty() {
            messages.push((message, parts));
        }
    }
    messages
}

/// 扫描页的样子，前面写上页码。
pub fn page(image: &PageImage) -> [Part<'_>; 2] {
    let label = format!("Page {}:", image.page);
    [Part::Text(label), Part::Image(ImageKind::Jpeg, &image.data)]
}

/// 收集一次回复。模型要求查文件时，这些内容要原样发回去。
pub trait Reply: Send {
    fn push(&mut self, data: &str) -> Result<Progress, String>;
    fn calls(&self) -> Vec<Call>;
    /// 写进下一次请求的消息：模型的要求，以及查到的结果。
    fn answer(self: Box<Self>, found: Vec<Found>) -> Vec<Value>;
}

/// 解析一段数据后得到的进展。
#[derive(Default)]
pub struct Progress {
    pub events: Vec<SessionEvent>,
    /// 模型已经说完，但后面可能还有统计数据。
    pub finished: bool,
    /// 不会再有数据。
    pub closed: bool,
    /// 回复不完整的原因。之前的内容仍然保留。
    pub error: Option<&'static str>,
}

pub fn unreadable() -> String {
    tr(
        "接口返回了无法识别的内容",
        "The service returned something unreadable",
    )
    .into()
}

#[derive(Deserialize)]
pub struct ApiError {
    #[serde(default)]
    pub message: String,
    /// 各家写法不同，可能是文字、数字或没有。
    code: Option<Value>,
}

impl ApiError {
    /// 常见的几种原因，用普通人看得懂的话说。别的没有。
    fn plain(&self) -> Option<&'static str> {
        let code = self.code.as_ref().and_then(Value::as_str);
        let text = format!("{} {}", code.unwrap_or_default(), self.message).to_lowercase();
        let has = |words: &[&str]| words.iter().any(|word| text.contains(word));
        if has(&[
            "pre_consume_token_quota",
            "token quota is not enough",
            "令牌额度",
        ]) {
            Some(tr(
                "这个密钥的额度用完了，请换一个密钥，或者提高它的额度",
                "This API key has used up its quota. Use another key or raise its limit",
            ))
        } else if has(&[
            "insufficient_user_quota",
            "insufficient_quota",
            "余额不足",
            "user quota is not enough",
            "用户额度不足",
            "insufficient balance",
            "credit balance is too low",
        ]) {
            Some(tr(
                "账户余额不够了，充值后再试一次",
                "Your account balance is too low. Top up and try again",
            ))
        } else if has(&["no available channel", "无可用渠道", "分组中未配置"]) {
            Some(tr(
                "这个模型现在用不了，请换一个模型，或者过一会儿再试",
                "This model is not available right now. Choose another one or try again later",
            ))
        } else if has(&["overloaded"]) {
            Some(tr(
                "模型服务现在太忙，请过一会儿再试",
                "The model service is too busy right now. Try again in a while",
            ))
        } else {
            None
        }
    }

    /// 给人看的原因。
    pub fn reason(self) -> String {
        match self.plain() {
            Some(plain) => plain.into(),
            None => short(&self.message),
        }
    }
}

/// 去掉排查用的请求编号，太长的截短。
fn short(message: &str) -> String {
    let message = match message.rsplit_once("(request id:") {
        Some((before, after)) if after.trim_end().ends_with(')') => before.trim_end(),
        _ => message,
    };
    message.chars().take(300).collect()
}

/// 大多包在 `error` 里，做视频的接口有的直接放在最外层。
#[derive(Deserialize)]
#[serde(untagged)]
enum ErrorBody {
    Nested { error: ApiError },
    Flat(ApiError),
}

/// 一次回复里最多查这么多轮，最后一轮只能回答。
const MAX_ROUNDS: usize = 24;

struct Failure {
    error: RequestError,
    /// 接口拒绝了请求的内容，换一种写法也许可以。
    rejected: bool,
}

impl<T: Into<RequestError>> From<T> for Failure {
    fn from(error: T) -> Self {
        Self {
            error: error.into(),
            rejected: false,
        }
    }
}

pub async fn run(
    config: &ProviderConfig,
    history: &[Message],
    extras: &Extras,
    tx: &EventSender,
) -> Result<(), RequestError> {
    let route = Route::to(&config.endpoint, config.direct)?;
    let mut files = Files::new(history, &config.model);
    let mut first = None;
    let mut extras = extras.clone();
    let result = loop {
        match converse(&route, config, history, &extras, &mut files, tx).await {
            // 有的接口不支持工具，有的模型不能看图，改成只发文字再试一次。
            Err(failure)
                if failure.rejected
                    && first.is_none()
                    && (files.is_demanding() || extras.tools.is_some()) =>
            {
                first = Some(failure.error);
                files = Files::new(history, &config.model);
                files.plain();
                if extras.tools.take().is_some() {
                    extras.system.push_str(NO_TOOLS);
                }
            }
            Err(failure) => break Err(first.unwrap_or(failure.error)),
            Ok(()) => break Ok(()),
        }
    };
    if result.is_ok()
        && let Some(note) = files.coverage()
    {
        let _ = tx.unbounded_send(SessionEvent::TextDelta(note));
    }
    result
}

/// 接口不支持工具时加在规则后面，免得模型假装用过。
const NO_TOOLS: &str = "\n\nThe tools mentioned above are NOT available with this model. Never \
     pretend to have used them. If the request needs them, tell the user that this model cannot do \
     it and suggest choosing another model.";

/// 一直到模型给出回答，中间按它的要求查文件。
async fn converse<'a>(
    route: &Route,
    config: &ProviderConfig,
    history: &'a [Message],
    extras: &Extras,
    files: &mut Files<'a>,
    tx: &EventSender,
) -> Result<(), Failure> {
    let mut messages = match config.protocol {
        Protocol::OpenAi => {
            let tools = files.tools || extras.tools.is_some();
            openai::messages(&config.model, history, files, tools)
        }
        Protocol::Anthropic => anthropic::messages(history, files),
    };
    if config.protocol == Protocol::OpenAi && !extras.system.is_empty() {
        messages.insert(0, json!({ "role": "system", "content": extras.system }));
    }
    let added = extras.definitions();
    let mut tools = if files.tools {
        files.definitions()
    } else {
        Vec::new()
    };
    tools.extend(added.iter().cloned());
    let mut shown = Shown::default();
    for round in 1.. {
        let last = round >= MAX_ROUNDS;
        let request = route.client.post(config.endpoint.clone());
        let (request, mut reply): (RequestBuilder, Box<dyn Reply>) = match config.protocol {
            Protocol::OpenAi => (
                request
                    .bearer_auth(&config.api_key)
                    .json(&openai::request_body(
                        &config.model,
                        &messages,
                        &tools,
                        last,
                    )),
                Box::new(openai::Reply::new(&config.model)),
            ),
            Protocol::Anthropic => {
                let mut body = anthropic::request_body(&config.model, &messages, &tools, last);
                if !extras.system.is_empty() {
                    body["system"] = json!(extras.system);
                }
                (
                    request
                        .header("x-api-key", &config.api_key)
                        .header("anthropic-version", anthropic::VERSION)
                        .json(&body),
                    Box::new(anthropic::Reply::default()),
                )
            }
        };
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => return Err(route.explain(error).await.into()),
        };
        let status = response.status();
        if !status.is_success() {
            let rejected = matches!(status.as_u16(), 400 | 404 | 415 | 422) && round == 1;
            let error = describe_status(response).await.into();
            return Err(Failure { error, rejected });
        }
        receive(route, response, reply.as_mut(), &mut shown, tx).await?;
        let calls = reply.calls();
        if calls.is_empty() || last {
            return Ok(());
        }
        // 查附件的一个接一个做；别的工具可能要等网络或别的 bot，同时进行。
        let mut found = Vec::new();
        let mut waiting = Vec::new();
        for call in &calls {
            let own = extras.tools.as_ref();
            let own = own.filter(|_| added.iter().any(|(name, ..)| *name == call.name));
            let line = match own {
                Some(tools) => tools.describe(&call.name, &call.arguments),
                None => files.describe(call),
            };
            if !line.is_empty() {
                let gap = if shown.thoughts { "\n" } else { "" };
                shown.thoughts = true;
                let _ = tx.unbounded_send(SessionEvent::ReasoningDelta(format!("{gap}{line}")));
            }
            match own {
                Some(tools) => {
                    waiting.push((found.len(), tools.call(&call.name, &call.arguments)));
                    found.push(Found::text(String::new()));
                }
                None => found.push(tokio::task::block_in_place(|| files.run(call))),
            }
        }
        let (places, answers): (Vec<_>, Vec<_>) = waiting.into_iter().unzip();
        for (place, answer) in places.into_iter().zip(join_all(answers).await) {
            found[place] = Found::text(answer);
        }
        messages.extend(reply.answer(found));
    }
    Ok(())
}

/// 前面几轮显示过什么。后一轮接着显示时要另起一段。
#[derive(Default)]
struct Shown {
    text: bool,
    thoughts: bool,
}

/// 接收一次回复。
async fn receive(
    route: &Route,
    mut response: Response,
    reply: &mut dyn Reply,
    shown: &mut Shown,
    tx: &EventSender,
) -> Result<(), RequestError> {
    let mut decoder = SseDecoder::default();
    let mut finished = false;
    let mut now = Shown::default();
    loop {
        let bytes = match response.chunk().await {
            Ok(Some(bytes)) => bytes,
            Ok(None) => break,
            Err(error) => return Err(route.explain(error).await),
        };
        for data in decoder.push(&bytes) {
            let progress = reply.push(&data)?;
            for event in progress.events {
                let (gap, now, earlier) = match &event {
                    SessionEvent::TextDelta(_) => (
                        SessionEvent::TextDelta("\n\n".into()),
                        &mut now.text,
                        &mut shown.text,
                    ),
                    _ => (
                        SessionEvent::ReasoningDelta("\n\n".into()),
                        &mut now.thoughts,
                        &mut shown.thoughts,
                    ),
                };
                if !std::mem::replace(now, true) && std::mem::replace(earlier, true) {
                    let _ = tx.unbounded_send(gap);
                }
                let _ = tx.unbounded_send(event);
            }
            if let Some(error) = progress.error {
                return Err(error.into());
            }
            if progress.closed {
                return Ok(());
            }
            finished |= progress.finished;
        }
    }
    // 有的兼容接口不发结束标记，但会给出结束原因。
    if finished {
        Ok(())
    } else {
        Err(tr(
            "连接中断，回复不完整",
            "Connection lost; the reply is incomplete",
        )
        .into())
    }
}

pub async fn describe_status(response: Response) -> String {
    let status = response.status();
    let detail = response
        .text()
        .await
        .ok()
        .and_then(|body| serde_json::from_str::<ErrorBody>(&body).ok())
        .map(|body| match body {
            ErrorBody::Nested { error } | ErrorBody::Flat(error) => error,
        });
    if let Some(plain) = detail.as_ref().and_then(ApiError::plain) {
        return plain.into();
    }
    let detail = detail.map(|error| short(&error.message));
    let summary = match status {
        StatusCode::UNAUTHORIZED => tr("API 密钥无效", "The API key is not valid").to_string(),
        StatusCode::PAYMENT_REQUIRED => tr("账户余额不足", "Insufficient account balance").into(),
        StatusCode::NOT_FOUND => {
            tr("接口地址或模型名称不对", "Wrong API address or model name").into()
        }
        StatusCode::TOO_MANY_REQUESTS => tr(
            "请求太频繁或额度已用完",
            "Too many requests, or the quota is used up",
        )
        .into(),
        s if s.is_server_error() => format!(
            "{} ({})",
            tr("模型服务出错", "The model service failed"),
            s.as_u16()
        ),
        s => format!(
            "{} ({})",
            tr("请求被拒绝", "The request was rejected"),
            s.as_u16()
        ),
    };
    match detail {
        // 服务端的 401 提示可能带有部分密钥，不显示。
        Some(detail) if status != StatusCode::UNAUTHORIZED && !detail.is_empty() => {
            format!("{summary}: {detail}")
        }
        _ => summary,
    }
}

#[cfg(test)]
pub mod tests {
    use std::{
        io::{Read, Write},
        net::{TcpListener, TcpStream},
        sync::mpsc,
        thread,
    };

    use futures_executor::block_on;
    use futures_util::StreamExt;
    use nova_core::DocumentKind;

    use super::*;
    use crate::files::tests::{long, message};

    fn read_request(stream: &mut TcpStream) -> String {
        let mut raw = Vec::new();
        let mut buf = [0; 4096];
        loop {
            let n = stream.read(&mut buf).unwrap();
            raw.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&raw).to_string();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let len = head
                    .lines()
                    .find_map(|l| {
                        let (name, value) = l.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse().ok())?
                    })
                    .unwrap_or(0usize);
                if body.len() >= len {
                    return text;
                }
            }
        }
    }

    /// 启动只应答一次的本地服务，返回地址和收到的请求。
    pub fn serve_once(status: &str, body: &str) -> (String, mpsc::Receiver<String>) {
        serve_each(&[(status, body)])
    }

    /// 依次用这些内容应答。
    pub fn serve_each(replies: &[(&str, &str)]) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://127.0.0.1:{}/v1/",
            listener.local_addr().unwrap().port()
        );
        let reply = |(status, body): &(&str, &str)| {
            format!("HTTP/1.1 {status}\r\nconnection: close\r\n\r\n{body}")
        };
        let replies: Vec<_> = replies.iter().map(reply).collect();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                tx.send(read_request(&mut stream)).unwrap();
                stream.write_all(reply.as_bytes()).unwrap();
            }
        });
        (url, rx)
    }

    fn body(request: &str) -> Value {
        serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap()
    }

    fn texts(events: &[SessionEvent]) -> String {
        let text = |event: &SessionEvent| match event {
            SessionEvent::TextDelta(text) => Some(text.clone()),
            _ => None,
        };
        events.iter().filter_map(text).collect()
    }

    #[test]
    fn openai_models_look_things_up() {
        let (url, requests) = serve_each(&[
            (
                "200 OK",
                "data: {\"choices\":[{\"delta\":{\"content\":\"我查一下。\",\"reasoning_content\":\"想\",\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"type\":\"function\",\"extra_content\":{\"x\":1},\"function\":{\"name\":\"search_file\",\"arguments\":\"{\\\"file\\\":\\\"a.pdf\\\",\"}}]}}]}\n\n\
                 data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"words\\\":[\\\"押金\\\"]}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n",
            ),
            (
                "200 OK",
                "data: {\"choices\":[{\"delta\":{\"content\":\"11600 元\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            ),
        ]);
        let config = ProviderConfig::new(Protocol::OpenAi, &url, "m", "k").unwrap();
        let events = collect(config, &[message("a.pdf", DocumentKind::Pdf, long(), 0)]);
        assert!(events.contains(&SessionEvent::ReasoningDelta(
            "\n- 在文件里查找 a.pdf: 押金".into()
        )));
        let text = texts(&events);
        assert!(
            text.starts_with("我查一下。\n\n11600 元\n\n---\n*"),
            "{text}"
        );
        assert_eq!(
            body(&requests.recv().unwrap())["tools"][0]["type"],
            "function"
        );
        let second = body(&requests.recv().unwrap());
        let call = &second["messages"][1];
        assert_eq!(call["reasoning_content"], "想");
        assert_eq!(call["tool_calls"][0]["extra_content"]["x"], 1);
        assert_eq!(second["messages"][2]["tool_call_id"], "c1");
        let found = second["messages"][2]["content"].as_str().unwrap();
        assert!(found.contains("押金为 11600 元"), "{found}");
    }

    #[test]
    fn claude_models_look_at_pages() {
        let (url, requests) = serve_each(&[
            (
                "200 OK",
                "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\n\n\
                 data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"想\"}}\n\n\
                 data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"s\"}}\n\n\
                 data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"c1\",\"name\":\"view_pages\",\"input\":{}}}\n\n\
                 data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"pages\\\":[3]}\"}}\n\n\
                 data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\ndata: {\"type\":\"message_stop\"}\n\n",
            ),
            (
                "200 OK",
                "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"有章\"}}\n\ndata: {\"type\":\"message_stop\"}\n\n",
            ),
        ]);
        let config = ProviderConfig::new(Protocol::Anthropic, &url, "claude-opus-5-6", "k");
        let history = [message("a.pdf", DocumentKind::Pdf, "短".into(), 12)];
        assert_eq!(texts(&collect(config.unwrap(), &history)), "有章");
        requests.recv().unwrap();
        let second = body(&requests.recv().unwrap());
        let call = &second["messages"][1]["content"];
        assert_eq!(
            (&call[0]["thinking"], &call[0]["signature"]),
            (&"想".into(), &"s".into())
        );
        assert_eq!(call[1]["input"]["pages"][0], 3);
        let result = &second["messages"][2]["content"][0];
        assert_eq!(result["tool_use_id"], "c1");
        assert_eq!(result["content"][2]["type"], "image");
    }

    #[test]
    fn falls_back_when_tools_are_not_supported() {
        let (url, requests) = serve_each(&[
            ("400 Bad Request", "{\"error\":{\"message\":\"no tools\"}}"),
            (
                "200 OK",
                "data: {\"choices\":[{\"delta\":{\"content\":\"好\"},\"finish_reason\":\"stop\"}]}\n\n",
            ),
        ]);
        let config = ProviderConfig::new(Protocol::OpenAi, &url, "m", "k").unwrap();
        let events = collect(config, &[message("a.pdf", DocumentKind::Pdf, long(), 0)]);
        assert!(texts(&events).starts_with("好\n\n---"), "{events:?}");
        requests.recv().unwrap();
        let second = body(&requests.recv().unwrap());
        assert!(second["tools"].is_null());
        let text = second["messages"][0]["content"][0]["text"]
            .as_str()
            .unwrap();
        assert!(text.contains("押金为 11600 元"));
    }

    fn serve(
        protocol: Protocol,
        status: &str,
        body: &str,
    ) -> (ProviderConfig, mpsc::Receiver<String>) {
        let (url, rx) = serve_once(status, body);
        (
            ProviderConfig::new(protocol, &url, "test-model", "test-key").unwrap(),
            rx,
        )
    }

    fn collect(config: ProviderConfig, history: &[Message]) -> Vec<SessionEvent> {
        block_on(HttpBackend::new(config).start(history).collect())
    }

    #[test]
    fn streams_reasoning_and_text() {
        let (config, requests) = serve(
            Protocol::OpenAi,
            "200 OK",
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"想\",\"content\":null},\"finish_reason\":null}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"content\":\"你好\"},\"finish_reason\":\"stop\"}]}\n\n\
             data: {\"choices\":[]}\n\ndata: [DONE]\n\n",
        );
        let history = [
            Message::user("一"),
            Message::assistant(""),
            Message::user("二"),
        ];
        assert_eq!(
            collect(config, &history),
            [
                SessionEvent::ReasoningDelta("想".into()),
                SessionEvent::TextDelta("你好".into()),
                SessionEvent::Completed,
            ]
        );
        let request = requests.recv().unwrap();
        assert!(request.starts_with("POST /v1/chat/completions "));
        assert!(
            request
                .to_lowercase()
                .contains("authorization: bearer test-key")
        );
        let body: Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(
            body["messages"].as_array().unwrap().len(),
            2,
            "空回复不发送"
        );
        assert_eq!(body["stream"], true);
    }

    #[test]
    fn streams_from_anthropic() {
        let (config, requests) = serve(
            Protocol::Anthropic,
            "200 OK",
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{}}\n\n\
             data: {\"type\":\"ping\"}\n\n\
             data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"想\"}}\n\n\
             data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"x\"}}\n\n\
             data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"你好\"}}\n\n\
             data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n\
             data: {\"type\":\"message_stop\"}\n\n",
        );
        assert_eq!(
            collect(config, &[Message::user("一")]),
            [
                SessionEvent::ReasoningDelta("想".into()),
                SessionEvent::TextDelta("你好".into()),
                SessionEvent::Completed,
            ]
        );
        let request = requests.recv().unwrap();
        assert!(request.starts_with("POST /v1/messages "));
        assert!(request.to_lowercase().contains("x-api-key: test-key"));
    }

    #[test]
    fn truncated_stream_is_a_failure() {
        let (config, _rx) = serve(
            Protocol::OpenAi,
            "200 OK",
            "data: {\"choices\":[{\"delta\":{\"content\":\"半\"}}]}\n\n",
        );
        let events = collect(config, &[Message::user("一")]);
        assert_eq!(events[0], SessionEvent::TextDelta("半".into()));
        assert!(matches!(events[1], SessionEvent::Failed(_)), "{events:?}");
    }

    #[test]
    fn explains_http_errors() {
        let (config, _rx) = serve(
            Protocol::OpenAi,
            "401 Unauthorized",
            "{\"error\":{\"message\":\"bad sk-123\"}}",
        );
        assert_eq!(
            collect(config, &[Message::user("一")]),
            [SessionEvent::Failed("API 密钥无效".into())]
        );
        let (config, _rx) = serve(
            Protocol::OpenAi,
            "400 Bad Request",
            "{\"error\":{\"message\":\"no model\"}}",
        );
        assert_eq!(
            collect(config, &[Message::user("一")]),
            [SessionEvent::Failed("请求被拒绝 (400): no model".into())]
        );
    }

    #[test]
    fn explains_common_refusals_plainly() {
        let ask = |status: &str, body: &str| {
            let (url, _requests) = serve_once(status, body);
            let backend = HttpBackend::new(
                ProviderConfig::new(Protocol::OpenAi, &url, "m", "test-key").unwrap(),
            );
            let events: Vec<_> = block_on(backend.start(&[Message::user("hi")]).collect());
            match events.into_iter().next_back() {
                Some(SessionEvent::Failed(reason)) => reason,
                other => panic!("应当失败 {other:?}"),
            }
        };
        let broke = r#"{"error":{"message":"用户额度不足, 剩余额度: ＄-0.05 (request id: 2027)","type":"x","param":"","code":"insufficient_user_quota"}}"#;
        let reason = ask("403 Forbidden", broke);
        assert!(
            reason.contains("余额不够") && !reason.contains("2027"),
            "{reason}"
        );
        let flat = r#"{"code":"insufficient_user_quota","message":"no","data":null}"#;
        assert!(ask("403 Forbidden", flat).contains("余额不够"));
        let busy = r#"{"error":{"message":"system cpu overloaded (current: 99.3%)","code":null}}"#;
        assert!(ask("503 Service Unavailable", busy).contains("太忙"));
        // 不认识的原样显示，只去掉请求编号。
        let odd = r#"{"error":{"message":"bad size (request id: 2027)","code":400}}"#;
        let reason = ask("400 Bad Request", odd);
        assert!(reason.ends_with("(400): bad size"), "{reason}");
    }

    #[test]
    fn dropping_the_stream_closes_the_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let events =
            HttpBackend::new(ProviderConfig::new(Protocol::OpenAi, &url, "m", "k").unwrap())
                .start(&[Message::user("一")]);
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        read_request(&mut stream);
        drop(events);
        // 客户端断开后读到 0 字节或连接重置；超时说明没有取消。
        match stream.read(&mut [0; 16]) {
            Ok(n) => assert_eq!(n, 0),
            Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::ConnectionReset),
        }
    }

    #[test]
    fn validates_config_and_hides_the_key() {
        let check =
            |url, model, key| ProviderConfig::new(Protocol::OpenAi, url, model, key).map(|_| ());
        assert_eq!(check("https://api.deepseek.com", "m", "k"), Ok(()));
        assert_eq!(
            check("http://example.com", "m", "k"),
            Err(ConfigError::InsecureUrl)
        );
        assert_eq!(check("不是地址", "m", "k"), Err(ConfigError::InvalidUrl));
        assert_eq!(
            check("https://a.com", " ", "k"),
            Err(ConfigError::EmptyModel)
        );
        assert_eq!(check("https://a.com", "m", " "), Err(ConfigError::EmptyKey));
        let config =
            ProviderConfig::new(Protocol::Anthropic, "https://a.com/v1/", "m", "secret-key")
                .unwrap();
        assert!(!format!("{config:?}").contains("secret-key"));
        assert_eq!(config.endpoint.path(), "/v1/messages");
    }
}
