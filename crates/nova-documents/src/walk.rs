use std::collections::HashMap;

use nova_core::tr;
use roxmltree::Node;

use crate::{
    docx::Numbering,
    output::Output,
    package::{Links, Package, attr, child, parse, value},
};

/// 坏文件可能嵌套极深，超过的部分不读。
const MAX_DEPTH: usize = 200;
const MAX_ALT: usize = 200;

/// 走一遍 Word 正文或一页幻灯片，按顺序写出文字。两者的段落、表格和图片写法几乎一样。
pub struct Walker<'p> {
    pub package: &'p mut Package,
    /// 当前这个 XML 引用的图表等文件。
    pub links: Links,
    /// 只有 Word 有。
    pub numbering: Option<Numbering>,
    /// 脚注、尾注、批注，按出现的顺序。
    pub notes: Vec<(&'static str, String)>,
    /// 文字太多，没有读完。
    pub stopped: bool,
}

impl<'p> Walker<'p> {
    pub fn new(package: &'p mut Package, links: Links) -> Self {
        Self {
            package,
            links,
            numbering: None,
            notes: Vec::new(),
            stopped: false,
        }
    }

    pub fn blocks(&mut self, node: Node, depth: usize, out: &mut Output) {
        for node in node.children().filter(Node::is_element) {
            if self.stopped || !out.has_room() {
                self.stopped = true;
                return;
            }
            match node.tag_name().name() {
                "p" => self.paragraph(node, depth, out),
                "tbl" => self.table(node, depth, out),
                // 标题不一定排在最前，幻灯片里标出来更容易看懂。
                "sp" if is_title(node) => {
                    let mut title = String::new();
                    self.inline(node, depth, &mut title);
                    let title = one_line(&title);
                    if !title.is_empty() {
                        out.line(&format!("# {title}"));
                    }
                }
                "pic" | "chart" | "relIds" => {
                    let mut line = String::new();
                    self.inline_node(node, depth, &mut line);
                    out.line(&line);
                }
                name if is_skipped(name) => {}
                _ if depth < MAX_DEPTH => self.blocks(node, depth + 1, out),
                _ => {}
            }
        }
    }

    fn paragraph(&mut self, node: Node, depth: usize, out: &mut Output) {
        let mut text = String::new();
        self.inline(node, depth, &mut text);
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let prefix = self.numbering.as_mut().map(|n| n.prefix(node));
        out.line(&format!("{}{text}", prefix.unwrap_or_default()));
    }

    fn table(&mut self, node: Node, depth: usize, out: &mut Output) {
        let rows = node
            .children()
            .filter(|node| node.tag_name().name() == "tr");
        for row in rows {
            if !out.has_room() {
                self.stopped = true;
                return;
            }
            let mut line = String::new();
            // 单元格外面可能还套着一层内容控件。
            for cell in row.descendants().filter(|cell| is_cell_of(*cell, row)) {
                let mut text = String::new();
                self.inline(cell, depth + 1, &mut text);
                line.push_str("| ");
                line.push_str(&one_line(&text));
                line.push(' ');
            }
            if line.chars().any(|c| !matches!(c, '|' | ' ')) {
                out.line(&format!("{line}|"));
            }
        }
    }

    /// 整个元素的文字。
    pub fn plain(&mut self, node: Node) -> String {
        let mut text = String::new();
        self.inline(node, 0, &mut text);
        text.trim().into()
    }

    fn inline(&mut self, node: Node, depth: usize, text: &mut String) {
        if depth >= MAX_DEPTH {
            return;
        }
        for node in node.children().filter(Node::is_element) {
            self.inline_node(node, depth + 1, text);
        }
    }

