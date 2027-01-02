//! 把模型的回答变成能完整显示的 Markdown。
//!
//! Markdown 允许夹带 HTML，渲染时会把不认识的标签丢掉：模型直接输出一个网页，
//! 界面上就什么都看不到。这里把网页代码放进代码块，其他标签按原样显示。
//!
//! Markdown 还会把单独的换行当成空格，诗和地址会挤成一段。这里让它们照原样换行。

use std::borrow::Cow;

/// 渲染器能正确显示的标签，保留它们的效果。
const RENDERED: [&str; 38] = [
    "a",
    "b",
    "blockquote",
    "br",
    "center",
    "code",
    "dd",
    "del",
    "details",
    "dl",
    "dt",
    "em",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "hr",
    "i",
    "img",
    "ins",
    "kbd",
    "li",
    "mark",
    "ol",
    "p",
    "s",
    "strong",
    "sub",
    "summary",
    "sup",
    "table",
    "tbody",
    "td",
    "th",
    "thead",
    "tr",
];

/// 出现在行首时，说明从这里开始是一段网页代码，直到对应的结束标签。
const CODE_BLOCKS: [&str; 27] = [
    "!doctype", "article", "aside", "body", "button", "canvas", "div", "footer", "form", "head",
    "header", "html", "iframe", "input", "link", "main", "meta", "nav", "script", "section",
    "select", "style", "svg", "template", "textarea", "title", "video",
];

/// 没有结束标签的标签。
const VOID: [&str; 3] = ["input", "link", "meta"];

/// 供 Markdown 渲染的文字。没有需要处理的地方时原样返回。
pub fn shown(text: &str) -> Cow<'_, str> {
    if !text.contains(['<', '\n']) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 64);
    let mut rest = text;
    // 正在代码块里时，是它的围栏。
    let mut fence: Option<(u8, usize)> = None;
    // 列表里的缩进属于列表项，不在列表里才可能是缩进代码块。
    let mut in_list = false;
    let mut after_blank = true;
    while !rest.is_empty() {
        let (line, next) = split_line(rest);
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if let Some((mark, len)) = fence {
            if closes_fence(trimmed, mark, len) {
                fence = None;
            }
            out.push_str(line);
            rest = next;
            continue;
        }
        if let Some(opened) = opens_fence(trimmed) {
            fence = Some(opened);
            after_blank = false;
            out.push_str(line);
            rest = next;
            continue;
        }
        if trimmed.is_empty() {
            after_blank = true;
            out.push_str(line);
            rest = next;
            continue;
        }
        if is_list_item(trimmed) {
            in_list = true;
        } else if indent == 0 {
            in_list = false;
        }
        if indent >= 4 && after_blank && !in_list {
            out.push_str(line);
            rest = next;
            continue;
        }
        if let Some(start) = code_start(line) {
            let (before, code) = rest.split_at(start);
            let (code, after) = code.split_at(code_end(code));
            push_prose(&mut out, before);
            push_code(&mut out, code);
            rest = after.strip_prefix('\n').unwrap_or(after);
            after_blank = true;
            continue;
        }
        // 行内代码可以跨行，按整段处理。
        let end = paragraph_end(rest);
        let (paragraph, after) = rest.split_at(end);
        push_prose(&mut out, paragraph);
        rest = after;
        after_blank = false;
    }
    Cow::Owned(out)
}

fn split_line(text: &str) -> (&str, &str) {
    text.split_at(text.find('\n').map_or(text.len(), |at| at + 1))
}

/// 第一行，以及后面接着的普通文字行。
fn paragraph_end(text: &str) -> usize {
    let mut end = split_line(text).0.len();
    while end < text.len() {
        let line = split_line(&text[end..]).0;
        let trimmed = line.trim_start();
        let new_block = trimmed.is_empty()
            || opens_fence(trimmed).is_some()
            || is_list_item(trimmed)
            || code_start(line).is_some();
        if new_block {
            break;
        }
        end += line.len();
    }
    end
}

fn opens_fence(line: &str) -> Option<(u8, usize)> {
    // 围栏也可能跟在列表符号或引用符号后面。
    let line = line.trim_start_matches(['>', ' ', '-', '*', '+']);
    let mark = *line.as_bytes().first()?;
    if !matches!(mark, b'`' | b'~') {
        return None;
    }
    let len = line.bytes().take_while(|b| *b == mark).count();
    // 反引号围栏的说明里不能再有反引号，否则是行内代码。
    (len >= 3 && !(mark == b'`' && line[len..].contains('`'))).then_some((mark, len))
}

