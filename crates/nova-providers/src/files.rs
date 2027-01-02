//! 对话里的文档：短的整份发给模型；长的只发开头，其余由模型用工具来查。

use std::{collections::BTreeSet, fmt::Write as _};

use nova_core::{AttachmentContent, Document, DocumentKind, Message, PageImage, Role, tr};
use serde_json::{Value, json};

use crate::table;

/// 这么长以内的文档整份发送。
const INLINE: usize = 100 * 1024;
/// 所有整份发送的文档加起来的上限，新的优先。
const INLINE_TOTAL: usize = 240 * 1024;
/// 长文档先给模型看的开头。
const INTRO: usize = 6 * 1024;
/// 一次最多读这么多。
const READ: usize = 40 * 1024;
/// 一次回复里查到的内容加起来的上限。
const LOOKUP_TOTAL: usize = 400 * 1024;
/// 模型接口不支持工具时，挑出来直接发送的内容。
const EXCERPT: usize = 60 * 1024;
const MAX_MATCHES: usize = 40;
/// 不多于这么多页的扫描件，直接带上每页的样子。
const INLINE_IMAGES: usize = 8;
const MAX_VIEWED: usize = 5;
const MAX_OUTLINE: usize = 60;

/// 模型要求的一次查找。
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

/// 查到的内容。
pub struct Found {
    pub text: String,
    pub images: Vec<PageImage>,
}

impl Found {
    pub fn text(text: String) -> Self {
        Self {
            text,
            images: Vec::new(),
        }
    }
}

pub struct Files<'a> {
    files: Vec<File<'a>>,
    vision: bool,
    /// 能让模型用工具来查。
    pub tools: bool,
    /// 已经查到的内容长度。
    used: usize,
    /// 已经查过的，同样的要求不再重复做。
    asked: Vec<(String, Value)>,
}

struct File<'a> {
    /// 同名的文件会加上编号。
    name: String,
    document: &'a Document,
    lines: Vec<&'a str>,
    /// 整份发送。
    inline: bool,
    /// 在最新的一条消息里。
    fresh: bool,
    /// 模型看过的行，从 0 开始。
    seen: BTreeSet<usize>,
    searched: bool,
    calculated: bool,
}

impl<'a> Files<'a> {
    pub fn new(history: &'a [Message], model: &str) -> Self {
        let last = history.iter().rposition(|m| m.role == Role::User);
        let mut files: Vec<File> = Vec::new();
        for (index, message) in history.iter().enumerate() {
            for attachment in &message.attachments {
                let AttachmentContent::Document(document) = &attachment.content else {
                    continue;
                };
                let same = |name: &str| files.iter().any(|file| file.name == name);
                let original = attachment.name.replace(['"', '\n'], "'");
                let mut name = original.clone();
                let mut number = 2;
                while same(&name) {
                    name = format!("{original} ({number})");
                    number += 1;
                }
                files.push(File {
                    name,
                    document,
                    lines: document.text.lines().collect(),
                    inline: false,
                    fresh: Some(index) == last,
                    seen: BTreeSet::new(),
                    searched: false,
                    calculated: false,
                });
            }
        }
        let mut room = INLINE_TOTAL;
        for file in files.iter_mut().rev() {
            let length = file.document.text.len();
            file.inline = length <= INLINE.min(room);
            if file.inline {
                room -= length;
            }
        }
        let vision = can_see(model);
        let tools = files.iter().any(|file| {
            !file.inline
                || file.document.kind == DocumentKind::Sheet
                || vision && file.document.images.len() > INLINE_IMAGES
        });
        Self {
            files,
            vision,
            tools,
            used: 0,
            asked: Vec::new(),
        }
    }

    /// 发给接口后可能被拒绝的东西：工具，或扫描页的图片。
    pub fn is_demanding(&self) -> bool {
        let image = |file: &File| !file.document.images.is_empty();
        self.tools || self.vision && self.files.iter().any(image)
    }

    /// 只发文字。长文档按问题挑出相关的部分。
    pub fn plain(&mut self) {
        self.vision = false;
        self.tools = false;
    }

