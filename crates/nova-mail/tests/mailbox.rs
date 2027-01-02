//! 用本机的假邮箱走一遍：登录、列出、读信、回信。

use std::{
    io::{BufRead as _, BufReader, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
};

use nova_mail::{Account, Draft, Filter, check, list, read, send};
use nova_providers::runtime;

/// 收到的每一行。
type Log = Arc<Mutex<Vec<String>>>;

fn serve(talk: fn(&mut BufReader<TcpStream>, &mut TcpStream, &Log)) -> (u16, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = Log::default();
    let seen = log.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut input = BufReader::new(stream.try_clone().unwrap());
            talk(&mut input, &mut stream, &seen);
        }
    });
    (port, log)
}

fn next(input: &mut BufReader<TcpStream>, log: &Log) -> Option<String> {
    let mut line = String::new();
    let count = input.read_line(&mut line).ok()?;
    let line = line.trim_end().to_string();
    log.lock().unwrap().push(line.clone());
    (count > 0).then_some(line)
}

/// 两封信：一封中文来信，一封群发广告。
fn letters() -> [(u32, &'static str, String); 2] {
    let body = "你好：\r\n明天下午三点开会，请带上报价。\r\n";
    [
        (
            7,
            "",
            format!(
                "From: =?UTF-8?B?5p2O6Zu3?= <li@example.com>\r\nReply-To: other@example.net\r\n\
                 To: me@example.com\r\nSubject: =?UTF-8?B?5Lya6K6u?=\r\n\
                 Date: Fri, 01 Jan 2027 08:00:00 +0000\r\nMessage-ID: <a1@example.com>\r\n\
                 References: <a0@example.com>\r\nContent-Type: text/plain; charset=utf-8\r\n\
                 Content-Transfer-Encoding: 8bit\r\n\r\n{body}"
            ),
        ),
        (
            9,
            "\\Seen",
            "From: shop@example.com\r\nSubject: Sale\r\nList-Unsubscribe: <https://x.invalid>\r\n\r\nBuy"
                .into(),
        ),
    ]
}

fn imap(input: &mut BufReader<TcpStream>, out: &mut TcpStream, log: &Log) {
    write!(out, "* OK ready\r\n").unwrap();
    while let Some(line) = next(input, log) {
        let (tag, command) = line.split_once(' ').unwrap_or((&line, ""));
        let (mut answer, mut status) = (String::new(), "OK done");
        if command.starts_with("LOGIN") {
            if !command.contains("\"good\"") {
                status = "NO wrong";
            }
        } else if command.starts_with("CAPABILITY") {
            answer = "* CAPABILITY IMAP4rev1 ID\r\n".into();
        } else if command.starts_with("EXAMINE") {
            answer = "* 2 EXISTS\r\n* 0 RECENT\r\n* FLAGS (\\Seen)\r\n".into();
        } else if command.starts_with("UID SEARCH") {
            answer = "* SEARCH 7 9\r\n".into();
        } else if command.starts_with("UID FETCH") {
            let (ids, query) = command["UID FETCH ".len()..].split_once(' ').unwrap();
            for (index, (id, flags, raw)) in letters().into_iter().enumerate() {
                if !ids.split(',').any(|one| one == id.to_string()) {
                    continue;
                }
                let (name, part) = match query.contains("HEADER") {
                    true => (
                        "BODY[HEADER]",
                        raw.split_once("\r\n\r\n").unwrap().0.to_string() + "\r\n\r\n",
                    ),
                    false => ("BODY[]<0>", raw),
                };
                answer += &format!(
                    "* {} FETCH (UID {id} FLAGS ({flags}) {name} {{{}}}\r\n{part})\r\n",
                    index + 1,
                    part.len()
                );
            }
        }
        write!(out, "{answer}{tag} {status}\r\n").unwrap();
    }
}

fn smtp(input: &mut BufReader<TcpStream>, out: &mut TcpStream, log: &Log) {
    write!(out, "220 ready\r\n").unwrap();
    let mut data = false;
    while let Some(line) = next(input, log) {
        let answer = match line.as_str() {
            "." => {
                data = false;
                "250 queued"
            }
            _ if data => continue,
            "DATA" => {
                data = true;
                "354 go"
            }
            "QUIT" => "221 bye",
            line if line.starts_with("EHLO") => "250-fake\r\n250 AUTH PLAIN LOGIN",
            line if line.starts_with("AUTH") => "235 ok",
            _ => "250 ok",
        };
        write!(out, "{answer}\r\n").unwrap();
    }
}

fn account(imap_port: u16, smtp_port: u16) -> Account {
    Account {
        address: "me@example.com".into(),
        imap_host: "127.0.0.1".into(),
        imap_port,
        smtp_host: "127.0.0.1".into(),
        smtp_port,
        plain: true,
    }
}

#[test]
fn reads_mail_without_touching_it() {
    let (port, log) = serve(imap);
    let account = account(port, 0);
    runtime().block_on(async {
        let error = check(&account, "bad").await.unwrap_err();
        assert!(error.contains("授权码"), "{error}");
        check(&account, "good").await.unwrap();

        let all = Filter {
            days: 7,
            limit: 20,
            ..Filter::default()
        };
        let found = list(&account, "good", &all).await.unwrap();
        let seen: Vec<_> = found
            .iter()
            .map(|one| (one.id, one.from.as_str(), one.unread, one.bulk))
            .collect();
        assert_eq!(
            seen,
            [
                (9, "shop@example.com", false, true),
                (7, "李雷 <li@example.com>", true, false)
            ]
        );
        // 中文关键词由程序自己找。
        let words = Filter {
            words: "会议 李雷".into(),
            unread: true,
            ..all
        };
        let found = list(&account, "good", &words).await.unwrap();
        assert_eq!(found.len(), 1);

        let letter = read(&account, "good", 7).await.unwrap();
        assert!(letter.text.contains("明天下午三点开会"));
        assert_eq!(letter.reply_to, "other@example.net");
        assert_eq!(letter.message_id, "a1@example.com");
        assert!(read(&account, "good", 8).await.is_err());
    });
    let log = log.lock().unwrap().join("\n");
    assert!(log.contains("ID (") && log.contains("UNSEEN"));
    // 会把信标成已读的命令一个都不能有。
    assert!(!log.contains("SELECT") && !log.contains("STORE"));
    assert!(!log.replace("BODY.PEEK[", "").contains("BODY["));
}

#[test]
fn sends_a_reply_in_the_same_thread() {
    let (port, log) = serve(smtp);
    let mut draft = Draft {
        account: "me@example.com".into(),
        to: vec!["li@example.com".into()],
        subject: "回复：会议\r\nBcc: spy@example.com".into(),
        body: "好的\n.\n明天见".into(),
        in_reply_to: "a1@example.com".into(),
        references: vec!["a0@example.com".into()],
        ..Draft::default()
    };
    runtime().block_on(async {
        send(&account(0, port), "good", &draft).await.unwrap();
        draft.to.push("不是地址".into());
        assert_eq!(draft.bad_address(), Some("不是地址"));
        assert!(send(&account(0, port), "good", &draft).await.is_err());
    });
    let log = log.lock().unwrap();
    let to: Vec<_> = log.iter().filter(|line| line.starts_with("RCPT")).collect();
    assert_eq!(to, ["RCPT TO:<li@example.com>"]);
    assert!(
        log.iter()
            .any(|line| line == "In-Reply-To: <a1@example.com>")
    );
    assert!(
        log.iter()
            .any(|line| line == "References: <a0@example.com> <a1@example.com>")
    );
    // 标题里塞不进别的收件人。
    assert!(!log.iter().any(|line| line.starts_with("Bcc")));
}
