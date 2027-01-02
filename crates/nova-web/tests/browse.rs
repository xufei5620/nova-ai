//! 用本机的假网站走一遍：搜索、打开、跳转和出错。

use std::{
    io::{Read as _, Write as _},
    net::TcpListener,
    thread,
};

use nova_providers::runtime;
use nova_web::{Sites, Web};

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    let base = root.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut buffer = [0; 4096];
            let read = stream.read(&mut buffer).unwrap_or(0);
            let request = String::from_utf8_lossy(&buffer[..read]).into_owned();
            let path = request.split(' ').nth(1).unwrap_or_default();
            let (status, kind, body) = match path.split('?').next().unwrap() {
                "/news" => (
                    "200 OK",
                    "text/xml",
                    format!(
                        "<rss version='2.0'><channel><title>t</title>\
                         <item><title>头条</title><link>{base}/moved</link></item>\
                         <item><title>头条</title><link>{base}/copy</link></item>\
                         </channel></rss>"
                    ),
                ),
                "/moved" => ("302 Found\r\nLocation: /story", "text/html", String::new()),
                "/loop" => ("302 Found\r\nLocation: /loop", "text/html", String::new()),
                "/story" => (
                    "200 OK",
                    "text/html",
                    "<title>头条</title><p>全文在这里</p>".into(),
                ),
                _ => ("404 Not Found", "text/html", String::new()),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    root
}

#[test]
fn searches_then_opens() {
    let root = serve();
    let sites = Sites {
        // 一个搜索网站坏了，用另一个的结果。
        news: vec![
            format!("{root}/gone?q={{q}}"),
            format!("{root}/news?q={{q}}"),
        ],
        pages: vec![format!("{root}/gone")],
        local: true,
    };
    let web = Web::new(sites, format!("看 {root}/loop 和 {root}/missing"));
    runtime().block_on(async {
        // 没搜到之前不能自己猜。
        assert!(
            web.open(&format!("{root}/story"), 1, &[])
                .await
                .starts_with("Error")
        );
        let found = web.search_news("头条", 7).await;
        assert_eq!(found, format!("- 头条\n  {root}/moved"));
        let story = web.open(&format!("{root}/moved"), 1, &[]).await;
        assert!(
            story.contains(&format!("{root}/story")) && story.contains("全文在这里"),
            "{story}"
        );
        for (path, reason) in [("loop", "redirecting"), ("missing", "does not exist")] {
            let answer = web.open(&format!("{root}/{path}"), 1, &[]).await;
            assert!(answer.contains(reason), "{answer}");
        }
        assert!(
            web.search_pages("头条")
                .await
                .contains("not possible right now")
        );
    });
}

/// 跳转到用户自己的设备时停下来。
#[test]
fn does_not_leave_the_public_internet() {
    let web = Web::new(
        Sites::default(),
        "http://192.168.1.1/ http://localhost/".into(),
    );
    runtime().block_on(async {
        for url in [
            "http://192.168.1.1/",
            "http://localhost/",
            "file:///etc/passwd",
        ] {
            let answer = web.open(url, 1, &[]).await;
            assert!(answer.contains("only public websites"), "{answer}");
        }
    });
}
