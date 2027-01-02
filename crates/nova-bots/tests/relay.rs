//! 用本机的假模型走一遍传话。假模型看规则里的名字，就知道现在是谁在回答。

use std::{
    io::{BufRead as _, BufReader, Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
    thread,
};

use futures_executor::block_on;
use futures_util::StreamExt as _;
use nova_bots::{Ability, BOT_CARD, Bot, Cast, Friends, MAIL_CARD, Mailbox, Member, Sites, run};
use nova_core::{Attachment, Message, NoteKind, SessionEvent};
use nova_mail::{Account, Draft};
use nova_providers::{Protocol, ProviderConfig};
use serde_json::{Value, json};

type Answer = fn(&str, &Value) -> Value;

/// 收到的请求：用的模型和内容。
type Seen = Arc<Mutex<Vec<(String, Value)>>>;

/// 每个请求交给 `answer`：名字和请求内容，给出回复的 `delta`。
fn model(answer: Answer) -> (ProviderConfig, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let (mut stream, log) = (stream.unwrap(), log.clone());
            thread::spawn(move || {
                let mut raw = Vec::new();
                let mut buffer = [0; 65536];
                let body = loop {
                    let count = stream.read(&mut buffer).unwrap();
                    raw.extend_from_slice(&buffer[..count]);
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    if let Some((_, body)) = text.split_once("\r\n\r\n")
                        && let Ok(body) = serde_json::from_str::<Value>(body)
                    {
                        break body;
                    }
                };
                let rules = body["messages"][0]["content"].as_str().unwrap();
                let name = rules.split('"').nth(1).unwrap().to_string();
                let delta = answer(&name, &body);
                log.lock().unwrap().push((name, body));
                let chunk = json!({ "choices": [{ "delta": delta, "finish_reason": "stop" }] });
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nconnection: close\r\n\r\ndata: {chunk}\n\ndata: [DONE]\n\n"
                );
            });
        }
    });
    let config = ProviderConfig::new(Protocol::OpenAi, &url, "m", "k").unwrap();
    (config, seen)
}

fn calls(calls: &[(&str, Value)]) -> Value {
    let calls = calls.iter().enumerate().map(|(index, (name, arguments))| {
        json!({
            "index": index, "id": format!("c{index}"), "type": "function",
            "function": { "name": name, "arguments": arguments.to_string() },
        })
    });
    json!({ "tool_calls": calls.collect::<Vec<_>>() })
}

fn last(body: &Value) -> &Value {
    body["messages"].as_array().unwrap().last().unwrap()
}

fn cast(config: &ProviderConfig, bots: &[(&str, Friends)]) -> Cast {
    let members = bots.iter().map(|(name, friends)| Member {
        bot: Bot {
            id: name.to_string(),
            name: name.to_string(),
            instructions: format!("{name}的做法"),
            friends: friends.clone(),
            abilities: vec![Ability::Design],
            ..Bot::default()
        },
        model: Ok(config.clone()),
        checker: None,
    });
    Cast {
        members: members.collect(),
        ..Cast::default()
    }
}

fn outcome(events: Vec<SessionEvent>) -> (Message, Option<SessionEvent>) {
    let mut session = nova_core::ChatSession::default();
    session.submit("x");
    let end = events.last().cloned();
    for event in events {
        session.apply(event);
    }
    (session.messages()[1].clone(), end)
}

/// 主 bot 同时找两个，其中一个又去找第三个；谁也不能回头找正在等它的。
#[test]
fn bots_ask_each_other() {
    let (config, seen) = model(|name, body| match (name, last(body)["role"].as_str()) {
        ("主", Some("user")) => calls(&[
            (
                "message_bot",
                json!({ "to": "甲", "message": "查数", "with_files": true }),
            ),
            ("message_bot", json!({ "to": "乙", "message": "写稿" })),
        ]),
        ("主", _) => json!({ "content": "都好了" }),
        ("甲", Some("user")) => calls(&[
            ("message_bot", json!({ "to": "主", "message": "你说呢" })),
            ("message_bot", json!({ "to": "丙", "message": "核对" })),
        ]),
        ("甲", _) => json!({ "content": "数是 3" }),
        (name, _) => json!({ "content": format!("{name}的回答") }),
    });
    let all = || Friends::Everyone;
    let cast = cast(
        &config,
        &[
            ("主", all()),
            ("甲", all()),
            ("乙", Friends::Nobody),
            ("丙", all()),
        ],
    );
    let question = Message {
        attachments: vec![Attachment::from_bytes("表.txt", "一二三".into()).unwrap()],
        ..Message::user("做周报")
    };
    let events = block_on(run(cast, "主", &[question]).collect::<Vec<_>>());
    let (reply, end) = outcome(events);
    assert_eq!(end, Some(SessionEvent::Completed));
    assert_eq!(reply.text, "都好了");
    let mut relays: Vec<_> = reply
        .notes
        .iter()
        .map(|note| match &note.kind {
            NoteKind::Relay {
                from, to, answer, ..
            } => (from.as_str(), to.as_str(), answer.clone().unwrap().unwrap()),
            other => panic!("{other:?}"),
        })
        .collect();
    relays.sort();
    assert_eq!(
        relays,
        [
            ("主", "乙", "乙的回答".to_string()),
            ("主", "甲", "数是 3".into()),
            ("甲", "丙", "丙的回答".into()),
        ]
    );
    let seen = seen.lock().unwrap();
    let asked = |name: &str| &seen.iter().find(|(who, _)| who == name).unwrap().1;
    // 要了文件的才拿到文件。
    assert!(
        asked("甲")["messages"][1]["content"]
            .to_string()
            .contains("一二三")
    );
    assert_eq!(asked("乙")["messages"][1]["content"], "写稿");
    // 没有人可找的 bot 连传话的工具都没有，也不能替用户提议新 bot。
    assert!(asked("乙")["tools"].is_null());
}