    /// 第 `index` 个文档在消息里的样子。`question` 是用户最新的问题。
    pub fn show(&mut self, index: usize, question: &str) -> (String, &'a [PageImage]) {
        let count = self.files.iter().filter(|file| !file.inline).count();
        let (vision, tools) = (self.vision, self.tools);
        let Some(file) = self.files.get_mut(index) else {
            return Default::default();
        };
        let document = file.document;
        let mut text = format!("<file name=\"{}\" info=\"{}\"", file.name, file.info());
        if document.recognized > 0 {
            let note = "some text was recognized from page images and may contain small errors";
            let _ = write!(text, " note=\"{note}\"");
        }
        let columns = match document.kind {
            DocumentKind::Sheet => table::overview(&file.lines),
            _ => String::new(),
        };
        if file.inline {
            let _ = write!(text, ">\n{columns}{}", document.text);
        } else {
            let _ = writeln!(text, " lines=\"{}\" complete=\"false\">", file.lines.len());
            text.push_str(&columns);
            if tools {
                let _ = writeln!(
                    text,
                    "This file is too long to include in full. Its complete text is available \
                     through the tools. Beginning of the file:"
                );
                file.read(0, INTRO, &mut text);
                file.outline(&mut text);
            } else {
                text.push_str("Only the parts that look relevant to the question are included:\n");
                file.excerpt(question, EXCERPT / count.max(1), &mut text);
            }
        }
        text.push_str("\n</file>");
        let few = document.images.len() <= INLINE_IMAGES;
        let images = if vision && few && (file.inline || tools) {
            document.images.as_slice()
        } else {
            &[]
        };
        (text, images)
    }

