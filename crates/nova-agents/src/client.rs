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
    AgentCommand, AgentEvent, AgentKind, ConfigOption, FieldAnswer, Gateway, Prompt, QuestionField,
    TurnEnd,
    adapt::Adapter,
    failure::{explain, missing_key},
    process,
    protocol::{
        AUTH_REQUIRED, NO_MODEL, config_options, initialize_params, login_methods,
        permission_request, question_reply, question_request, session_update,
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
    /// 正在工作时就是中途补充，智能体做完手上这一步会看到。
    Prompt(Prompt),
    Cancel,
    /// 回答审批。`choice` 为空表示取消。
    Answer {
        key: u64,
        choice: Option<String>,
    },
    /// 回答提问。`answers` 为空表示跳过。
    Reply {
        key: u64,
        answers: Option<Vec<FieldAnswer>>,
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
    pub fn prompt(&self, prompt: impl Into<Prompt>) {
        self.send(AgentRequest::Prompt(prompt.into()));
    }

    /// 停止当前这一轮。等待审批的操作都算取消。
    pub fn cancel(&self) {
        self.send(AgentRequest::Cancel);
    }

    /// 回答审批。`None` 表示取消。
    pub fn answer(&self, key: u64, choice: Option<String>) {
        self.send(AgentRequest::Answer { key, choice });
    }

    /// 回答提问。`None` 表示跳过。
    pub fn reply(&self, key: u64, answers: Option<Vec<FieldAnswer>>) {
        self.send(AgentRequest::Reply { key, answers });
    }

    pub fn set_option(&self, id: String, value: String) {
        self.send(AgentRequest::SetOption { id, value });
    }

    /// 用浏览器登录。在终端登录的方式用 [`open_login`](crate::open_login)。
    pub fn login(&self, method: String) {
        self.send(AgentRequest::Login(method));
    }
}

/// 怎样打开会话。
#[derive(Debug, Clone, Default)]
pub struct SessionStart {
    /// 上次 [`AgentEvent::Ready`] 给出的编号。
    pub resume: Option<String>,
    /// 希望使用的选项：类别和值，按顺序设置。没有这个值时用智能体的默认值。
    /// 权限方式不在里面时是逐项审批。
    pub options: Vec<(String, String)>,
    /// 有它时模型请求都发给它，否则用智能体自己登录的账号。
    pub gateway: Option<Gateway>,
}

/// 启动适配器并打开会话。
pub fn connect(
    kind: AgentKind,
    mut command: AgentCommand,
    cwd: PathBuf,
    start: SessionStart,
) -> (AgentHandle, UnboundedReceiver<AgentEvent>) {
    let (handle, inbox) = AgentHandle::channel();
    let (events, stream) = unbounded();
    if start.gateway.is_some() {
        command.env.extend(kind.gateway_env());
    }
    process::runtime().spawn(async move {
        let reason = match run(kind, &command, &cwd, start, inbox, &events).await {
            Ok(()) => return,
            Err(reason) => reason,
        };
        let _ = events.unbounded_send(AgentEvent::Closed(reason));
    });
    (handle, stream)
}

fn key_rejected() -> &'static str {
    tr(
        "Nova 账号没有被接受，请点左下角退出后重新登录。",
        "Your Nova account was not accepted. Sign out at the bottom left, then sign in again.",
    )
}

/// 已发出、等待回复的请求。
enum Pending {
    Initialize,
    Gateway,
    NewSession {
        context_lost: bool,
    },
    Resume,
    AskMode {
        context_lost: bool,
    },
    /// 设置用户上次选过的选项。失败时保持现在的选项。
    Restore {
        options: Vec<ConfigOption>,
        context_lost: bool,
    },
    Prompt,
    Steer(Prompt),
    SetOption,
    Login,
    /// 随回答一起发出的请求，结果不用看。
    Extra,
}

struct Client<'a> {
    kind: AgentKind,
    adapter: Adapter,
    cwd: &'a Path,
    resume: Option<String>,
    gateway: Option<Gateway>,
    wanted: VecDeque<(String, String)>,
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
    queued: VecDeque<Prompt>,
    /// 等用户审批或回答时补充的话。这时交出去，对方会拖到整轮结束才看，所以等答完再交。
    held: Vec<Prompt>,
    prompting: bool,
    permissions: HashMap<u64, Value>,
    questions: HashMap<u64, (Value, Vec<QuestionField>)>,
    /// 程序最近一次报告的选项。
    options: Vec<ConfigOption>,
    kill_at: Option<Instant>,
}