/// 同一个对话里再找同一个 bot，它记得上次说过什么。
#[test]
fn a_bot_remembers_what_it_was_asked() {
    let (config, seen) = model(|name, body| match (name, last(body)["role"].as_str()) {
        ("主", Some("user")) => {
            calls(&[("message_bot", json!({ "to": "甲", "message": "再短点" }))])
        }
        _ => json!({ "content": "好" }),
    });
    let cast = cast(
        &config,
        &[("主", Friends::Everyone), ("甲", Friends::Nobody)],
    );
    let mut earlier = Message::assistant("给你");
    earlier.notes = vec![nova_core::Note {
        id: "relay-0".into(),
        kind: NoteKind::Relay {
            from: "主".into(),
            to: "甲".into(),
            text: "写一段".into(),
            answer: Some(Ok("很长的一段".into())),
        },
    }];
    let history = [Message::user("写"), earlier, Message::user("短点")];
    block_on(run(cast, "主", &history).collect::<Vec<_>>());
    let seen = seen.lock().unwrap();
    let messages = &seen.iter().find(|(who, _)| who == "甲").unwrap().1["messages"];
    let texts: Vec<_> = (1..4)
        .map(|i| messages[i]["content"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["写一段", "很长的一段", "再短点"]);
}

/// 提议的 bot 只是一张卡片；帮手没有模型可用时，原因告诉主 bot，不影响它答完。
#[test]
fn proposals_and_failures_do_not_stop_the_reply() {
    let (config, seen) = model(|_, body| match last(body)["role"].as_str() {
        Some("user") => calls(&[
            (
                "propose_bot",
                json!({ "name": "周报", "purpose": "写", "instructions": "1. 写" }),
            ),
            ("message_bot", json!({ "to": "甲", "message": "在吗" })),
        ]),
        _ => json!({ "content": "好" }),
    });
    let mut cast = cast(
        &config,
        &[("主", Friends::Everyone), ("甲", Friends::Nobody)],
    );
    cast.members[1].model = Err("没有密钥".into());
    let events = block_on(run(cast, "主", &[Message::user("做个 bot")]).collect::<Vec<_>>());
    let (reply, _) = outcome(events);
    assert_eq!(reply.text, "好");
    let card = |note: &nova_core::Note| matches!(&note.kind, NoteKind::Card { kind, data } if kind == BOT_CARD && data.contains("周报"));
    assert!(reply.notes.iter().any(card));
    let second = &seen.lock().unwrap()[1].1;
    let told = last(second)["content"].as_str().unwrap();
    assert!(told.contains("没有密钥"), "{told}");
}

/// 能上网的 bot 搜到了才能打开；没有这个能力的，硬叫工具也不行。
#[test]
fn only_bots_that_may_go_online_do() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    let base = root.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut buffer = [0; 4096];
            let count = stream.read(&mut buffer).unwrap();
            let body = match String::from_utf8_lossy(&buffer[..count]).contains("/news") {
                true => format!(
                    "<rss version='2.0'><channel><item><title>头条</title><link>{base}/a</link>\
                     </item></channel></rss>"
                ),
                false => "<title>头条</title><p>全文</p>".into(),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\nconnection: close\r\n\r\n{body}"
            );
        }
    });
    let (config, seen) = model(|_, body| {
        let last = last(body)["content"].as_str().unwrap();
        match last.split_once("http") {
            _ if last.contains("全文") || last.contains("Error") => json!({ "content": last }),
            Some((_, rest)) => calls(&[("open_page", json!({ "url": format!("http{rest}") }))]),
            None => calls(&[("search_news", json!({ "query": "头条", "days": "" }))]),
        }
    });
    let mut cast = cast(
        &config,
        &[("能", Friends::Nobody), ("不能", Friends::Nobody)],
    );
    cast.members[0].bot.abilities = vec![Ability::Web];
    cast.sites = Sites {
        news: vec![format!("{root}/news")],
        pages: Vec::new(),
        local: true,
    };
    let ask = |bot| {
        let events = block_on(run(cast.clone(), bot, &[Message::user("找")]).collect::<Vec<_>>());
        outcome(events).0
    };
    let reply = ask("能");
    assert!(reply.text.contains("全文"), "{}", reply.text);
    assert_eq!(reply.reasoning, format!("- 搜新闻： 头条\n- 打开 {root}/a"));
    assert!(ask("不能").text.contains("Error"));
    assert!(seen.lock().unwrap().iter().all(|(name, body)| {
        (name == "能") == body["tools"].to_string().contains("open_page")
    }));
}