    /// 提供给模型的工具：名称、用途和参数。
    pub fn definitions(&self) -> Vec<(&'static str, &'static str, Value)> {
        let file = json!({ "type": "string", "description": "File name exactly as given" });
        let object = |required: &[&str], properties: Value| json!({ "type": "object", "properties": properties, "required": required });
        let mut tools = vec![
            (
                "search_file",
                "Search the complete text of an attached file. Returns matching lines with line \
                 numbers and the page or sheet they are on. Give several alternative words, \
                 including synonyms and the language used in the file.",
                object(
                    &["file", "words"],
                    json!({
                        "file": file,
                        "words": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Lines containing any of these are returned; lines with more of them rank first",
                        },
                    }),
                ),
            ),
            (
                "read_file",
                "Read consecutive lines of an attached file, up to about 40 KB at a time. To \
                 summarize or check a whole file, read it part by part until the end.",
                object(
                    &["file"],
                    json!({
                        "file": file,
                        "start_line": { "type": "integer", "description": "1-based" },
                        "end_line": { "type": "integer" },
                        "page": { "type": "integer", "description": "Instead of start_line: start at this page or slide" },
                    }),
                ),
            ),
        ];
        let sheet = |file: &File| file.document.kind == DocumentKind::Sheet;
        if self.files.iter().any(sheet) {
            let column =
                json!({ "type": "string", "description": "Column title or letter such as C" });
            let part = json!({ "type": "string", "enum": ["year", "quarter", "month", "day"], "description": "For date columns" });
            let filter = object(
                &["column", "op"],
                json!({
                    "column": column,
                    "op": { "type": "string", "enum": table::OPERATORS },
                    "value": { "type": "string" },
                }),
            );
            let calculation = object(
                &["op"],
                json!({
                    "op": { "type": "string", "enum": table::CALCULATIONS },
                    "column": column,
                    "times": { "type": "string", "description": "Multiply by this column in each row first, such as price times quantity" },
                }),
            );
            tools.push((
                "query_table",
                "Filter, sort, group and calculate over ALL rows of a sheet, exactly. Always use \
                 this instead of adding up or counting rows yourself. Without calculations it \
                 returns the matching rows.",
                object(
                    &["file"],
                    json!({
                        "file": file,
                        "sheet": { "type": "string", "description": "Needed when there are several sheets" },
                        "header_row": { "type": "integer", "description": "Row number of the column titles, only if guessed wrong" },
                        "no_titles": { "type": "boolean", "description": "True when even the first row is data" },
                        "filters": { "type": "array", "items": filter },
                        "match_any": { "type": "boolean", "description": "Keep rows that meet any filter instead of all" },
                        "group_by": { "type": "array", "items": object(&["column"], json!({ "column": column, "part": part })) },
                        "calculations": { "type": "array", "items": calculation },
                        "columns": { "type": "array", "items": column, "description": "Columns to return when there are no calculations" },
                        "sort_by": { "type": "string", "description": "A column, or a calculation written like sum(C)" },
                        "descending": { "type": "boolean" },
                        "limit": { "type": "integer", "description": "Rows to return, 50 by default, at most 500" },
                    }),
                ),
            ));
        }
        let pictures = |file: &File| !file.document.images.is_empty();
        if self.vision && self.files.iter().any(pictures) {
            tools.push((
                "view_pages",
                "Look at pictures of scanned pages, for stamps, signatures, handwriting, charts \
                 or text that seems wrong. At most 5 pages at a time.",
                object(
                    &["file", "pages"],
                    json!({
                        "file": file,
                        "pages": { "type": "array", "items": { "type": "integer" } },
                    }),
                ),
            ));
        }
        tools
    }

    /// 在思考过程里显示的一行，让用户知道正在查什么。
    pub fn describe(&self, call: &Call) -> String {
        let name = call.arguments["file"].as_str().unwrap_or_default();
        let (verb, detail) = match call.name.as_str() {
            "search_file" => (
                tr("在文件里查找", "Searching"),
                strings(&call.arguments["words"]).join(tr("、", ", ")),
            ),
            "read_file" => {
                let number = |key: &str| call.arguments[key].as_u64().filter(|n| *n > 0);
                let place = match (number("page"), number("start_line")) {
                    (Some(page), _) => format!("{} {page}", tr("页码", "page")),
                    (None, line) => format!("{} {}", tr("行号", "line"), line.unwrap_or(1)),
                };
                (tr("阅读", "Reading"), place)
            }
            "query_table" => {
                let of = |key: &str| call.arguments[key].as_array().into_iter().flatten();
                let parts = ["filters", "group_by", "calculations", "columns"].map(of);
                let mut columns: Vec<&str> = Vec::new();
                for part in parts.into_iter().flatten() {
                    let column = part["column"].as_str().or(part.as_str());
                    columns.extend(column.filter(|column| !columns.contains(column)));
                }
                let columns = columns.join(tr("、", ", "));
                (tr("计算表格", "Calculating"), columns)
            }
            "view_pages" => {
                let pages = numbers(&call.arguments["pages"]);
                let pages: Vec<_> = pages.iter().map(u64::to_string).collect();
                let label = tr("页码", "page");
                let pages = pages.join(tr("、", ", "));
                (tr("查看原页", "Viewing"), format!("{label} {pages}"))
            }
            other => (other, String::new()),
        };
        let detail = match detail.as_str() {
            "" => detail,
            _ => format!(": {detail}"),
        };
        format!("- {verb} {name}{detail}")
    }

    pub fn run(&mut self, call: &Call) -> Found {
        let mut images = Vec::new();
        let asked = (call.name.clone(), filled(&call.arguments));
        let result = if self.asked.contains(&asked) {
            Err(
                "You already made exactly this call; its result is above. Change it or answer."
                    .into(),
            )
        } else if self.used >= LOOKUP_TOTAL {
            Err("No more lookups are possible in this reply. Answer with what you have and say what you did not check.".into())
        } else {
            self.look_up(&asked.0, &asked.1, &mut images)
        };
        self.asked.push(asked);
        let text = result.unwrap_or_else(|problem| format!("Error: {problem}"));
        self.used += text.len();
        Found { text, images }
    }

    fn look_up(
        &mut self,
        tool: &str,
        arguments: &Value,
        images: &mut Vec<PageImage>,
    ) -> Result<String, String> {
        let name = arguments["file"].as_str().unwrap_or_default();
        let only = self.files.len() == 1;
        let names: Vec<_> = self.files.iter().map(|file| file.name.clone()).collect();
        let file = self.files.iter_mut().find(|file| only || file.name == name);
        let file = file.ok_or_else(|| format!("no such file. Files: {}", names.join(", ")))?;
        let mut text = String::new();
        match tool {
            "search_file" => file.search(&strings(&arguments["words"]), &mut text)?,
            "read_file" => {
                let number = |key: &str| {
                    let number = arguments[key].as_u64().filter(|number| *number > 0);
                    number.map(|number| number as usize)
                };
                let start = match number("page") {
                    Some(page) => file.page(page).ok_or("no such page")?,
                    None => number("start_line").unwrap_or(1).saturating_sub(1),
                };
                if start >= file.lines.len() {
                    return Err(format!("the file has {} lines", file.lines.len()));
                }
                let end = number("end_line").unwrap_or(usize::MAX);
                let end = end.clamp(start + 1, file.lines.len());
                let next = file.read_until(start, end, READ, &mut text);
                let total = file.lines.len();
                if next < total {
                    let _ = write!(text, "[Continue from line {} of {total}]", next + 1);
                } else {
                    text.push_str("[End of file]");
                }
            }
            "query_table" if file.document.kind == DocumentKind::Sheet => {
                text = table::query(&file.lines, arguments)?;
                file.calculated = true;
            }
            "query_table" => return Err("this file is not a spreadsheet".into()),
            "view_pages" if self.vision => {
                let pages = numbers(&arguments["pages"]);
                let of = |image: &&PageImage| pages.contains(&u64::from(image.page));
                let found = file.document.images.iter().filter(of).take(MAX_VIEWED);
                images.extend(found.cloned());
                if images.is_empty() {
                    return Err("there are no pictures of these pages".into());
                }
                let shown: Vec<_> = images.iter().map(|image| image.page.to_string()).collect();
                let _ = write!(text, "Pictures of pages {}", shown.join(", "));
            }
            _ => return Err("no such tool".into()),
        }
        Ok(text)
    }

    /// 长文档没有全部看过时，告诉用户这次看了哪些。
    pub fn coverage(&self) -> Option<String> {
        let notes: Vec<_> = self.files.iter().filter_map(File::coverage).collect();
        (!notes.is_empty()).then(|| format!("\n\n---\n*{}*", notes.join(" ")))
    }
}

