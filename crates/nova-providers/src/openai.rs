use std::{fmt, sync::OnceLock, time::Duration};

use nova_core::{Backend, EventSender, EventStream, Message, Role, SessionEvent, event_channel};
use reqwest::{Client, Response, StatusCode, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::runtime::Runtime;

use crate::sse::SseDecoder;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// 两段数据之间的最长等待。思考型模型首字较慢，所以留得宽。
const READ_TIMEOUT: Duration = Duration::from_secs(180);
const CANCEL_POLL: Duration = Duration::from_millis(100);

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
            Self::InvalidUrl => "接口地址格式不对",
            Self::InsecureUrl => "接口地址要用 https，只有本机地址可以用 http",
            Self::EmptyModel => "请填写模型名称",
            Self::EmptyKey => "请填写 API 密钥",
        })
    }
}

impl std::error::Error for ConfigError {}

#[derive(Clone)]
pub struct ProviderConfig {
    endpoint: Url,
    model: String,
    api_key: String,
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
    pub fn new(base_url: &str, model: &str, api_key: &str) -> Result<Self, ConfigError> {
        let base = base_url.trim().trim_end_matches('/');
        let endpoint =
            Url::parse(&format!("{base}/chat/completions")).map_err(|_| ConfigError::InvalidUrl)?;
        let local = matches!(
            endpoint.host_str(),
            Some("localhost" | "127.0.0.1" | "[::1]")
        );
        match endpoint.scheme() {
            "https" => {}
            "http" if local => {}
            "http" => return Err(ConfigError::InsecureUrl),
            _ => return Err(ConfigError::InvalidUrl),
        }
        let (model, api_key) = (model.trim(), api_key.trim());
        if model.is_empty() {
            return Err(ConfigError::EmptyModel);
        }
        if api_key.is_empty() {
            return Err(ConfigError::EmptyKey);
        }
        Ok(Self {
            endpoint,
            model: model.into(),
            api_key: api_key.into(),
        })
    }
}

pub struct OpenAiCompatible {
    config: ProviderConfig,
}

impl OpenAiCompatible {
    pub fn new(config: ProviderConfig) -> Self {
        Self { config }
    }
}

impl Backend for OpenAiCompatible {
    fn start(&self, history: &[Message]) -> EventStream {
        let (tx, rx) = event_channel();
        let config = self.config.clone();
        let body = request_body(&config.model, history);
        runtime().spawn(async move {
            tokio::select! {
                result = run(&config, body, &tx) => {
                    let event = match result {
                        Ok(()) => SessionEvent::Completed,
                        Err(reason) => SessionEvent::Failed(reason),
                    };
                    let _ = tx.unbounded_send(event);
                }
                // 接收方离开后立即断开连接，不等下一段数据。
                _ = cancelled(&tx) => {}
            }
        });
        rx
    }
}

fn runtime() -> &'static Runtime {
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