fn closes_fence(line: &str, mark: u8, len: usize) -> bool {
    let line = line.trim_start_matches(['>', ' ']).trim_end();
    line.len() >= len && line.bytes().all(|b| b == mark)
}

fn is_list_item(line: &str) -> bool {
    let marker = line.trim_start_matches(|c: char| c.is_ascii_digit());
    let rest = if marker.len() == line.len() {
        line.strip_prefix(['-', '*', '+'])
    } else {
        marker.strip_prefix(['.', ')'])
    };
    rest.is_some_and(|rest| rest.starts_with([' ', '\t']))
}

/// 行首是 `<` 时，标签的名字（小写）和它是不是结束标签。
fn tag(text: &str) -> Option<(String, bool)> {
    let inner = text.strip_prefix('<')?;
    let (closing, inner) = match inner.strip_prefix('/') {
        Some(inner) => (true, inner),
        None => (false, inner),
    };
    if inner.starts_with("!--") || inner.starts_with('?') {
        return Some(("!--".into(), false));
    }
    let end = inner
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '!')))
        .unwrap_or(inner.len());
    let name = &inner[..end];
    // `<https://…>` 和 `<a@b.c>` 是链接，`a < b` 是比较，都不是标签。
    let is_tag = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '!')
        && (inner[end..].starts_with(['>', '/', ' ', '\t', '\n', '\r']) || inner[end..].is_empty());
    is_tag.then(|| (name.to_ascii_lowercase(), closing))
}

/// 网页代码在这一行里开始的位置。
fn code_start(line: &str) -> Option<usize> {
    let indent = line.len() - line.trim_start().len();
    if let Some((name, false)) = tag(&line[indent..]) {
        // `<div align="center">` 是 Markdown 里常见的排版写法。
        let layout = name == "div" && line[indent..].starts_with("<div align=");
        if CODE_BLOCKS.contains(&name.as_str()) && !layout {
            return Some(indent);
        }
    }
    // 有的模型在网页前面加一句话，不换行。
    ["<!doctype html", "<html"].iter().find_map(|start| {
        let at = line.to_ascii_lowercase().find(start)?;
        let quoted = line[..at].matches('`').count() % 2 == 1;
        let after = line[at..].split_once('>')?.1.trim();
        (!quoted && (after.is_empty() || after.starts_with('<'))).then_some(at)
    })
}

/// 从 `code` 开头的标签到它的结束标签，紧跟着的网页标签也算在内。还没写完时是全部。
fn code_end(code: &str) -> usize {
    let lower = code.to_ascii_lowercase();
    let mut end = 0;
    loop {
        let start = code.len() - code[end..].trim_start().len();
        let name = match tag(&lower[start..]) {
            Some((name, _)) if CODE_BLOCKS.contains(&name.as_str()) => name,
            _ => return end,
        };
        let close = if VOID.contains(&name.as_str()) {
            lower[start..].find('>').map(|at| start + at + 1)
        } else {
            let name = if name == "!doctype" { "html" } else { &name };
            element_end(&lower, start, name)
        };
        match close {
            Some(close) => end = close,
            None => return code.len(),
        }
    }
}

/// 从 `at` 起，第一个 `name` 元素结束的位置。
fn element_end(code: &str, mut at: usize, name: &str) -> Option<usize> {
    let mut depth = 0usize;
    while let Some(found) = code[at..].find('<') {
        at += found;
        match tag(&code[at..]) {
            Some((found, false)) if found == name => depth += 1,
            Some((found, true)) if found == name => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return code[at..].find('>').map(|end| at + end + 1);
                }
            }
            _ => {}
        }
        at += 1;
    }
    None
}

fn push_code(out: &mut String, code: &str) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.is_empty() {
        out.push('\n');
    }
    let longest = code
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let fence = "`".repeat(longest.max(2) + 1);
    out.push_str(&fence);
    out.push_str("html\n");
    out.push_str(code.trim_end());
    out.push('\n');
    out.push_str(&fence);
    out.push_str("\n\n");
}