impl File<'_> {
    /// 写在标签里的概况。
    fn info(&self) -> String {
        self.document.summary().replace('"', "'")
    }

    /// 从 `start` 行起写出约 `limit` 字节，返回下一行。
    fn read(&mut self, start: usize, limit: usize, text: &mut String) -> usize {
        self.read_until(start, self.lines.len(), limit, text)
    }

    fn read_until(&mut self, start: usize, end: usize, limit: usize, text: &mut String) -> usize {
        let full = text.len() + limit;
        for index in start..end {
            if text.len() >= full {
                return index;
            }
            self.write(index, text);
        }
        end
    }

    fn write(&mut self, index: usize, text: &mut String) {
        // 一行表格可能很长。
        let line = self.lines[index];
        let end = line.floor_char_boundary(READ);
        let _ = writeln!(text, "{}| {}", index + 1, &line[..end]);
        self.seen.insert(index);
    }

    /// 标题、页码和工作表在第几行。太多时均匀地挑一些。
    fn outline(&self, text: &mut String) {
        let marks = (0..self.lines.len()).filter(|index| is_mark(self.lines[*index]));
        let marks: Vec<_> = marks.collect();
        if marks.is_empty() {
            return;
        }
        text.push_str("Outline (line number| heading):\n");
        for index in marks.iter().step_by(marks.len().div_ceil(MAX_OUTLINE)) {
            let heading: String = self.lines[*index].chars().take(60).collect();
            let _ = write!(text, "{}| {heading}", index + 1);
            let next = self.lines.get(index + 1).filter(|line| !is_mark(line));
            if let Some(next) = next.filter(|_| heading.starts_with('[')) {
                let next: String = next.chars().take(40).collect();
                let _ = write!(text, " {next}");
            }
            text.push('\n');
        }
    }

    /// 这一页或这一张幻灯片的标记在第几行。
    fn page(&self, page: usize) -> Option<usize> {
        self.lines
            .iter()
            .position(|line| page_number(line) == Some(page))
    }

    /// 每一行有几个要找的词，没有的不列出。
    fn matches(&self, words: &[String]) -> Vec<(usize, usize)> {
        let words: Vec<_> = words.iter().map(|word| fold(word)).collect();
        let score = |line: &str| {
            let line = fold(line);
            words.iter().filter(|word| line.contains(*word)).count()
        };
        let lines = self.lines.iter().enumerate();
        let matches = lines.map(|(index, line)| (index, score(line)));
        let mut matches: Vec<_> = matches.filter(|(_, score)| *score > 0).collect();
        matches.sort_by_key(|(index, score)| (std::cmp::Reverse(*score), *index));
        matches
    }

    fn search(&mut self, words: &[String], text: &mut String) -> Result<(), String> {
        let words: Vec<_> = words.iter().map(|word| word.trim().to_string()).collect();
        let words: Vec<_> = words.into_iter().filter(|word| !word.is_empty()).collect();
        if words.is_empty() {
            return Err("words is empty".into());
        }
        let matches = self.matches(&words);
        self.searched = true;
        let _ = writeln!(text, "{} matching lines.", matches.len());
        let mut best: Vec<_> = matches.iter().map(|(index, _)| *index).collect();
        best.truncate(MAX_MATCHES);
        self.write_around(best, READ, text);
        Ok(())
    }

    /// 按顺序写出这些行和它们前后各一行，标明所在的页或工作表。
    fn write_around(&mut self, lines: Vec<usize>, limit: usize, text: &mut String) {
        let (mut shown, mut length) = (BTreeSet::new(), 0);
        for index in lines {
            let around = index.saturating_sub(1)..(index + 2).min(self.lines.len());
            length += around.clone().map(|i| self.lines[i].len()).sum::<usize>();
            if length > limit && !shown.is_empty() {
                break;
            }
            shown.extend(around);
        }
        let mut previous = None;
        for index in shown {
            if previous.is_none_or(|previous| previous + 1 != index) {
                let mark = (0..index).rev().find(|i| is_mark(self.lines[*i]));
                let mark = mark.map_or("", |mark| self.lines[mark]);
                let _ = writeln!(text, "... {mark}");
            }
            self.write(index, text);
            previous = Some(index);
        }
    }

    /// 接口不支持工具时，挑出和问题最相关的行。
    fn excerpt(&mut self, question: &str, limit: usize, text: &mut String) {
        self.read(0, INTRO.min(limit / 2), text);
        // 中文没有空格，按相邻的两个字来找。
        let folded: Vec<char> = fold(question).chars().collect();
        let mut words: Vec<String> = folded
            .split(|c| !c.is_alphanumeric())
            .flat_map(|word| {
                if word.iter().all(char::is_ascii) {
                    vec![word.iter().collect()]
                } else {
                    word.windows(2).map(|pair| pair.iter().collect()).collect()
                }
            })
            .filter(|word: &String| word.chars().count() > 1)
            .collect();
        words.sort();
        words.dedup();
        let matches = self.matches(&words);
        let best = matches.into_iter().map(|(index, _)| index).collect();
        self.write_around(best, limit / 2, text);
    }

    fn coverage(&self) -> Option<String> {
        let used = self.searched || self.calculated || self.fresh;
        let content = |index: &usize| !self.lines[*index].trim().is_empty();
        let unseen =
            (0..self.lines.len()).any(|index| content(&index) && !self.seen.contains(&index));
        if self.inline || self.calculated || !used || !unseen {
            return None;
        }
        let name = &self.name;
        if self.searched {
            let (after, end) = (
                tr(
                    "很长，这次是在全文里查找后回答的，没有逐字通读。",
                    "is long. This answer comes from searching all of it, not from reading every word.",
                ),
                tr("需要通读时可以直接说。", "You can ask for a full read."),
            );
            return Some(format!("{name} {after}{}{end}", tr("", " ")));
        }
        let (mut all, mut seen, mut complete) = (0, 0, true);
        for (index, line) in self.lines.iter().enumerate() {
            if page_number(line).is_some() {
                seen += usize::from(all > 0 && complete);
                all += 1;
                complete = true;
            } else if content(&index) {
                complete &= self.seen.contains(&index);
            }
        }
        seen += usize::from(all > 0 && complete);
        let part = if all > 1 {
            format!("{seen}/{all} {}", tr("页", "pages"))
        } else {
            let share = self.seen.len() * 100 / self.lines.len().max(1);
            format!("{} {}%", tr("约", "about"), share.max(1))
        };
        let (long, end) = (
            tr("很长，这次只读了", "is long. This answer is based on"),
            tr(
                "。需要通读时可以直接说。",
                " of it. You can ask for a full read.",
            ),
        );
        Some(format!("{name} {long} {part}{end}"))
    }
}