    fn inline_node(&mut self, node: Node, depth: usize, text: &mut String) {
        match node.tag_name().name() {
            "t" => text.push_str(node.text().unwrap_or_default()),
            "tab" => text.push('\t'),
            "br" | "cr" => text.push('\n'),
            "noBreakHyphen" => text.push('-'),
            // 单元格、文本框里的多个段落。
            "p" => {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                self.inline(node, depth, text);
            }
            "tc" => {
                self.inline(node, depth, text);
                text.push(' ');
            }
            // 幻灯片编号。
            "fld" if attr(node, "type") == Some("slidenum") => {}
            "footnoteReference" => self.note("footnote", node, text),
            "endnoteReference" => self.note("endnote", node, text),
            "commentReference" => self.note("comment", node, text),
            // 公式写成一行。
            "f" if child(node, "num").is_some() => {
                self.group(child(node, "num"), depth, text);
                text.push('/');
                self.group(child(node, "den"), depth, text);
            }
            "sSup" | "sSub" => {
                let (mark, part) = match node.tag_name().name() {
                    "sSup" => ('^', "sup"),
                    _ => ('_', "sub"),
                };
                child(node, "e").inspect(|e| self.inline(*e, depth, text));
                text.push(mark);
                self.group(child(node, part), depth, text);
            }
            "nary" => {
                let symbol = value(node, &["naryPr", "chr"]).unwrap_or("∫");
                text.push_str(symbol);
                for (mark, part) in [('_', "sub"), ('^', "sup")] {
                    let mut limit = String::new();
                    self.group(child(node, part), depth, &mut limit);
                    if !limit.is_empty() {
                        text.push(mark);
                        text.push_str(&limit);
                    }
                }
                text.push(' ');
                child(node, "e").inspect(|e| self.inline(*e, depth, text));
            }
            // 公式里的括号。
            "d" if child(node, "e").is_some() => {
                text.push_str(value(node, &["dPr", "begChr"]).unwrap_or("("));
                let parts = node.children().filter(|n| n.tag_name().name() == "e");
                for (index, part) in parts.enumerate() {
                    if index > 0 {
                        text.push_str(value(node, &["dPr", "sepChr"]).unwrap_or("|"));
                    }
                    self.inline(part, depth, text);
                }
                text.push_str(value(node, &["dPr", "endChr"]).unwrap_or(")"));
            }
            "rad" => {
                text.push('√');
                self.group(child(node, "e"), depth, text);
            }
            "txbxContent" => {
                self.inline(node, depth, text);
                text.push('\n');
            }
            // 表单里的勾选框和下拉框。
            "checkBox" => {
                let state = value(node, &["checked"]).map(Some).or_else(|| {
                    // 写了 `checked` 但没有值，表示勾选。
                    child(node, "checked").map(|_| None)
                });
                let state = state.unwrap_or_else(|| value(node, &["default"]).or(Some("0")));
                let checked = !matches!(state, Some("0" | "false"));
                text.push(if checked { '☑' } else { '☐' });
            }
            "ddList" => {
                let chosen = value(node, &["result"]).and_then(|index| index.parse().ok());
                let mut entries = node
                    .children()
                    .filter(|node| node.tag_name().name() == "listEntry");
                let entry = entries.nth(chosen.unwrap_or(0));
                text.push_str(entry.and_then(|node| attr(node, "val")).unwrap_or_default());
            }
            // Wingdings 字体里的方框。
            "sym" => match attr(node, "char") {
                Some("F0FE" | "F052" | "00FE" | "0052") => text.push('☑'),
                Some("F0A8" | "F06F" | "F071" | "00A8" | "006F") => text.push('☐'),
                _ => {}
            },
            // `pic` 是图片，`imagedata` 是旧写法。
            "pic" | "imagedata" => {
                let blip = node
                    .descendants()
                    .find_map(|node| match node.tag_name().name() {
                        "blip" => attr(node, "embed"),
                        "imagedata" => attr(node, "id"),
                        _ => None,
                    });
                let link = blip.and_then(|id| self.links.get(id));
                let found = link.map(|link| link.path.clone());
                let found = found.map(|path| self.package.recognize(&path));
                text.push_str(&picture(node, &found.unwrap_or_default()));
            }
            "chart" => {
                let path = attr(node, "id").and_then(|id| self.links.get(id));
                let chart = path.map(|link| link.path.clone());
                let chart = chart.and_then(|path| self.package.read(&path));
                let chart = chart.and_then(|xml| chart_text(&xml));
                text.push_str(&format!("[{}]", tr("图表", "Chart")));
                text.push_str(&chart.unwrap_or_default());
            }
            // SmartArt 的文字在另一个文件里。
            "relIds" => {
                let path = attr(node, "dm").and_then(|id| self.links.get(id));
                let path = path.map(|link| link.path.clone());
                if let Some(xml) = path.and_then(|path| self.package.read(&path))
                    && let Some(xml) = parse(&xml)
                {
                    let points = xml
                        .descendants()
                        .filter(|node| node.tag_name().name() == "pt");
                    for point in points {
                        self.inline_node(point, depth, text);
                        if !text.ends_with('\n') {
                            text.push('\n');
                        }
                    }
                }
            }
            name if is_skipped(name) => {}
            _ => self.inline(node, depth, text),
        }
    }

