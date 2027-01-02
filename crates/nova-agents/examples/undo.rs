//! 用真的 Claude Code 或 Codex 改文件，再检查撤回和恢复。会真的调用模型。
//!
//! `cargo run -p nova-agents --example undo -- <claude|codex> <适配器文件夹> <服务地址> <模型> [0|1|2]`
//! 最后的数字只跑那一项：0 各种改法，1 用户接着改，2 中途停止。

use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use futures_channel::mpsc::UnboundedReceiver;
use futures_util::StreamExt as _;
use nova_agents::{
    AgentEvent, AgentHandle, AgentKind, ChoiceKind, Gateway, History, SessionStart, Setup,
    Snapshot, TurnEnd, check, connect, install,
};

type Files = BTreeMap<String, String>;

struct Session {
    agent: AgentHandle,
    events: UnboundedReceiver<AgentEvent>,
    history: History,
    work: PathBuf,
}

fn files(root: &Path) -> Files {
    fn add(root: &Path, dir: &Path, files: &mut Files) {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                add(root, &path, files);
            } else {
                let name = path.strip_prefix(root).unwrap().to_string_lossy();
                files.insert(name.into_owned(), fs::read_to_string(&path).unwrap());
            }
        }
    }
    let mut found = Files::new();
    add(root, root, &mut found);
    found
}

impl Session {
    /// 跑一轮，什么都批准。`stop` 返回真时点停止。
    fn round(&mut self, key: usize, text: &str, stop: impl Fn(&Path) -> bool) -> TurnEnd {
        println!("\n== 第 {key} 轮：{text}");
        self.history.begin(key).unwrap();
        self.agent.prompt(text.to_string());
        let (started, mut stopped) = (Instant::now(), false);
        let end = loop {
            assert!(started.elapsed() < Duration::from_secs(240), "超时");
            if !stopped && stop(&self.work) {
                stopped = true;
                println!("   点停止");
                self.agent.cancel();
            }
            let event = match self.events.try_recv() {
                Ok(event) => event,
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
            };
            match event {
                AgentEvent::Permission(request) => {
                    let allow = request
                        .choices
                        .iter()
                        .find(|c| c.kind == ChoiceKind::AllowOnce);
                    let allow = allow.map(|choice| choice.id.clone());
                    self.agent.answer(request.key, allow);
                }
                AgentEvent::Tool(tool) => {
                    if let (Some(title), Some(kind)) = (tool.title, tool.kind) {
                        println!("   {kind:?} {}", title.lines().next().unwrap_or_default());
                    }
                }
                AgentEvent::Error(error) => println!("   出错：{error}"),
                AgentEvent::Closed(reason) => panic!("断开：{reason}"),
                AgentEvent::TurnEnded(end) => break end,
                _ => {}
            }
        };
        self.history.finish().unwrap();
        let turns = self.history.turns();
        println!("   {end:?}，改了 {:?}", turns.last().unwrap().files);
        end
    }

    /// 撤回后和 `before` 一样，恢复后和撤回前一样。
    fn undo_and_redo(&self, key: usize, before: &Files) {
        let after = files(&self.work);
        assert_ne!(&after, before, "它应该改了文件");
        let undone = self.history.undo(key, false).unwrap();
        println!("   撤回 {:?}", undone.result);
        assert_eq!(&files(&self.work), before, "撤回后应该和动手之前一样");
        self.history.redo(undone.id).unwrap();
        assert_eq!(files(&self.work), after, "恢复后应该和撤回之前一样");
        self.history.undo(key, false).unwrap();
        assert_eq!(&files(&self.work), before);
    }
}

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    let [kind, adapters, url, model, only @ ..] = args.as_slice() else {
        panic!("参数不对，见文件开头");
    };
    let (kind, adapters) = (AgentKind::from_key(kind).unwrap(), Path::new(adapters));
    let command = loop {
        match check(kind, adapters) {
            Setup::Ready(command) => break command,
            Setup::NeedsInstall { .. } => install(kind, adapters, false, &|_| true).unwrap(),
            _ => panic!("没有准备好"),
        }
    };
    let root = env::temp_dir().join(format!("nova-undo-{}-{}", kind.key(), std::process::id()));
    let work = root.join("work");
    fs::create_dir_all(&work).unwrap();
    for (name, text) in [
        ("周报.md", "# 周报\n\n- 整理资料\n\n下周：\n- 改稿\n"),
        ("old-name.txt", "改名用\n"),
        ("delete-me.txt", "删除用\n"),
        ("numbers.csv", "a,1\nb,2\n"),
        (".gitignore", ".env\n"),
        (".env", "TOKEN=假的\n"),
    ] {
        fs::write(work.join(name), text).unwrap();
    }
    let start = SessionStart {
        resume: None,
        options: vec![("model".into(), model.clone())],
        gateway: Some(Gateway {
            url: url.clone(),
            key: env::var("NOVA_TEST_KEY").unwrap_or_else(|_| "placeholder".into()),
        }),
    };
    let (agent, events) = connect(kind, command, work.clone(), start);
    let snapshot = Snapshot::new(root.join("store"), work.clone());
    let mut session = Session {
        agent,
        events,
        history: History::open(snapshot, None),
        work: work.clone(),
    };
    loop {
        match futures_executor::block_on(session.events.next()) {
            Some(AgentEvent::Ready { .. }) => break,
            Some(AgentEvent::LoginRequired(_)) => panic!("要登录"),
            Some(AgentEvent::Closed(reason)) => panic!("连不上：{reason}"),
            Some(_) => {}
            None => panic!("连不上"),
        }
    }

    let wanted = |number: &str| only.is_empty() || only.iter().any(|only| only == number);
    if wanted("0") {
        let before = files(&work);
        session.round(
        0,
        "只做这几件事，不要多做：1. 用编辑工具在 周报.md 的“整理资料”下面加一行“- 核对数据”。\
         2. 用命令把 old-name.txt 改名为 new-name.txt。3. 用命令删除 delete-me.txt 和 .env。\
         4. 用命令（sed 或 python）把 numbers.csv 里的 b,2 改成 b,20。5. 新建 notes/a.txt，内容是 hi。",
        |_| false,
    );
        session.undo_and_redo(0, &before);
    }
    if wanted("1") {
        // 撤回之后告诉它，再接着做，用户中间改自己的部分。
        session.round(
        1,
        "（我撤回了你刚才的改动，请以文件现在的内容为准）只在 周报.md 的“整理资料”下面加一行“- 核对数据”。",
        |_| false,
    );
        let text = fs::read_to_string(work.join("周报.md")).unwrap();
        assert!(text.contains("核对数据"), "{text}");
        fs::write(
            work.join("周报.md"),
            text.replace("- 改稿", "- 改稿，我加的"),
        )
        .unwrap();
        session.history.undo(1, false).unwrap();
        let text = fs::read_to_string(work.join("周报.md")).unwrap();
        assert!(
            !text.contains("核对数据") && text.contains("我加的"),
            "{text}"
        );
    }
    if wanted("2") {
        let before = files(&work);
        let end = session.round(
        2,
        "运行这一条命令，不要改写，也不要放到后台：\
         for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do echo $i > part$i.txt; sleep 1; done",
        |work| work.join("part3.txt").exists(),
    );
        println!("   停止后的结果 {end:?}");
        let now = files(&work);
        std::thread::sleep(Duration::from_secs(5));
        println!("   停止后又多了 {} 个文件", files(&work).len() - now.len());
        session.undo_and_redo(2, &before);
    }
    println!("\n全部通过");
    let _ = fs::remove_dir_all(&root);
}