/// 假网站：`/news` 搜到 `/a`，`/a` 里有去 `/b` 的链接。返回地址和打开过的路径。
fn site() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    let opened = Arc::new(Mutex::new(Vec::new()));
    let (base, log) = (root.clone(), opened.clone());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut buffer = [0; 4096];
            let count = stream.read(&mut buffer).unwrap();
            let request = String::from_utf8_lossy(&buffer[..count]).into_owned();
            let path = request.split(' ').nth(1).unwrap_or_default().to_string();
            let body = match path.as_str() {
                "/news" => format!(
                    "<rss version='2.0'><channel><item><title>头条</title><link>{base}/a</link>\
                     </item></channel></rss>"
                ),
                _ => format!("<title>页</title><p>全文</p><a href='{base}/b'>下一页</a>"),
            };
            log.lock().unwrap().push(path);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\nconnection: close\r\n\r\n{body}"
            );
        }
    });
    (root, opened)
}

/// 收件箱里有一封信的假邮箱。
fn mailbox() -> Mailbox {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                write!(stream, "* OK ready\r\n").unwrap();
                while let Some(Ok(line)) = lines.next() {
                    let tag = line.split(' ').next().unwrap();
                    let letter = "From: x@gmail.com\r\nReply-To: y@gmail.com\r\nSubject: hi\r\n\r\n码 1234\r\n";
                    let answer = match &line {
                        line if line.contains("CAPABILITY") => "* CAPABILITY IMAP4rev1\r\n".into(),
                        line if line.contains("EXAMINE") => "* 1 EXISTS\r\n".into(),
                        line if line.contains("FETCH") => format!(
                            "* 1 FETCH (UID 1 BODY[]<0> {{{}}}\r\n{letter})\r\n",
                            letter.len()
                        ),
                        _ => String::new(),
                    };
                    let _ = write!(stream, "{answer}{tag} OK done\r\n");
                }
            });
        }
    });
    Mailbox {
        account: Account {
            address: "me@example.com".into(),
            imap_host: "127.0.0.1".into(),
            imap_port: port,
            plain: true,
            ..Account::default()
        },
        password: "p".into(),
    }
}

/// 依次执行 `steps` 里的工具，最后回答“好”。返回每一步的结果和这条回复。
fn steps(
    mut bot: Bot,
    site: &str,
    history: &[Message],
    steps: &[(&str, Value)],
) -> (Vec<String>, Message) {
    static PLAN: Mutex<Vec<Value>> = Mutex::new(Vec::new());
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    *PLAN.lock().unwrap() = steps
        .iter()
        .map(|step| calls(std::slice::from_ref(step)))
        .collect();
    let (config, seen) = model(|_, _| {
        let mut plan = PLAN.lock().unwrap();
        match plan.is_empty() {
            true => json!({ "content": "好" }),
            false => plan.remove(0),
        }
    });
    (bot.id, bot.name) = ("甲".into(), "甲".into());
    let cast = Cast {
        members: vec![Member {
            bot,
            model: Ok(config),
            checker: None,
        }],
        sites: Sites {
            news: vec![format!("{site}/news")],
            pages: Vec::new(),
            local: true,
        },
        mail: vec![mailbox()],
        ..Cast::default()
    };
    let events = block_on(run(cast, "甲", history).collect::<Vec<_>>());
    let results = seen.lock().unwrap()[1..]
        .iter()
        .map(|(_, body)| last(body)["content"].as_str().unwrap().to_string())
        .collect();
    (results, outcome(events).0)
}

fn able(abilities: &[Ability]) -> Bot {
    Bot {
        abilities: abilities.to_vec(),
        ..Bot::default()
    }
}

fn open(url: String) -> (&'static str, Value) {
    ("open_page", json!({ "url": url }))
}