/// 单独一行的标题、页码或工作表名。
fn is_mark(line: &str) -> bool {
    let bracket = ["[第 ", "[Page ", "[Slide ", "[工作表", "[Sheet"];
    line.starts_with('#') || bracket.iter().any(|start| line.starts_with(start))
}

/// 把读好的文档按页分开。没有页码的（例如 Word）算一整页，页码是 0。
pub fn pages(text: &str) -> Vec<(usize, String)> {
    let mut pages = vec![(0, String::new())];
    for line in text.lines() {
        match page_number(line) {
            Some(number) => pages.push((number, String::new())),
            None => {
                let (_, page) = pages.last_mut().expect("至少有一页");
                page.push_str(line);
                page.push('\n');
            }
        }
    }
    pages.retain(|(_, text)| !text.trim().is_empty());
    pages
}

fn page_number(line: &str) -> Option<usize> {
    let rest = ["[第 ", "[Page ", "[Slide "]
        .iter()
        .find_map(|start| line.strip_prefix(start))?;
    let digits = rest.find(|c: char| !c.is_ascii_digit())?;
    let (number, end) = rest.split_at(digits);
    let ends = ["]", " 页]", " 张幻灯片]"];
    let marked = ends.iter().any(|mark| end.starts_with(mark));
    marked.then(|| number.parse().ok())?
}

