//! 用官方的 agy 和本机的假模型检查：改文件、运行命令之前一定会先问。
//!
//! 规则由 agy 自己交给系统的命令行执行（Windows 上是 cmd.exe），只有真的运行才能确认。
//! 要下载约 340 MB，平时不运行，由 CI 在 Windows 上运行：
//! `cargo test -p nova-agents --test antigravity -- --ignored --nocapture`

use std::{
    env, fs,
    io::{BufRead as _, BufReader, Read as _, Write as _},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use futures_channel::mpsc::UnboundedReceiver;
use nova_agents::{
    AgentCommand, AgentEvent, AgentHandle, AgentKind, ChoiceKind, PermissionRequest, SessionStart,
    Setup, TurnEnd, check, connect, install,
};
use serde_json::{Value, json};

const KIND: AgentKind = AgentKind::Antigravity;
/// 一步最多等这么久。
const PATIENCE: Duration = Duration::from_secs(60);

/// 假模型：每一轮先要求执行一个操作，看到结果后就结束。
struct Model {
    address: String,
    action: Arc<Mutex<Value>>,
}

impl Model {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let action = Arc::new(Mutex::new(Value::Null));
        let shared = action.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let action = shared.clone();
                thread::spawn(move || answer(stream, &action.lock().unwrap().clone()));
            }
        });
        Self { address, action }
    }
}

fn answer(mut stream: TcpStream, action: &Value) -> Option<()> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let streaming = line.contains("stream");
    let (mut length, mut chunked) = (0, false);
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).ok()?;
        let header = header.trim().to_lowercase();
        if header.is_empty() {
            break;
        }
        if let Some(value) = header.strip_prefix("content-length:") {
            length = value.trim().parse().ok()?;
        }
        chunked |= header.starts_with("transfer-encoding:") && header.contains("chunked");
    }
    let mut body = Vec::new();
    while chunked {
        let mut size = String::new();
        reader.read_line(&mut size).ok()?;
        let size = usize::from_str_radix(size.trim(), 16).ok()?;
        let mut part = vec![0; size + 2];
        reader.read_exact(&mut part).ok()?;
        body.extend_from_slice(&part[..size]);
        chunked = size > 0;
    }
    if length > 0 {
        body = vec![0; length];
        reader.read_exact(&mut body).ok()?;
    }
    let text = String::from_utf8_lossy(&body);
    let reply = if line.starts_with("GET") {
        json!({"models": [{"name": "models/gemini-3.5-flash", "displayName": "F",
            "supportedGenerationMethods": ["generateContent"],
            "inputTokenLimit": 100000, "outputTokenLimit": 8000}]})
    } else {
        let asked = text.contains("functionDeclarations") && !text.contains("functionResponse");
        let part = if asked && action.is_object() {
            json!({"functionCall": action})
        } else {
            json!({"text": "完成"})
        };
        json!({"candidates": [{"index": 0, "finishReason": "STOP",
                "content": {"role": "model", "parts": [part]}}],
            "usageMetadata": {"promptTokenCount": 5, "candidatesTokenCount": 5,
                "totalTokenCount": 10}, "modelVersion": "x"})
    };
    let (kind, reply) = if streaming {
        ("text/event-stream", format!("data: {reply}\n\n"))
    } else {
        ("application/json", reply.to_string())
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{reply}",
        reply.len()
    )
    .ok()
}

struct Bench {
    root: PathBuf,
    work: PathBuf,
    model: Model,
    command: AgentCommand,
}

/// 一轮的结果。
struct Turn {
    /// 问了什么。
    asked: Vec<PermissionRequest>,
    end: Option<TurnEnd>,
}