async fn run(
    kind: AgentKind,
    command: &AgentCommand,
    cwd: &Path,
    start: SessionStart,
    mut inbox: mpsc::UnboundedReceiver<AgentRequest>,
    events: &UnboundedSender<AgentEvent>,
) -> Result<(), String> {
    let mut child = process::spawn(command, cwd)
        .map_err(|error| format!("{}: {error}", tr("启动失败", "Could not start")))?;
    let mut stdin = child.stdin().take().expect("已设置管道");
    let stdout = child.stdout().take().expect("已设置管道");
    let mut stderr = keep_last_lines(child.stderr().take().expect("已设置管道"));
    let mut lines = BufReader::new(stdout).lines();

    let mut client = Client {
        kind,
        adapter: Adapter::new(kind, cwd).with_arguments(&command.args),
        cwd,
        resume: start.resume,
        gateway: start.gateway,
        wanted: start.options.into(),
        events,
        outbox: VecDeque::new(),
        pending: HashMap::new(),
        next_id: 1,
        initialized: Value::Null,
        session: None,
        ready: false,
        untitled: false,
        queued: VecDeque::new(),
        held: Vec::new(),
        prompting: false,
        permissions: HashMap::new(),
        questions: HashMap::new(),
        options: Vec::new(),
        kill_at: None,
    };
    let params = client.adapter.initialize(initialize_params());
    client.request("initialize", params, Pending::Initialize);

    let result = loop {
        if let Err(error) = flush(&mut client.outbox, &mut stdin).await {
            break Err(describe_exit(&error.to_string(), &mut stderr).await);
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
                Ok(None) => break Err(describe_exit("", &mut stderr).await),
                Err(error) => break Err(describe_exit(&error.to_string(), &mut stderr).await),
            },
            request = inbox.recv() => match request {
                Some(request) => client.handle(request),
                // 界面已经放弃这个会话。
                None => break Ok(()),
            },
            _ = sleep_until(kill_at.unwrap_or_else(Instant::now)), if kill_at.is_some() => {
                break Err(tr("它没有响应停止，已强制结束。再发一条消息会接着之前的对话", "It did not respond to Stop and was ended. Your next message continues the conversation").into());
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

struct Stderr {
    kept: Arc<Mutex<VecDeque<String>>>,
    reader: tokio::task::JoinHandle<()>,
}

/// 持续读走错误输出，只留最后几行，用来说明退出原因。
fn keep_last_lines(stderr: ChildStderr) -> Stderr {
    let kept = Arc::new(Mutex::new(VecDeque::new()));
    let sink = kept.clone();
    let reader = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let mut kept = sink.lock().unwrap();
            if kept.len() == STDERR_LINES {
                kept.pop_front();
            }
            kept.push_back(line);
        }
    });
    Stderr { kept, reader }
}

async fn describe_exit(error: &str, stderr: &mut Stderr) -> String {
    // 进程刚退出时错误输出可能还没读完。它启动的子进程可能还开着管道，所以不能一直等。
    let _ = tokio::time::timeout(Duration::from_millis(500), &mut stderr.reader).await;
    let lines: Vec<_> = stderr.kept.lock().unwrap().iter().cloned().collect();
    let detail = if lines.is_empty() {
        error.to_string()
    } else {
        lines.join("\n")
    };
    format!(
        "{}\n{detail}",
        tr(
            "连接意外断开了。再发一条消息会重新连接，接着之前的对话。",
            "The connection ended unexpectedly. Your next message reconnects and continues the conversation."
        )
    )
    .trim_end()
    .to_string()
}