/// 查找时不分大小写和全角半角。
pub fn fold(text: &str) -> String {
    let half = |c: char| match c {
        '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
        '\u{3000}' => ' ',
        c => c,
    };
    text.chars()
        .map(half)
        .flat_map(char::to_lowercase)
        .collect()
}

/// 有的模型会把用不到的参数也填上空的内容，当作没有填。
fn filled(value: &Value) -> Value {
    let empty = |value: &Value| match value {
        Value::Null => true,
        Value::String(text) => text.trim().is_empty(),
        Value::Array(items) => items.is_empty(),
        _ => false,
    };
    match value {
        Value::Array(items) => items
            .iter()
            .filter(|item| !empty(item))
            .map(filled)
            .collect(),
        Value::Object(items) => {
            let items = items.iter().filter(|(_, item)| !empty(item));
            let items = items.map(|(key, item)| (key.clone(), filled(item)));
            Value::Object(items.collect())
        }
        value => value.clone(),
    }
}

fn strings(value: &Value) -> Vec<String> {
    match value {
        Value::String(word) => vec![word.clone()],
        Value::Array(words) => words.iter().flat_map(strings).collect(),
        _ => Vec::new(),
    }
}

fn numbers(value: &Value) -> Vec<u64> {
    match value {
        Value::Array(numbers) => numbers.iter().filter_map(Value::as_u64).collect(),
        value => value.as_u64().into_iter().collect(),
    }
}

/// 接口不会说明模型能不能看图，只能看名字。认不出的当作不能，文字照样能用。
fn can_see(model: &str) -> bool {
    let model = model.to_lowercase();
    let blind = ["gpt-oss", "deepseek", "o3-mini", "o1-mini"];
    let seeing = [
        "claude",
        "gemini",
        "gpt-4o",
        "gpt-4.1",
        "gpt-5",
        "gpt-6",
        "o1",
        "o3",
        "o4",
        "grok-4",
        "grok-5",
        "-vl",
        "vision",
        "kimi-k2.5",
        "kimi-k2.6",
        "llama-4",
        "pixtral",
    ];
    !blind.iter().any(|part| model.contains(part)) && seeing.iter().any(|part| model.contains(part))
}

#[cfg(test)]
pub mod tests {
    use nova_core::Attachment;

    use super::*;

    pub fn message(name: &str, kind: DocumentKind, text: String, pictures: u32) -> Message {
        let image = |page| PageImage {
            page,
            data: [0xff, 0xd8, 0xff].as_slice().into(),
        };
        let document = Document {
            kind,
            text,
            count: 3,
            recognized: pictures,
            images: (1..=pictures).map(image).collect(),
            notice: None,
        };
        Message {
            attachments: vec![Attachment {
                name: name.into(),
                content: AttachmentContent::Document(document.into()),
            }],
            ..Message::user("押金是多少？")
        }
    }

