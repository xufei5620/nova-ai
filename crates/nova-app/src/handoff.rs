//! 换另一家接着做时带过去的说明。放进新会话的输入框，用户看过、改过再发。

use nova_core::tr;

/// 每条要求和最后的回复最多带多少字。
const MAX_CHARS: usize = 1500;
/// 最多带几条要求，第一条一定带上。
const MAX_REQUESTS: usize = 6;

/// `next` 是用户已经输入的内容，没有就留空等用户写。
pub fn text(requests: &[&str], reply: &str, files: &[String], next: &str) -> String {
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
    text + &format!("{}\n{next}", tr("接下来要做：", "Next:"))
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
    use super::text;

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
    }
}
