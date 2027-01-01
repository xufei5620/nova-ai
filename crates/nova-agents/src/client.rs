use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use nova_core::tr;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader},
    process::{ChildStderr, ChildStdin},
    sync::mpsc,
    time::{Instant, sleep_until},
};

use crate::{
    AgentCommand, AgentEvent, AgentKind, Gateway, TurnEnd, process,
    protocol::{
        AUTH_REQUIRED, NO_MODEL, config_options, initialize_params, login_methods,
        permission_request, session_update,
    },
};

/// 点了停止之后，等智能体自己收尾的时间。到时还没停就直接结束进程。
const CANCEL_GRACE: Duration = Duration::from_secs(10);
/// 关闭输入后，等适配器自己退出的时间。
const EXIT_GRACE: Duration = Duration::from_secs(2);
const STDERR_LINES: usize = 8;
const TITLE_CHARS: usize = 60;

/// 界面发给智能体的操作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentRequest {
    Prompt(String),
    Cancel,
    /// 回答审批。`choice` 为空表示取消。
    Answer {
        key: u64,
        choice: Option<String>,
    },
    SetOption {
        id: String,
        value: String,
    },
    Login(String),
}

/// 一个运行中的智能体会话。丢弃它就会结束适配器进程。
pub struct AgentHandle {
    requests: mpsc::UnboundedSender<AgentRequest>,
}

impl AgentHandle {
    /// 只有通道、没有进程的句柄，给演示和测试用。
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<AgentRequest>) {
        let (requests, inbox) = mpsc::unbounded_channel();
        (Self { requests }, inbox)
    }

    fn send(&self, request: AgentRequest) {
        let _ = self.requests.send(request);
    }

    /// 会话还没就绪时先排队。
    pub fn prompt(&self, text: String) {
        self.send(AgentRequest::Prompt(text));
    }

    /// 停止当前这一轮。等待审批的操作都算取消。
    pub fn cancel(&self) {
        self.send(AgentRequest::Cancel);
    }

    /// 回答审批。`None` 表示取消。
    pub fn answer(&self, key: u64, choice: Option<String>) {
        self.send(AgentRequest::Answer { key, choice });
    }

    pub fn set_option(&self, id: String, value: String) {
        self.send(AgentRequest::SetOption { id, value });
    }

    /// 用浏览器登录。在终端登录的方式用 [`open_login`](crate::open_login)。
    pub fn login(&self, method: String) {
        self.send(AgentRequest::Login(method));
    }
}

/// 启动适配器并打开会话。`resume` 是上次 [`AgentEvent::Ready`] 给出的编号。
/// 有 `gateway` 时模型请求都发给它，否则用智能体自己登录的账号。
pub fn connect(
    kind: AgentKind,
    mut command: AgentCommand,
    cwd: PathBuf,
    resume: Option<String>,
    gateway: Option<Gateway>,
) -> (AgentHandle, UnboundedReceiver<AgentEvent>) {
    let (handle, inbox) = AgentHandle::channel();
    let (events, stream) = unbounded();
    if gateway.is_some() {
        command.env.extend(kind.gateway_env());
    }
    process::runtime().spawn(async move {
        let reason = match run(kind, &command, &cwd, resume, gateway, inbox, &events).await {
            Ok(()) => return,
            Err(reason) => reason,
        };
        let _ = events.unbounded_send(AgentEvent::Closed(reason));
    });
    (handle, stream)
}

/// 已发出、等待回复的请求。
enum Pending {
    Initialize,
    Gateway,
    NewSession { context_lost: bool },
    Resume,
    AskMode { context_lost: bool },
    Prompt,
    SetOption,
    Login,
    Title,
}

struct Client<'a> {
    kind: AgentKind,
    cwd: &'a Path,
    resume: Option<String>,
    gateway: Option<Gateway>,
    events: &'a UnboundedSender<AgentEvent>,
    /// 写给适配器的消息，由主循环逐条发出。
    outbox: VecDeque<Value>,
    pending: HashMap<u64, Pending>,
    next_id: u64,
    initialized: Value,
    session: Option<String>,
    ready: bool,
    /// 新会话还没有标题。
    untitled: bool,
    queued: VecDeque<String>,
    prompting: bool,
    permissions: HashMap<u64, Value>,
    kill_at: Option<Instant>,
}