    fn group(&mut self, node: Option<Node>, depth: usize, text: &mut String) {
        let mut inner = String::new();
        if let Some(node) = node {
            self.inline(node, depth, &mut inner);
        }
        if inner.chars().count() > 1 {
            inner = format!("({inner})");
        }
        text.push_str(&inner);
    }

    fn note(&mut self, kind: &'static str, node: Node, text: &mut String) {
        if let Some(id) = attr(node, "id") {
            self.notes.push((kind, id.into()));
            text.push_str(&note_label(kind, self.notes.len()));
        }
    }
}

pub fn note_label(kind: &str, number: usize) -> String {
    let label = match kind {
        "comment" => tr("批注", "Comment"),
        _ => tr("注", "Note"),
    };
    format!("[{label} {number}]")
}

/// 格式设置、已删除的修订、给旧软件看的重复内容、域代码、拼音。
fn is_skipped(name: &str) -> bool {
    matches!(
        name,
        "pPr"
            | "rPr"
            | "tblPr"
            | "tcPr"
            | "trPr"
            | "sectPr"
            | "del"
            | "moveFrom"
            | "Fallback"
            | "instrText"
            | "rt"
    )
}

fn is_title(shape: Node) -> bool {
    let holder = shape
        .descendants()
        .find(|node| node.tag_name().name() == "ph");
    holder.is_some_and(|ph| matches!(attr(ph, "type"), Some("title" | "ctrTitle")))
}

fn is_cell_of(cell: Node, row: Node) -> bool {
    let of_row = |node: &Node| node.tag_name().name() == "tr";
    cell.tag_name().name() == "tc" && cell.ancestors().find(of_row) == Some(row)
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 标出图片的位置、作者写的说明和图里的文字。
fn picture(node: Node, found: &str) -> String {
    // Word 把说明写在外面一层。
    let mut outer = node.ancestors();
    let drawing = outer.find(|node| node.tag_name().name() == "drawing");
    let drawing = drawing.unwrap_or(node);
    let alt = drawing
        .descendants()
        .filter(|node| matches!(node.tag_name().name(), "docPr" | "cNvPr"))
        .find_map(|node| attr(node, "descr").filter(|alt| !alt.trim().is_empty()));
    let label = tr("图片", "Image");
    let mark = match alt {
        Some(alt) => {
            let alt: String = one_line(alt).chars().take(MAX_ALT).collect();
            format!("[{label}: {alt}]")
        }
        None => format!("[{label}]"),
    };
    if found.trim().is_empty() {
        return mark;
    }
    let (begin, end) = (
        tr("图片里的文字", "Text in the image"),
        tr("图片结束", "End of image"),
    );
    format!("{mark}\n[{begin}]\n{}\n[{end}]", found.trim())
}

/// 每个系列一行：名字，然后是各个类别的数值。
fn chart_text(xml: &str) -> Option<String> {
    let xml = parse(xml)?;
    let points = |node: Option<Node>| -> HashMap<String, String> {
        let points = node.into_iter().flat_map(|node| {
            let points = node.descendants();
            points.filter(|node| node.tag_name().name() == "pt")
        });
        let point = |node| Some((attr(node, "idx")?.into(), child(node, "v")?.text()?.into()));
        points.filter_map(point).collect()
    };
    let mut text = String::new();
    for series in xml
        .descendants()
        .filter(|node| node.tag_name().name() == "ser")
    {
        let name = child(series, "tx").and_then(|node| {
            let mut nodes = node.descendants();
            nodes.find(|node| node.tag_name().name() == "v")?.text()
        });
        // 散点图用的是 xVal 和 yVal。
        let either = |a, b| points(child(series, a).or_else(|| child(series, b)));
        let (names, values) = (either("cat", "xVal"), either("val", "yVal"));
        let mut order: Vec<_> = values.keys().collect();
        order.sort_by_key(|index| index.parse::<u32>().unwrap_or_default());
        let values = order.into_iter().map(|index| match names.get(index) {
            Some(name) => format!("{name}={}", values[index]),
            None => values[index].clone(),
        });
        let values: Vec<_> = values.collect();
        text.push_str(&format!("\n{}: {}", name.unwrap_or("-"), values.join(", ")));
    }
    Some(text)
}

/// 取 `numPr` 里的列表编号和层级。
pub fn list_of(properties: Node) -> Option<(String, Option<usize>)> {
    let id = value(properties, &["numPr", "numId"]);
    let level = value(properties, &["numPr", "ilvl"]).and_then(|level| level.parse().ok());
    Some((id?.into(), level))
}