/// 共用一个客户端以复用连接。
fn client() -> Result<&'static Client, String> {
    static CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .connect_timeout(CONNECT_TIMEOUT)
                .read_timeout(READ_TIMEOUT)
                .build()
                .map_err(|e| format!("无法初始化网络：{e}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

async fn cancelled(tx: &EventSender) {
    while !tx.is_closed() {
        tokio::time::sleep(CANCEL_POLL).await;
    }
}

fn request_body(model: &str, history: &[Message]) -> Value {
    let messages: Vec<Value> = history
        .iter()
        .filter(|m| !m.text.is_empty())
        .map(|m| {
            let role = match m.role {
                Role::User => "user",
                Role::Assistant => "assistant",
            };
            json!({ "role": role, "content": m.text })
        })
        .collect();
    json!({ "model": model, "messages": messages, "stream": true })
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

#[derive(Deserialize)]
struct ApiError {
    message: String,
}

#[derive(Deserialize)]
struct ErrorBody {
    error: ApiError,
}

async fn run(config: &ProviderConfig, body: Value, tx: &EventSender) -> Result<(), String> {
    let mut response = client()?
        .post(config.endpoint.clone())
        .bearer_auth(&config.api_key)
        .json(&body)
        .send()
        .await
        .map_err(describe_network)?;
    if !response.status().is_success() {
        return Err(describe_status(response).await);
    }
    let mut decoder = SseDecoder::default();
    let mut finished = false;
    while let Some(bytes) = response.chunk().await.map_err(describe_network)? {
        for data in decoder.push(&bytes) {
            if data == "[DONE]" {
                return Ok(());
            }
            let chunk: Chunk =
                serde_json::from_str(&data).map_err(|_| "接口返回了无法识别的内容".to_string())?;
            if let Some(error) = chunk.error {
                return Err(error.message);
            }
            let Some(choice) = chunk.choices.into_iter().next() else {
                continue;
            };
            for (text, event) in [
                (
                    choice.delta.reasoning_content,
                    SessionEvent::ReasoningDelta as fn(_) -> _,
                ),
                (choice.delta.content, SessionEvent::TextDelta as fn(_) -> _),
            ] {
                if let Some(text) = text.filter(|t| !t.is_empty()) {
                    let _ = tx.unbounded_send(event(text));
                }
            }
            match choice.finish_reason.as_deref() {
                None => {}
                Some("length") => return Err("回复达到长度上限，已截断".into()),
                Some("content_filter") => return Err("内容被模型服务拦截".into()),
                Some("insufficient_system_resource" | "aborted") => {
                    return Err("模型服务中途停止，请重试".into());
                }
                Some(_) => finished = true,
            }
        }
    }
    // 有的兼容接口不发 [DONE]，但会给出 finish_reason。
    if finished {
        Ok(())
    } else {
        Err("连接中断，回复不完整".into())
    }
}

fn describe_network(error: reqwest::Error) -> String {
    if error.is_timeout() {
        "连接超时，请检查网络或代理".into()
    } else if error.is_connect() {
        "连不上接口，请检查网络、代理和接口地址".into()
    } else {
        "网络连接中断".into()
    }
}

async fn describe_status(response: Response) -> String {
    let status = response.status();
    let detail = response
        .text()
        .await
        .ok()
        .and_then(|body| serde_json::from_str::<ErrorBody>(&body).ok())
        .map(|body| body.error.message.chars().take(300).collect::<String>());
    let summary = match status {
        StatusCode::UNAUTHORIZED => "API 密钥无效".to_string(),
        StatusCode::PAYMENT_REQUIRED => "账户余额不足".into(),
        StatusCode::NOT_FOUND => "接口地址或模型名称不对".into(),
        StatusCode::TOO_MANY_REQUESTS => "请求太频繁或额度已用完".into(),
        s if s.is_server_error() => format!("模型服务出错（{}）", s.as_u16()),
        s => format!("请求被拒绝（{}）", s.as_u16()),
    };
    match detail {
        // 服务端的 401 提示可能带有部分密钥，不显示。
        Some(detail) if status != StatusCode::UNAUTHORIZED => format!("{summary}：{detail}"),
        _ => summary,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::{TcpListener, TcpStream},
        sync::mpsc,
        thread,
    };

    use futures_executor::block_on;
    use futures_util::StreamExt;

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

    /// 启动只应答一次的本地服务，返回配置和收到的请求。
    fn serve(status: &str, body: &str) -> (ProviderConfig, mpsc::Receiver<String>) {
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
        (
            ProviderConfig::new(&url, "test-model", "test-key").unwrap(),
            rx,
        )
    }

    fn collect(config: ProviderConfig, history: &[Message]) -> Vec<SessionEvent> {
        block_on(OpenAiCompatible::new(config).start(history).collect())
    }

    #[test]
    fn streams_reasoning_and_text() {
        let (config, requests) = serve(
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
    fn truncated_stream_is_a_failure() {
        let (config, _rx) = serve(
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
            "401 Unauthorized",
            "{\"error\":{\"message\":\"bad sk-123\"}}",
        );
        assert_eq!(
            collect(config, &[Message::user("一")]),
            [SessionEvent::Failed("API 密钥无效".into())]
        );
        let (config, _rx) = serve("400 Bad Request", "{\"error\":{\"message\":\"no model\"}}");
        assert_eq!(
            collect(config, &[Message::user("一")]),
            [SessionEvent::Failed("请求被拒绝（400）：no model".into())]
        );
    }

    #[test]
    fn dropping_the_stream_closes_the_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let events = OpenAiCompatible::new(ProviderConfig::new(&url, "m", "k").unwrap())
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
        let check = |url, model, key| ProviderConfig::new(url, model, key).map(|_| ());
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
        let config = ProviderConfig::new("https://a.com", "m", "secret-key").unwrap();
        assert!(!format!("{config:?}").contains("secret-key"));
    }
}