async fn run(
    kind: AgentKind,
    command: &AgentCommand,
    cwd: &Path,
    resume: Option<String>,
    gateway: Option<Gateway>,
    mut inbox: mpsc::UnboundedReceiver<AgentRequest>,
    events: &UnboundedSender<AgentEvent>,
) -> Result<(), String> {
    let mut child = process::spawn(command, cwd)
        .map_err(|error| format!("{}: {error}", tr("启动失败", "Could not start")))?;
    let mut stdin = child.stdin().take().expect("已设置管道");
    let stdout = child.stdout().take().expect("已设置管道");
    let stderr = keep_last_lines(child.stderr().take().expect("已设置管道"));
    let mut lines = BufReader::new(stdout).lines();

    let mut client = Client {
        kind,
        cwd,
        resume,
        gateway,
        events,
        outbox: VecDeque::new(),
        pending: HashMap::new(),
        next_id: 1,
        initialized: Value::Null,
        session: None,
        ready: false,
        untitled: false,
        queued: VecDeque::new(),
        prompting: false,
        permissions: HashMap::new(),
        kill_at: None,
    };
    client.request("initialize", initialize_params(), Pending::Initialize);

    let result = loop {
        if let Err(error) = flush(&mut client.outbox, &mut stdin).await {
            break Err(describe_exit(&error.to_string(), &stderr));
        }
        let kill_at = client.kill_at;
        tokio::select! {
            line = lines.next_line() => match line {
                // 个别依赖会往标准输出打日志，不是消息的行直接跳过。
                Ok(Some(line)) => if let Ok(message) = serde_json::from_str(&line)
                    && let Err(reason) = client.receive(message)
                {
                    break Err(reason);
                },
                Ok(None) => break Err(describe_exit("", &stderr)),
                Err(error) => break Err(describe_exit(&error.to_string(), &stderr)),
            },
            request = inbox.recv() => match request {
                Some(request) => client.handle(request),
                // 界面已经放弃这个会话。
                None => break Ok(()),
            },
            _ = sleep_until(kill_at.unwrap_or_else(Instant::now)), if kill_at.is_some() => {
                break Err(tr("智能体没有响应停止，已强制结束", "The agent ignored Stop and was ended").into());
            }
        }
    };
    // 关掉输入让适配器自己清理，超时再强制结束整棵进程树。
    drop(stdin);
    let _ = tokio::time::timeout(EXIT_GRACE, child.wait()).await;
    let _ = child.start_kill();
    let _ = tokio::time::timeout(EXIT_GRACE, child.wait()).await;
    result
}

async fn flush(outbox: &mut VecDeque<Value>, stdin: &mut ChildStdin) -> std::io::Result<()> {
    while let Some(message) = outbox.pop_front() {
        let mut line = message.to_string();
        line.push('\n');
        stdin.write_all(line.as_bytes()).await?;
    }
    stdin.flush().await
}

/// 持续读走错误输出，只留最后几行，用来说明退出原因。
fn keep_last_lines(stderr: ChildStderr) -> Arc<Mutex<VecDeque<String>>> {
    let kept = Arc::new(Mutex::new(VecDeque::new()));
    let sink = kept.clone();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let mut kept = sink.lock().unwrap();
            if kept.len() == STDERR_LINES {
                kept.pop_front();
            }
            kept.push_back(line);
        }
    });
    kept
}

fn describe_exit(error: &str, stderr: &Mutex<VecDeque<String>>) -> String {
    let lines: Vec<_> = stderr.lock().unwrap().iter().cloned().collect();
    let detail = if lines.is_empty() {
        error.to_string()
    } else {
        lines.join("\n")
    };
    format!(
        "{}\n{detail}",
        tr("智能体进程已退出", "The agent process exited")
    )
    .trim_end()
    .to_string()
}

fn key_rejected() -> &'static str {
    tr(
        "设置里的密钥无效或已失效",
        "The key from Settings is not valid or has expired",
    )
}

fn error_text(error: &Value) -> String {
    let message = error["message"].as_str().unwrap_or("?");
    match error["data"]["details"].as_str() {
        Some(details) => format!("{message}: {details}"),
        None => message.to_string(),
    }
}