/// 普通文字：行内代码不动，渲染器不认识的标签加上反斜杠，按原样显示，段落里的换行留着。
fn push_prose(out: &mut String, text: &str) {
    let mut rest = text;
    while let Some(at) = rest.find(['`', '<', '\\', '\n']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let len = match rest.as_bytes()[0] {
            b'`' => {
                let run = rest.bytes().take_while(|b| *b == b'`').count();
                run + code_span(&rest[run..], run).unwrap_or(0)
            }
            b'\n' => {
                // 行尾两个空格就是换行。表格的行本来就分开。
                let line = out.rsplit('\n').next().unwrap_or_default();
                let broken = line.trim().is_empty()
                    || line.trim_start().starts_with('|')
                    || line.ends_with("  ")
                    || line.ends_with('\\');
                if !broken && !rest[1..].trim_start().is_empty() {
                    out.push_str("  ");
                }
                1
            }
            b'\\' => 1 + rest[1..].chars().next().map_or(0, char::len_utf8),
            _ => {
                // `div` 走到这里只可能是排版用的，见 `code_start`。
                let unknown = |name: &str| name != "div" && !RENDERED.contains(&name);
                if tag(rest).is_some_and(|(name, _)| unknown(&name)) {
                    out.push('\\');
                }
                1
            }
        };
        out.push_str(&rest[..len]);
        rest = &rest[len..];
    }
    out.push_str(rest);
}

/// 行内代码剩下的长度，包括结尾的 `run` 个反引号。
fn code_span(text: &str, run: usize) -> Option<usize> {
    let mut at = 0;
    while let Some(found) = text[at..].find('`') {
        at += found;
        let len = text[at..].bytes().take_while(|b| *b == b'`').count();
        at += len;
        if len == run {
            return Some(at);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::shown;

    #[test]
    fn leaves_ordinary_markdown_alone() {
        for text in [
            "**你好**",
            "a < b，`Vec<String>` 和 <https://example.com>",
            "H<sub>2</sub>O<br>换行",
            "```html\n<div>\n</div>\n```\n后面",
            "- 一\n\n  ```html\n  <p>\n  ```\n",
            "~~~\n<svg>\n~~~",
            "说明：\n\n    <div>缩进代码</div>\n",
            "<div align=\"center\">\n\n居中\n\n</div>",
            "`跨行\n<x>` 之后",
        ] {
            assert_eq!(shown(text), text);
        }
    }

    #[test]
    fn puts_web_pages_in_a_code_block() {
        let page = "<!DOCTYPE html>\n<html>\n<head>\n<style>\na{}\n\nb{}\n</style>\n</head>\n<body>\n</body>\n</html>";
        assert_eq!(shown(page), format!("```html\n{page}\n```\n\n"));
        assert_eq!(
            shown(&format!("好的：{page}\n\n**说明**")),
            format!("好的：\n\n```html\n{page}\n```\n\n\n**说明**")
        );
        // 还没写完时也要看得到。
        let partial = &page[..page.len() - 20];
        assert!(shown(partial).contains("<style>"));
        // 代码里有围栏时用更长的围栏。
        assert!(shown("<svg>\n```\n</svg>").starts_with("````html\n"));
        assert_eq!(
            shown("<meta a>\n<link b>\n<p>一"),
            "```html\n<meta a>\n<link b>\n```\n\n<p>一"
        );
        assert_eq!(
            shown("<div><div></div>\n</div>\n<script>1</script>\n完"),
            "```html\n<div><div></div>\n</div>\n<script>1</script>\n```\n\n完"
        );
    }

    #[test]
    fn keeps_line_breaks_in_paragraphs() {
        assert_eq!(
            shown("# 诗\n\n一行，\n二行。\n\n后面"),
            "# 诗\n\n一行，  \n二行。\n\n后面"
        );
        assert_eq!(shown("- 一\n  续\n- 二"), "- 一  \n  续\n- 二");
        for text in [
            "| a | b |\n|---|---|\n| 1 | 2 |",
            "```\na\nb\n```",
            "- 一\n- 二\n",
            "一  \n二",
            "一\\\n二",
        ] {
            assert_eq!(shown(text), text);
        }
    }

    #[test]
    fn shows_unknown_tags_as_text() {
        assert_eq!(
            shown("用 Vec<String> 和 </foo>，\\<x>"),
            "用 Vec\\<String> 和 \\</foo>，\\<x>"
        );
        assert_eq!(shown("<think>想</think>"), "\\<think>想\\</think>");
        assert_eq!(shown("<!-- 注释 -->"), "\\<!-- 注释 -->");
    }
}
