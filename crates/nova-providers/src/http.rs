use std::{fmt, sync::OnceLock, time::Duration};

use nova_core::{
    AttachmentContent, Backend, EventSender, EventStream, ImageKind, Message, Role, SessionEvent,
    event_channel, tr,
};
use reqwest::{RequestBuilder, Response, StatusCode, Url};
use serde::Deserialize;
use tokio::runtime::Runtime;

use crate::{
    anthropic, openai,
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
            Self::EmptyModel => tr("请填写模型名称", "Enter a model name"),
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

    /// 同一个接口的画图地址。Anthropic 没有画图接口。
    pub(crate) fn images_endpoint(&self) -> Option<Url> {
        let path = self.endpoint.path().strip_suffix("/chat/completions")?;
        let mut url = self.endpoint.clone();
        url.set_path(&format!("{path}/images/generations"));
        Some(url)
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
        stream(|tx| async move { run(&config, &history, &tx).await })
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

/// 一条消息里的一段内容。
pub enum Part<'a> {
    Text(String),
    Image(ImageKind, &'a [u8]),
}

/// 附件放在正文前面。没有内容的消息不发送，各家接口都会拒绝它。
/// 模型画过的图片只说明有这么一张：接口不接受回复里带图片，不少聊天模型也看不了图。
pub fn parts(history: &[Message]) -> impl Iterator<Item = (Role, Vec<Part<'_>>)> {
    history.iter().filter_map(|message| {
        if message.role == Role::Assistant && !message.attachments.is_empty() {
            let note = "[An image was generated for the request above.]".to_string();
            return Some((message.role, vec![Part::Text(note)]));
        }
        let mut parts: Vec<_> = message
            .attachments
            .iter()
            .map(|attachment| match &attachment.content {
                AttachmentContent::Text(text) => Part::Text(format!(
                    "<file name=\"{}\">\n{text}\n</file>",
                    attachment.name.replace('"', "'")
                )),
                AttachmentContent::Image(kind, data) => Part::Image(*kind, data),
            })
            .collect();
        if !message.text.trim().is_empty() {
            parts.push(Part::Text(message.text.clone()));
        }
        (!parts.is_empty()).then_some((message.role, parts))
    })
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

type Parse = fn(&str) -> Result<Progress, String>;

pub fn unreadable() -> String {
    tr(
        "接口返回了无法识别的内容",
        "The service returned something unreadable",
    )
    .into()
}

#[derive(Deserialize)]
pub struct ApiError {
    pub message: String,
}

#[derive(Deserialize)]
struct ErrorBody {
    error: ApiError,
}

async fn run(
    config: &ProviderConfig,
    history: &[Message],
    tx: &EventSender,
) -> Result<(), RequestError> {
    let route = Route::to(&config.endpoint, config.direct)?;
    let request = route.client.post(config.endpoint.clone());
    let (request, parse): (RequestBuilder, Parse) = match config.protocol {
        Protocol::OpenAi => (
            request
                .bearer_auth(&config.api_key)
                .json(&openai::request_body(&config.model, history)),
            openai::parse,
        ),
        Protocol::Anthropic => (
            request
                .header("x-api-key", &config.api_key)
                .header("anthropic-version", anthropic::VERSION)
                .json(&anthropic::request_body(&config.model, history)),
            anthropic::parse,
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
    loop {
        let bytes = match response.chunk().await {
            Ok(Some(bytes)) => bytes,
            Ok(None) => break,
            Err(error) => return Err(route.explain(error).await),
        };
        for data in decoder.push(&bytes) {
            let progress = parse(&data)?;
            for event in progress.events {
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
        .map(|body| body.error.message.chars().take(300).collect::<String>());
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
        Some(detail) if status != StatusCode::UNAUTHORIZED => format!("{summary}: {detail}"),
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
    use serde_json::Value;

    use super::*;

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
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://127.0.0.1:{}/v1/",
            listener.local_addr().unwrap().port()
        );
        let reply = format!("HTTP/1.1 {status}\r\nconnection: close\r\n\r\n{body}");
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            tx.send(read_request(&mut stream)).unwrap();
            stream.write_all(reply.as_bytes()).unwrap();
        });
        (url, rx)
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