impl Client<'_> {
    fn emit(&self, event: AgentEvent) {
        let _ = self.events.unbounded_send(event);
    }

    fn emit_options(&mut self, options: Vec<ConfigOption>) {
        if self.adapter.strayed(&options) {
            self.set_option("mode", self.kind.ask_mode(), Pending::SetOption);
        }
        self.options = options.clone();
        let options = self.adapter.options(options);
        self.emit(AgentEvent::Options(options));
    }

    fn request(&mut self, method: &str, params: Value, pending: Pending) {
        let id = self.next_id;
        self.next_id += 1;
        self.pending.insert(id, pending);
        self.outbox
            .push_back(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
    }

    fn reply(&mut self, id: Value, result: Value) {
        let result = self.adapter.outgoing(&id, result);
        for (method, params) in self.adapter.take_requests() {
            self.request(method, params, Pending::Extra);
        }
        self.outbox
            .push_back(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    fn handle(&mut self, request: AgentRequest) {
        match request {
            AgentRequest::Prompt(prompt) => {
                // 停止之后才发的消息属于下一轮。
                let running = self.prompting && self.queued.is_empty() && self.kill_at.is_none();
                if running && self.can_steer() {
                    self.held.push(prompt);
                    self.send_held();
                } else {
                    self.queued.push_back(prompt);
                    self.send_queued();
                }
            }
            AgentRequest::Cancel => self.cancel(),
            AgentRequest::Answer { key, choice } => {
                if let Some(id) = self.permissions.remove(&key) {
                    self.answer(id, choice);
                    self.send_held();
                }
            }
            AgentRequest::Reply { key, answers } => {
                if let Some((id, fields)) = self.questions.remove(&key) {
                    self.reply(id, question_reply(&fields, answers));
                    self.send_held();
                }
            }
            AgentRequest::SetOption { id, value } => {
                if self.adapter.owns_mode() && id == "mode" {
                    match self.adapter.set_mode(&value) {
                        Some(own) => self.set_option(&id, own, Pending::SetOption),
                        None => self.emit_options(self.options.clone()),
                    }
                } else if self.session.is_some() {
                    self.set_option(&id, &value, Pending::SetOption);
                }
            }
            AgentRequest::Login(method) => {
                self.request("authenticate", json!({"methodId": method}), Pending::Login);
            }
        }
    }

    fn set_option(&mut self, id: &str, value: &str, pending: Pending) {
        let params = json!({"sessionId": self.session, "configId": id, "value": value});
        self.request("session/set_config_option", params, pending);
    }

    /// 把补充的话交给正在工作的智能体。它正好做完时会要求另发一条消息。
    fn can_steer(&self) -> bool {
        self.initialized["_meta"]["steering"]["supported"] == true
    }

    fn steer(&mut self, prompt: Prompt) {
        let params = json!({
            "sessionId": self.session,
            "prompt": prompt.blocks(),
            "_meta": {"steering": {"idleBehavior": "promptRequired"}},
        });
        self.request("_session/steering", params, Pending::Steer(prompt));
    }

    fn send_held(&mut self) {
        if self.permissions.is_empty() && self.questions.is_empty() {
            for prompt in std::mem::take(&mut self.held) {
                self.steer(prompt);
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
        self.queued.clear();
        self.held.clear();
        // 协议要求：取消时，所有等待中的审批都回答“已取消”。
        for (_, id) in std::mem::take(&mut self.permissions) {
            self.answer(id, None);
        }
        for (_, (id, _)) in std::mem::take(&mut self.questions) {
            self.reply(id, json!({"action": "cancel"}));
        }
        self.kill_at
            .get_or_insert_with(|| Instant::now() + CANCEL_GRACE);
    }

    fn send_queued(&mut self) {
        if !self.ready || self.prompting {
            return;
        }
        if let Some(prompt) = self.queued.pop_front() {
            if let Some(name) = self.adapter.refused(&prompt.text) {
                let reason = tr(
                    "Nova 里不能用这个命令",
                    "This command is not available in Nova",
                );
                self.emit(AgentEvent::TurnStarted);
                self.emit(AgentEvent::Error(format!("{reason}: /{name}")));
                self.emit(AgentEvent::TurnEnded(TurnEnd::Failed));
                return self.send_queued();
            }
            self.prompting = true;
            self.emit(AgentEvent::TurnStarted);
            // 没有标题时 Codex 会另开一个会话来起名：要多花一次额度，而且那个会话
            // 不听 `gateway_env` 里的设置，会把密钥临时写进用户文件夹。
            let untitled = std::mem::take(&mut self.untitled);
            if untitled && self.kind == AgentKind::Codex && self.gateway.is_some() {
                let title: String = prompt.text.chars().take(TITLE_CHARS).collect();
                let params = json!({"sessionId": self.session, "title": title});
                self.request("session/set_title", params, Pending::Extra);
            }
            let images = &self.initialized["agentCapabilities"]["promptCapabilities"]["image"];
            let prompt = if *images == false {
                prompt.images_as_files()
            } else {
                prompt
            };
            let params = json!({"sessionId": self.session, "prompt": prompt.blocks()});
            self.request("session/prompt", params, Pending::Prompt);
        }
    }

    fn open_session(&mut self) {
        let capabilities = &self.initialized["agentCapabilities"]["sessionCapabilities"];
        let can_resume = !capabilities["resume"].is_null();
        match &self.resume {
            Some(id) if can_resume && self.adapter.remembers(id) => {
                let params = json!({"sessionId": id, "cwd": self.cwd, "mcpServers": []});
                let params = self.adapter.session(params);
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
        let params = self.adapter.session(params);
        self.request("session/new", params, Pending::NewSession { context_lost });
    }

    /// 处理一条消息。返回错误表示会话不能继续。
    fn receive(&mut self, message: Value) -> Result<(), String> {
        let Some(mut message) = self.adapter.incoming(message) else {
            return Ok(());
        };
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
                    match event {
                        AgentEvent::Options(options) => self.emit_options(options),
                        event => self.emit(event),
                    }
                }
            }
            ("session/request_permission", Some(id)) => {
                let (key, id) = (self.next_id, id.clone());
                self.next_id += 1;
                if let Some(choice) = self.adapter.approve(params)
                    && self.kill_at.is_none()
                {
                    self.answer(id, Some(choice));
                    return Ok(());
                }
                match permission_request(key, params) {
                    // 停止之后才到的审批不再打扰用户。
                    Some(request) if self.kill_at.is_none() && !request.choices.is_empty() => {
                        self.permissions.insert(key, id);
                        self.emit(AgentEvent::Permission(request));
                    }
                    _ => self.answer(id, None),
                }
            }
            ("elicitation/create", Some(id)) => {
                let (key, id) = (self.next_id, id.clone());
                self.next_id += 1;
                match question_request(key, params) {
                    Some(request) if self.kill_at.is_none() => {
                        self.questions.insert(key, (id, request.fields.clone()));
                        self.emit(AgentEvent::Question(request));
                    }
                    _ => self.reply(id, json!({"action": "cancel"})),
                }
            }
            ("$/cancel_request", _) => {
                let id = &params["requestId"];
                let permission = self.permissions.iter().find(|(_, found)| *found == id);
                let question = self.questions.iter().find(|(_, (found, _))| found == id);
                let key = permission
                    .map(|(key, _)| *key)
                    .or(question.map(|(key, _)| *key));
                if let Some(key) = key {
                    self.permissions.remove(&key);
                    self.questions.remove(&key);
                    self.emit(AgentEvent::Withdrawn(key));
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
                let offered = !self.initialized["agentCapabilities"]["providers"].is_null();
                let Some(gateway) = &self.gateway else {
                    self.open_session();
                    return Ok(());
                };
                match self.kind.gateway_params(gateway).filter(|_| offered) {
                    Some(params) => self.request("providers/set", params, Pending::Gateway),
                    // 不支持时不能照常继续，否则会悄悄用掉用户自己的账号。
                    None => {
                        return Err(tr(
                            "这个版本的连接组件不能使用 Nova 账号",
                            "This connector version cannot use your Nova account",
                        )
                        .into());
                    }
                }
            }
            (Pending::Gateway, None) => self.open_session(),
            (Pending::NewSession { .. } | Pending::Resume, Some(_))
                if auth && self.gateway.is_some() =>
            {
                return Err(key_rejected().into());
            }
            (Pending::NewSession { .. } | Pending::Resume, Some(error))
                if error["code"] == NO_MODEL && self.gateway.is_some() =>
            {
                return Err(format!(
                    "{} {} {}",
                    tr("Nova 账号里没有", "Your Nova account has no model that"),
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
                    return Err(tr(
                        "没能打开会话，请重试",
                        "The session could not be opened. Try again",
                    )
                    .into());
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
                self.restore(config_options(&result), context_lost)
            }
            (Pending::Restore { context_lost, .. }, None) => {
                self.restore(config_options(&result), context_lost)
            }
            (
                Pending::Restore {
                    options,
                    context_lost,
                },
                Some(_),
            ) => self.restore(options, context_lost),
            // 切不到逐项审批就不能开工，否则可能不经同意改文件。
            (Pending::AskMode { .. }, Some(error)) => {
                return Err(format!(
                    "{}: {}",
                    tr(
                        "不能切换到逐项审批，已停止",
                        "Could not turn on approval for every action, so it was stopped"
                    ),
                    explain(&error)
                ));
            }
            // 密钥在启动时交给程序，所以要断开，填好后发下一条消息会重新启动。
            (Pending::Prompt, Some(error)) if missing_key(&error) => return Err(explain(&error)),
            (Pending::Prompt, error) => {
                self.prompting = false;
                self.kill_at = None;
                self.permissions.clear();
                self.questions.clear();
                let end = match &error {
                    Some(error) => {
                        let text = match auth {
                            true => key_rejected().into(),
                            false => explain(error),
                        };
                        self.emit(AgentEvent::Error(text));
                        TurnEnd::Failed
                    }
                    None => TurnEnd::parse(&result),
                };
                self.emit(AgentEvent::TurnEnded(end));
                self.queued.extend(self.held.drain(..));
                self.send_queued();
            }
            (Pending::Steer(_), None) if result["outcome"] == "injected" => {}
            // 没赶上这一轮，或智能体暂时不能接受：作为下一条消息发出，不能丢。
            (Pending::Steer(prompt), _) => {
                if self.kill_at.is_none() {
                    self.queued.push_back(prompt);
                    self.send_queued();
                }
            }
            (Pending::SetOption, None) => {
                self.emit_options(config_options(&result));
            }
            (Pending::Extra, _) => {}
            (Pending::Login, None) => self.emit(AgentEvent::LoggedIn),
            (Pending::SetOption | Pending::Login, Some(error)) => {
                self.emit(AgentEvent::Error(explain(&error)));
            }
            (Pending::Initialize | Pending::Gateway | Pending::NewSession { .. }, Some(error)) => {
                return Err(explain(&error));
            }
        }
        Ok(())
    }

    /// 会话打开后先切到逐项审批，再接受消息。
    fn ask_first(&mut self, result: Value, context_lost: bool) {
        let options = config_options(&result);
        if !self.adapter.has_own_mode() {
            self.restore(options, context_lost);
            return;
        }
        let wanted = self.kind.ask_mode();
        let mode = options.iter().find(|option| option.category == "mode");
        if mode.is_some_and(|mode| mode.current == wanted) {
            self.restore(options, context_lost);
            return;
        }
        let id = mode.map_or("mode", |mode| mode.id.as_str()).to_string();
        self.set_option(&id, wanted, Pending::AskMode { context_lost });
    }

    /// 逐个恢复用户选过的选项，全部处理完才接受消息。换模型后能选的思考强度可能不同，
    /// 所以每次都按最新的选项判断。
    fn restore(&mut self, options: Vec<ConfigOption>, context_lost: bool) {
        while let Some((category, mut value)) = self.wanted.pop_front() {
            if self.adapter.owns_mode() && category == "mode" {
                match self.adapter.set_mode(&value) {
                    Some(own) => value = own.into(),
                    None => continue,
                }
            }
            let option = options.iter().find(|option| {
                (option.category == category || option.id == category)
                    && option.current != value
                    && option.choices.iter().any(|choice| choice.value == value)
            });
            if let Some(id) = option.map(|option| option.id.clone()) {
                let pending = Pending::Restore {
                    options,
                    context_lost,
                };
                self.set_option(&id, &value, pending);
                return;
            }
        }
        self.make_ready(options, context_lost);
    }

    fn make_ready(&mut self, options: Vec<ConfigOption>, context_lost: bool) {
        self.ready = true;
        self.options = options.clone();
        let options = self.adapter.options(options);
        self.emit(AgentEvent::Ready {
            id: self.session.clone().unwrap_or_default(),
            options,
            context_lost,
            steering: self.can_steer(),
        });
        self.send_queued();
    }
}