impl Client<'_> {
    fn emit(&self, event: AgentEvent) {
        let _ = self.events.unbounded_send(event);
    }

    fn request(&mut self, method: &str, params: Value, pending: Pending) {
        let id = self.next_id;
        self.next_id += 1;
        self.pending.insert(id, pending);
        self.outbox
            .push_back(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
    }

    fn reply(&mut self, id: Value, result: Value) {
        self.outbox
            .push_back(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    fn handle(&mut self, request: AgentRequest) {
        match request {
            AgentRequest::Prompt(text) => {
                self.queued.push_back(text);
                self.send_queued();
            }
            AgentRequest::Cancel => self.cancel(),
            AgentRequest::Answer { key, choice } => {
                if let Some(id) = self.permissions.remove(&key) {
                    self.answer(id, choice);
                }
            }
            AgentRequest::SetOption { id, value } => {
                if let Some(session) = self.session.clone() {
                    let params = json!({"sessionId": session, "configId": id, "value": value});
                    self.request("session/set_config_option", params, Pending::SetOption);
                }
            }
            AgentRequest::Login(method) => {
                self.request("authenticate", json!({"methodId": method}), Pending::Login);
            }
        }
    }

    fn answer(&mut self, id: Value, choice: Option<String>) {
        let outcome = match choice {
            Some(choice) => json!({"outcome": "selected", "optionId": choice}),
            None => json!({"outcome": "cancelled"}),
        };
        self.reply(id, json!({"outcome": outcome}));
    }

    fn cancel(&mut self) {
        if !self.prompting {
            // 还没发出去的消息直接作废。
            if !self.queued.is_empty() {
                self.queued.clear();
                self.emit(AgentEvent::TurnEnded(TurnEnd::Cancelled));
            }
            return;
        }
        let params = json!({"sessionId": self.session});
        self.outbox
            .push_back(json!({"jsonrpc": "2.0", "method": "session/cancel", "params": params}));
        // 协议要求：取消时，所有等待中的审批都回答“已取消”。
        for (_, id) in std::mem::take(&mut self.permissions) {
            self.answer(id, None);
        }
        self.kill_at
            .get_or_insert_with(|| Instant::now() + CANCEL_GRACE);
    }

    fn send_queued(&mut self) {
        if !self.ready || self.prompting {
            return;
        }
        if let Some(text) = self.queued.pop_front() {
            self.prompting = true;
            // 没有标题时 Codex 会另开一个会话来起名：要多花一次额度，而且那个会话
            // 不听 `gateway_env` 里的设置，会把密钥临时写进用户文件夹。
            let untitled = std::mem::take(&mut self.untitled);
            if untitled && self.kind == AgentKind::Codex && self.gateway.is_some() {
                let title: String = text.chars().take(TITLE_CHARS).collect();
                let params = json!({"sessionId": self.session, "title": title});
                self.request("session/set_title", params, Pending::Title);
            }
            let params = json!({
                "sessionId": self.session,
                "prompt": [{"type": "text", "text": text}],
            });
            self.request("session/prompt", params, Pending::Prompt);
        }
    }

    fn open_session(&mut self) {
        let capabilities = &self.initialized["agentCapabilities"]["sessionCapabilities"];
        let can_resume = !capabilities["resume"].is_null();
        match &self.resume {
            Some(id) if can_resume => {
                let params = json!({"sessionId": id, "cwd": self.cwd, "mcpServers": []});
                self.request("session/resume", params, Pending::Resume);
            }
            resume => {
                let context_lost = resume.is_some();
                self.new_session(context_lost);
            }
        }
    }

    fn new_session(&mut self, context_lost: bool) {
        let params = json!({"cwd": self.cwd, "mcpServers": []});
        self.request("session/new", params, Pending::NewSession { context_lost });
    }

    /// 处理一条消息。返回错误表示会话不能继续。
    fn receive(&mut self, mut message: Value) -> Result<(), String> {
        let Some(method) = message["method"].as_str().map(str::to_string) else {
            let pending = message["id"]
                .as_u64()
                .and_then(|id| self.pending.remove(&id));
            return match pending {
                Some(pending) => self.response(pending, message),
                None => Ok(()),
            };
        };
        let params = &message["params"];
        match (method.as_str(), message.get("id")) {
            ("session/update", _) => {
                // 子智能体等其他会话的更新不混进来。
                if params["sessionId"].as_str() == self.session.as_deref()
                    && let Some(event) = session_update(&params["update"])
                {
                    self.emit(event);
                }
            }
            ("session/request_permission", Some(id)) => {
                let (key, id) = (self.next_id, id.clone());
                self.next_id += 1;
                match permission_request(key, params) {
                    // 停止之后才到的审批不再打扰用户。
                    Some(request) if self.kill_at.is_none() && !request.choices.is_empty() => {
                        self.permissions.insert(key, id);
                        self.emit(AgentEvent::Permission(request));
                    }
                    _ => self.answer(id, None),
                }
            }
            (_, Some(_)) => {
                let id = message["id"].take();
                self.outbox.push_back(json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": "Method not found"},
                }));
            }
            _ => {}
        }
        Ok(())
    }

    fn response(&mut self, pending: Pending, mut message: Value) -> Result<(), String> {
        let error = message.get("error").filter(|e| !e.is_null()).cloned();
        let auth = error.as_ref().is_some_and(|e| e["code"] == AUTH_REQUIRED);
        let result = message["result"].take();
        match (pending, error) {
            (Pending::Initialize, None) => {
                self.initialized = result;
                match &self.gateway {
                    // 不支持时不能照常继续，否则会悄悄用掉用户自己的账号。
                    Some(_) if self.initialized["agentCapabilities"]["providers"].is_null() => {
                        return Err(tr(
                            "这个版本的连接组件不能使用设置里的密钥",
                            "This connector version cannot use the key from Settings",
                        )
                        .into());
                    }
                    Some(gateway) => {
                        let params = self.kind.gateway_params(gateway);
                        self.request("providers/set", params, Pending::Gateway);
                    }
                    None => self.open_session(),
                }
            }
            (Pending::Gateway, None) => self.open_session(),
            (Pending::NewSession { .. } | Pending::Resume, Some(_))
                if auth && self.gateway.is_some() =>
            {
                return Err(key_rejected().into());
            }
            (Pending::NewSession { .. } | Pending::Resume, Some(error))
                if error["code"] == NO_MODEL =>
            {
                return Err(format!(
                    "{} {} {}",
                    tr(
                        "设置里的密钥没有",
                        "The key from Settings has no model that"
                    ),
                    self.kind.label(),
                    tr("能用的模型", "can use")
                ));
            }
            (Pending::NewSession { .. } | Pending::Resume | Pending::Prompt, Some(_))
                if auth && self.gateway.is_none() =>
            {
                self.prompting = false;
                self.ready = false;
                self.queued.clear();
                self.emit(AgentEvent::LoginRequired(login_methods(&self.initialized)));
            }
            (Pending::NewSession { context_lost }, None) => {
                self.session = result["sessionId"].as_str().map(Into::into);
                if self.session.is_none() {
                    return Err(
                        tr("智能体没有返回会话编号", "The agent returned no session").into(),
                    );
                }
                self.untitled = true;
                self.ask_first(result, context_lost);
            }
            (Pending::Resume, None) => {
                self.session = self.resume.clone();
                self.ask_first(result, false);
            }
            // 旧会话可能已被清理，改开新会话，并告诉用户之前的内容它不记得了。
            (Pending::Resume, Some(_)) => self.new_session(true),
            (Pending::AskMode { context_lost }, None) => {
                self.make_ready(config_options(&result), context_lost)
            }
            // 切不到逐项审批就不能开工，否则可能不经同意改文件。
            (Pending::AskMode { .. }, Some(error)) => {
                return Err(format!(
                    "{}: {}",
                    tr(
                        "不能切换到逐项审批，已停止",
                        "Could not turn on approval for every action, so the agent was stopped"
                    ),
                    error_text(&error)
                ));
            }
            (Pending::Prompt, error) => {
                self.prompting = false;
                self.kill_at = None;
                self.permissions.clear();
                let end = match &error {
                    Some(error) => {
                        let text = if auth {
                            key_rejected().into()
                        } else {
                            error_text(error)
                        };
                        self.emit(AgentEvent::Error(text));
                        TurnEnd::Failed
                    }
                    None => TurnEnd::parse(&result),
                };
                self.emit(AgentEvent::TurnEnded(end));
                self.send_queued();
            }
            (Pending::SetOption, None) => {
                self.emit(AgentEvent::Options(config_options(&result)));
            }
            (Pending::Title, _) => {}
            (Pending::Login, None) => self.emit(AgentEvent::LoggedIn),
            (Pending::SetOption | Pending::Login, Some(error)) => {
                self.emit(AgentEvent::Error(error_text(&error)));
            }
            (Pending::Initialize | Pending::Gateway | Pending::NewSession { .. }, Some(error)) => {
                return Err(error_text(&error));
            }
        }
        Ok(())
    }

    /// 会话打开后先切到逐项审批，再接受消息。
    fn ask_first(&mut self, result: Value, context_lost: bool) {
        let options = config_options(&result);
        let wanted = self.kind.ask_mode();
        let mode = options.iter().find(|option| option.category == "mode");
        if mode.is_some_and(|mode| mode.current == wanted) {
            self.make_ready(options, context_lost);
            return;
        }
        let params = json!({
            "sessionId": self.session,
            "configId": mode.map_or("mode", |mode| mode.id.as_str()),
            "value": wanted,
        });
        self.request(
            "session/set_config_option",
            params,
            Pending::AskMode { context_lost },
        );
    }

    fn make_ready(&mut self, options: Vec<crate::ConfigOption>, context_lost: bool) {
        self.ready = true;
        self.emit(AgentEvent::Ready {
            id: self.session.clone().unwrap_or_default(),
            options,
            context_lost,
        });
        self.send_queued();
    }
}