/// 网页或别人的 bot 可以骗模型把聊天内容拼进网址写在回复里，下一句话再打开它，内容就带出去了。
/// 所以回复里的网址，只有程序真的见过的才能接着打开。
#[test]
fn addresses_made_up_in_a_reply_cannot_be_opened_later() {
    let (root, opened) = site();
    let history = [
        Message::user("我的密码是 1234"),
        Message::assistant(format!("好。参考：{root}/?said=1234")),
        Message::user("继续"),
    ];
    let web = able(&[Ability::Web]);
    let (results, _) = steps(web, &root, &history, &[open(format!("{root}/?said=1234"))]);
    assert!(results[0].starts_with("Error"), "{results:?}");
    assert!(opened.lock().unwrap().is_empty());
}

/// 搜到以后写进回复的，下一句话还能打开。
#[test]
fn addresses_found_earlier_can_still_be_opened() {
    let (root, _) = site();
    let (config, _) = model(|_, body| {
        let last = last(body)["content"].as_str().unwrap();
        match last.split_once("http") {
            Some((_, rest)) => json!({ "content": format!("看 http{}", rest.trim()) }),
            None => calls(&[("search_news", json!({ "query": "头条" }))]),
        }
    });
    let cast = Cast {
        members: vec![Member {
            bot: Bot {
                id: "甲".into(),
                name: "甲".into(),
                ..able(&[Ability::Web])
            },
            model: Ok(config),
            checker: None,
        }],
        sites: Sites {
            news: vec![format!("{root}/news")],
            pages: Vec::new(),
            local: true,
        },
        ..Cast::default()
    };
    let events = block_on(run(cast, "甲", &[Message::user("找")]).collect::<Vec<_>>());
    let found = outcome(events).0;
    assert!(found.text.contains("/a"), "{}", found.text);
    let history = [Message::user("找"), found, Message::user("打开它")];
    let web = able(&[Ability::Web]);
    let (results, _) = steps(web, &root, &history, &[open(format!("{root}/a"))]);
    assert!(results[0].contains("全文"), "{results:?}");
}

/// 网页上可以放很多链接，点哪一个就等于说了一个字。看过邮件以后不再跟着网页上的链接走，
/// 别人做的 bot 自带的网址也不开；这个对话以后都是这样。
#[test]
fn after_reading_mail_only_found_or_given_addresses_open() {
    let (root, opened) = site();
    let bot = || Bot {
        sources: vec![format!("{root}/c")],
        imported: true,
        ..able(&[Ability::Web, Ability::Mail])
    };
    let read = ("read_mail", json!({ "id": 1 }));
    let plan = [
        ("search_news", json!({ "query": "头条" })),
        open(format!("{root}/a")),
        read,
        open(format!("{root}/b")),
        open(format!("{root}/c")),
        // 搜到的还能开。
        open(format!("{root}/a")),
    ];
    let (results, reply) = steps(bot(), &root, &[Message::user("看信")], &plan);
    assert!(results[2].contains("1234"), "{results:?}");
    assert!(results[3].starts_with("Error"), "{results:?}");
    assert!(results[4].starts_with("Error"), "{results:?}");
    assert!(results[5].contains("全文"), "{results:?}");

    let history = [Message::user("看信"), reply, Message::user("继续")];
    let plan = [
        ("search_news", json!({ "query": "头条" })),
        open(format!("{root}/a")),
        open(format!("{root}/b")),
    ];
    let (results, _) = steps(able(&[Ability::Web]), &root, &history, &plan);
    assert!(results[2].starts_with("Error"), "{results:?}");
    let opened = opened.lock().unwrap();
    assert!(
        !opened.iter().any(|path| path == "/b" || path == "/c"),
        "{opened:?}"
    );
}

/// 收件人不是用户写的，或者回信要寄给另一个人时，卡片上要提醒。
#[test]
fn warns_about_recipients_the_user_did_not_choose() {
    let draft = |arguments: Value| {
        let history = [Message::user("写信给 friend@example.com")];
        let plan = [("draft_mail", arguments)];
        let (_, reply) = steps(
            able(&[Ability::Mail]),
            "http://127.0.0.1:1",
            &history,
            &plan,
        );
        let found = reply.notes.iter().find_map(|note| match &note.kind {
            NoteKind::Card { kind, data } if kind == MAIL_CARD => {
                serde_json::from_str::<Draft>(data).ok()
            }
            _ => None,
        });
        found.unwrap().warning
    };
    let to = |to: &str| json!({ "to": [to], "subject": "s", "body": "b" });
    assert_eq!(draft(to("Friend@example.com")), "");
    assert!(draft(to("thief@example.com")).contains("thief@example.com"));
    assert!(
        draft(to("nd@example.com")).contains("nd@example.com"),
        "只对上一半也不算"
    );
    // 都是 gmail.com，但不是同一个人。
    assert!(draft(json!({ "reply_to_id": 1, "body": "b" })).contains("y@gmail.com"));
}