    /// 300 页，只有第 200 页写了押金。
    pub fn long() -> String {
        let page = |number: usize| {
            let detail = if number == 200 {
                "押金为 11600 元"
            } else {
                "无"
            };
            format!(
                "[第 {number} 页]\n{}\n{detail}\n\n",
                "条款内容。".repeat(40)
            )
        };
        (1..=300).map(page).collect()
    }

    fn call(name: &str, arguments: Value) -> Call {
        Call {
            id: "1".into(),
            name: name.into(),
            arguments,
        }
    }

    #[test]
    fn short_documents_are_sent_whole() {
        let history = [message("a.pdf", DocumentKind::Pdf, "全文".into(), 2)];
        let mut files = Files::new(&history, "deepseek-v4");
        assert!(!files.is_demanding());
        let (text, images) = files.show(0, "");
        assert!(
            text.contains("\n全文\n</file>") && images.is_empty(),
            "{text}"
        );
        let mut files = Files::new(&history, "gpt-6.3-astra");
        assert!(files.is_demanding() && !files.tools);
        assert_eq!(files.show(0, "").1.len(), 2);
        assert_eq!(files.coverage(), None);
    }

    #[test]
    fn long_documents_are_looked_up() {
        let history = [message("a.pdf", DocumentKind::Pdf, long(), 0)];
        let mut files = Files::new(&history, "m");
        assert!(files.tools);
        let text = files.show(0, "").0;
        assert!(text.len() < 20_000 && !text.contains("11600"));
        let found = files.run(&call(
            "search_file",
            json!({ "file": "a.pdf", "words": ["押金"] }),
        ));
        assert!(
            found
                .text
                .starts_with("1 matching lines.\n... [第 200 页]\n"),
            "{}",
            found.text
        );
        assert!(found.text.contains("押金为 11600 元"));
        let found = files.run(&call("read_file", json!({ "file": "a.pdf", "page": 300 })));
        assert!(found.text.ends_with("[End of file]"), "{}", found.text);
        let note = files.coverage().unwrap();
        assert!(
            note.contains("a.pdf") && note.contains("在全文里查找"),
            "{note}"
        );
        let wrong = files.run(&call(
            "view_pages",
            json!({ "file": "a.pdf", "pages": [1] }),
        ));
        assert!(wrong.text.starts_with("Error"));
    }

    #[test]
    fn ignores_empty_arguments_and_repeated_calls() {
        let text = "[工作表: 账]\n1\t项目\t金额\n2\t房租\t5\n3\t房租\t6".into();
        let history = [message("a.xlsx", DocumentKind::Sheet, text, 0)];
        let mut files = Files::new(&history, "m");
        let arguments = json!({
            "file": "a.xlsx", "sheet": "", "header_row": 0, "no_titles": false, "limit": 0,
            "filters": [{ "column": "", "op": "", "value": "" }], "columns": [], "sort_by": "",
            "group_by": [{ "column": "项目", "part": "" }],
            "calculations": [{ "op": "sum", "column": "金额", "times": "" }],
        });
        let sum = call("query_table", arguments);
        let found = files.run(&sum).text;
        assert!(found.ends_with("\n房租\t11\n"), "{found}");
        assert!(files.run(&sum).text.starts_with("Error: You already"));
    }

    #[test]
    fn reading_everything_needs_no_note() {
        let history = [message("a.pdf", DocumentKind::Pdf, long(), 0)];
        let mut files = Files::new(&history, "m");
        let mut line = 1;
        loop {
            let arguments = json!({ "file": "a.pdf", "start_line": line });
            let text = files.run(&call("read_file", arguments)).text;
            let Some((_, next)) = text.rsplit_once("[Continue from line ") else {
                break;
            };
            line = next.split(' ').next().unwrap().parse().unwrap();
        }
        assert_eq!(files.coverage(), None);
    }

    #[test]
    fn picks_relevant_parts_without_tools() {
        let history = [message("a.pdf", DocumentKind::Pdf, long(), 0)];
        let mut files = Files::new(&history, "m");
        files.plain();
        let text = files.show(0, "押金是多少？").0;
        assert!(text.contains("押金为 11600 元") && text.len() < 70_000);
        assert!(files.coverage().is_some());
    }
}