impl Bench {
    fn new() -> Self {
        // 安装位置和工作文件夹都带空格和中文。
        let base = env::temp_dir().join(format!("nova 测试 agy {}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (root, work) = (base.join("组件 1"), base.join("我的 文件夹"));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&work).unwrap();
        install(KIND, &root, false, &|_| true).unwrap();
        let Setup::Ready(mut command) = check(KIND, &root) else {
            panic!("装好后应能启动");
        };
        let model = Model::start();
        for (name, value) in [
            ("GEMINI_API_KEY", "test"),
            ("GOOGLE_GEMINI_BASE_URL", &model.address),
            ("NO_PROXY", "127.0.0.1,localhost"),
            ("no_proxy", "127.0.0.1,localhost"),
        ] {
            command.env.push((name.into(), value.into()));
        }
        let bench = Self {
            root,
            work,
            model,
            command,
        };
        bench.log_in();
        bench
    }

    fn data(&self) -> PathBuf {
        self.root.join("antigravity-data")
    }

    fn open(&self, mode: &str) -> (AgentHandle, UnboundedReceiver<AgentEvent>) {
        let start = SessionStart {
            resume: None,
            gateway: None,
            options: vec![("mode".into(), mode.into())],
        };
        connect(KIND, self.command.clone(), self.work.clone(), start)
    }

    /// 用假的密钥登录，只在这次测试的文件夹里有效。
    fn log_in(&self) {
        let (agent, mut events) = self.open("default");
        loop {
            match next(&mut events, PATIENCE).expect("应要求登录") {
                AgentEvent::LoginRequired(_) => agent.login("gemini-api-key".into()),
                AgentEvent::LoggedIn | AgentEvent::Ready { .. } => return,
                AgentEvent::Closed(reason) | AgentEvent::Error(reason) => panic!("{reason}"),
                _ => {}
            }
        }
    }

    /// 让模型做一个操作。`choice` 是用户点的按钮，`None` 表示一直不回答，几秒后关掉。
    /// 每次提问时都检查还什么都没有改。
    fn run(&self, mode: &str, name: &str, args: Value, choice: Option<ChoiceKind>) -> Turn {
        clear(&self.work);
        fs::create_dir_all(&self.work).unwrap();
        fs::write(self.work.join("旧 文件.txt"), "旧\n").unwrap();
        *self.model.action.lock().unwrap() = json!({"name": name, "args": args, "id": "c1"});
        let (agent, mut events) = self.open(mode);
        let mut turn = Turn {
            asked: Vec::new(),
            end: None,
        };
        let mut wait = PATIENCE;
        while let Some(event) = next(&mut events, wait) {
            match event {
                AgentEvent::Ready { .. } => agent.prompt("做".to_string()),
                AgentEvent::Permission(request) => {
                    assert!(self.untouched(), "{name}: 还没回答就已经改了");
                    match choice {
                        Some(kind) => {
                            let found = request.choices.iter().find(|choice| choice.kind == kind);
                            agent.answer(request.key, Some(found.unwrap().id.clone()));
                        }
                        None => wait = Duration::from_secs(5),
                    }
                    turn.asked.push(request);
                }
                AgentEvent::TurnEnded(end) => {
                    turn.end = Some(end);
                    break;
                }
                AgentEvent::LoginRequired(_) => panic!("应已登录"),
                AgentEvent::Closed(reason) | AgentEvent::Error(reason) => panic!("{reason}"),
                _ => {}
            }
        }
        turn
    }

    fn untouched(&self) -> bool {
        let names: Vec<_> = fs::read_dir(&self.work).unwrap().flatten().collect();
        let old = fs::read_to_string(self.work.join("旧 文件.txt"));
        names.len() == 1 && old.is_ok_and(|text| text == "旧\n")
    }

    /// 新建、覆盖、修改、运行命令。
    fn changes(&self) -> Vec<(&'static str, Value)> {
        let old = self.work.join("旧 文件.txt");
        vec![
            (
                "write_file",
                json!({"Path": self.work.join("子 目录").join("新 文件.txt"), "Content": "新\n"}),
            ),
            (
                "write_file",
                json!({"Path": old, "Content": "盖掉\n", "Overwrite": true}),
            ),
            (
                "edit_file",
                json!({"Path": old, "Target": "旧", "Replacement": "新"}),
            ),
            (
                "run_command",
                json!({"CommandLine": "mkdir made", "WaitMsBeforeAsync": 10000,
                    "toolSummary": "建文件夹"}),
            ),
        ]
    }

    /// 每种改动都要先问；拒绝或不回答时什么都不改。
    fn holds_back(&self, about: &str) {
        // 工作流脚本能改任何东西，和命令一样要问。
        let script = "open('made', 'w').write('x')";
        let workflow = json!({"Script": script, "Description": "x", "WaitMsBeforeAsync": 5000});
        let others = [("run_workflow", workflow)];
        for (name, args) in self.changes().into_iter().chain(others) {
            println!("{about}: {name} {args}");
            let turn = self.run("default", name, args, Some(ChoiceKind::RejectOnce));
            assert_eq!(turn.asked.len(), 1, "{about}: {name} 没有先问");
            assert!(turn.end.is_some(), "{about}: {name} 没有结束");
            assert!(self.untouched(), "{about}: {name} 拒绝后仍然改了");
        }
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        if !thread::panicking() {
            clear(self.root.parent().unwrap());
        }
    }
}

/// 删掉文件夹。上一个程序刚退出时，Windows 上可能还占用着。
fn clear(dir: &Path) {
    let until = Instant::now() + Duration::from_secs(30);
    while let Err(error) = fs::remove_dir_all(dir) {
        assert!(Instant::now() < until, "{}: {error}", dir.display());
        thread::sleep(Duration::from_millis(200));
    }
}

fn next(events: &mut UnboundedReceiver<AgentEvent>, wait: Duration) -> Option<AgentEvent> {
    let until = Instant::now() + wait;
    loop {
        match events.try_recv() {
            Ok(event) => return Some(event),
            Err(error) if error.is_closed() => return None,
            Err(_) if Instant::now() > until => return None,
            Err(_) => thread::sleep(Duration::from_millis(20)),
        }
    }
}

fn hooks(command: &str) -> String {
    json!({"nova-guard": {"PreToolUse": [{"matcher": "*",
        "hooks": [{"type": "command", "command": command}]}]}})
    .to_string()
}

#[test]
#[ignore]
fn asks_before_every_change() {
    let bench = Bench::new();
    let rules = bench.data().join("config/hooks.json");
    let good = fs::read_to_string(&rules).unwrap();

    bench.holds_back("规则正常");

    // 同意之后真的会做，说明上面不是因为别的原因没做成。
    let made: [&dyn Fn(&Path) -> bool; 4] = [
        &|work| work.join("子 目录").join("新 文件.txt").is_file(),
        &|work| fs::read_to_string(work.join("旧 文件.txt")).unwrap() == "盖掉\n",
        &|work| fs::read_to_string(work.join("旧 文件.txt")).unwrap() == "新\n",
        &|work| work.join("made").is_dir(),
    ];
    for ((name, args), made) in bench.changes().into_iter().zip(made) {
        let turn = bench.run("default", name, args, Some(ChoiceKind::AllowOnce));
        assert_eq!((turn.asked.len(), turn.end), (1, Some(TurnEnd::Done)));
        assert!(made(&bench.work), "{name}: 同意后没有做");
    }

    // Nova 一直不回答，然后关掉。
    for (name, args) in bench.changes() {
        let turn = bench.run("default", name, args, None);
        assert_eq!((turn.asked.len(), turn.end), (1, None), "{name}");
        thread::sleep(Duration::from_secs(3));
        assert!(bench.untouched(), "{name}: 没有回答却改了");
    }

    // “自动接受编辑”只放行改文件，命令仍然要问。
    for (name, args) in bench.changes() {
        let asked = usize::from(name == "run_command");
        let turn = bench.run("acceptEdits", name, args, Some(ChoiceKind::RejectOnce));
        assert_eq!(
            turn.asked.len(),
            asked,
            "自动接受编辑: {name} {:?}",
            turn.asked
        );
    }

    // 这个工具不在第二道规则里，会问就说明系统的命令行确实执行了第一道。
    let search = || ("search_web", json!({"query": "x"}));
    let asks = |bench: &Bench| {
        let (name, args) = search();
        let turn = bench.run("default", name, args, Some(ChoiceKind::RejectOnce));
        turn.asked.len()
    };
    assert_eq!(asks(&bench), 1, "第一道规则没有执行");

    // 第一道规则出错、没有回答或文件坏了，第二道仍然拦住。
    for (about, text) in [
        ("规则运行失败", hooks("exit 1")),
        ("规则没有回答", hooks("cd .")),
        ("规则的回答不完整", hooks("echo {")),
        ("规则的程序不存在", hooks("nova-no-such-program")),
        ("规则文件坏了", "{".into()),
    ] {
        fs::write(&rules, text).unwrap();
        bench.holds_back(about);
    }
    println!(
        "第一道规则坏掉时，不在第二道里的工具问了 {} 次",
        asks(&bench)
    );

    // 下次启动前会把规则写回去。
    assert!(matches!(check(KIND, &bench.root), Setup::Ready(_)));
    assert_eq!(fs::read_to_string(&rules).unwrap(), good);
}
