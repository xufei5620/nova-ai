//! 换另一家接着做时带过去的说明。放进新会话的输入框，用户看过、改过再发。

use nova_core::tr;

/// 每条要求和最后的回复最多带多少字。
const MAX_CHARS: usize = 1500;
/// 最多带几条要求，第一条一定带上。
const MAX_REQUESTS: usize = 6;

/// `next` 是用户已经输入的内容，没有就留空等用户写。
pub fn text(requests: &[&str], reply: &str, files: &[String], next: &str) -> String {
    recap(requests, reply, files) + &format!("{}\n{next}", tr("接下来要做：", "Next:"))
}

/// 会话的标题：接着做时用“接下来要做”的内容，没写就用最早的要求，平时是第一行。
pub fn title(text: &str) -> &str {
    fn first(text: &str) -> Option<&str> {
        text.lines().map(str::trim).find(|line| !line.is_empty())
    }
    let after = |zh: &str, en: &str| {
        let found = [zh, en].iter().find_map(|mark| text.split_once(*mark));
        found.and_then(|(_, rest)| first(rest))
    };
    let handed = ["之前的要求：\n", "Earlier requests:\n"];
    let next = handed
        .iter()
        .any(|mark| text.starts_with(mark))
        .then(|| {
            after("\n接下来要做：\n", "\nNext:\n")
                .or_else(|| after("之前的要求：\n", "Earlier requests:\n"))
        })
        .flatten();
    next.or_else(|| first(text)).unwrap_or_default()
}

/// 到现在为止做了什么。什么都还没做时是空的，否则以空行结尾。
pub fn recap(requests: &[&str], reply: &str, files: &[String]) -> String {
    let skipped = requests.len().saturating_sub(MAX_REQUESTS);
    let kept = requests.iter().enumerate();
    let asked = kept
        .filter(|(index, _)| *index == 0 || *index > skipped)
        .map(|(_, request)| shorten(request))
        .filter(|request| !request.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let sections = [
        (tr("之前的要求：", "Earlier requests:"), asked),
        (tr("最后的回复：", "Last reply:"), shorten(reply)),
        (tr("改过的文件：", "Changed files:"), files.join("\n")),
    ];
    let mut text = String::new();
    for (title, content) in sections {
        if !content.is_empty() {
            text.push_str(&format!("{title}\n{content}\n\n"));
        }
    }
    text
}

/// 侧边聊天的问题，附上主对话的近况。
pub fn aside(recap: &str, question: &str) -> String {
    if recap.is_empty() {
        return question.into();
    }
    let note = tr(
        "下面是我同时在进行的另一个对话的近况，只供你参考，不要接着做。",
        "For reference only, here is where another conversation of mine stands. Do not continue it.",
    );
    let ask = tr("我的问题：", "My question:");
    format!("{note}\n\n{recap}{ask}\n{question}")
}

fn shorten(text: &str) -> String {
    let text = text.trim();
    let mut short: String = text.chars().take(MAX_CHARS).collect();
    if short.len() < text.len() {
        short.push_str(tr("…（已截短）", "… (shortened)"));
    }
    short
}

#[cfg(test)]
mod tests {
    use super::{aside, text, title};

    #[test]
    fn keeps_the_first_and_latest_requests() {
        let all: Vec<_> = (0..10).map(|n| format!("要求{n}")).collect();
        let all: Vec<_> = all.iter().map(String::as_str).collect();
        let long = "长".repeat(2000);
        let result = text(&all, &long, &["a.txt".into()], "继续");
        assert!(result.contains("要求0\n要求5\n"));
        assert!(!result.contains("要求4") && result.contains("（已截短）"));
        assert!(result.ends_with("改过的文件：\na.txt\n\n接下来要做：\n继续"));
        assert_eq!(text(&[], " ", &[], ""), "接下来要做：\n");
        assert_eq!(title(&result), "继续");
        assert_eq!(title(&text(&["做网页"], "", &[], "")), "做网页");
        assert_eq!(title("\n你好\n再见"), "你好");
        assert_eq!(aside("", "为什么？"), "为什么？");
        assert!(aside("最后的回复：\n好\n\n", "为什么？").ends_with("好\n\n我的问题：\n为什么？"));
    }
}
