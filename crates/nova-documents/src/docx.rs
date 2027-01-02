use std::collections::HashMap;

use nova_core::tr;
use roxmltree::Node;

use crate::{
    ReadError,
    output::Output,
    package::{Package, attr, child, parse, value},
    walk::{Walker, list_of, note_label},
};

pub fn read(mut package: Package, main: &str, out: &mut Output) -> Result<(), ReadError> {
    let text = package.read(main).ok_or(ReadError::Unreadable)?;
    let xml = parse(&text).ok_or(ReadError::Unreadable)?;
    let links = package.links(main);
    let mut part = |kind: &str| {
        let link = links.values().find(|link| link.kind == kind)?;
        package.read(&link.path)
    };
    let (styles, lists) = (part("styles"), part("numbering"));
    let notes = ["footnote", "endnote", "comment"].map(|kind| (kind, part(&format!("{kind}s"))));

    let mut walker = Walker::new(&mut package, links);
    walker.numbering = Some(Numbering::new(styles.as_deref(), lists.as_deref()));
    walker.blocks(xml.root_element(), 0, out);
    if walker.stopped {
        out.notice(
            tr(
                "文件太长，只读了前面的部分",
                "The file is too long. Only the first part was read",
            )
            .into(),
        );
        return Ok(());
    }
    write_notes(walker, &notes, out);
    Ok(())
}

fn write_notes(mut walker: Walker, sources: &[(&str, Option<String>)], out: &mut Output) {
    walker.numbering = None;
    let parsed: HashMap<_, _> = sources
        .iter()
        .filter_map(|(kind, text)| Some((*kind, parse(text.as_deref()?)?)))
        .collect();
    let notes = std::mem::take(&mut walker.notes);
    if !notes.is_empty() {
        out.heading(tr("[注释和批注]", "[Notes and comments]"));
    }
    for (index, (kind, id)) in notes.iter().enumerate() {
        if !out.has_room() {
            return out.notice(tr("注释太多，没有读完", "Not all notes were read").into());
        }
        let note = parsed.get(kind).and_then(|xml| {
            let mut notes = xml.root_element().children();
            notes.find(|note| attr(*note, "id") == Some(id))
        });
        let Some(note) = note else { continue };
        let author = attr(note, "author").map(|author| format!("{author}: "));
        let label = note_label(kind, index + 1);
        let text = walker.plain(note);
        out.line(&format!("{label} {}{text}", author.unwrap_or_default()));
    }
}

#[derive(Default)]
struct Style {
    parent: Option<String>,
    /// 1 到 9。
    heading: Option<usize>,
    list: Option<(String, Option<usize>)>,
}

#[derive(Default)]
struct Level {
    format: String,
    /// 例如 `%1.%2` 或 `第%1条`。
    text: String,
    start: usize,
    style: Option<String>,
}

#[derive(Default)]
struct List {
    definition: String,
    /// 从指定的数字重新开始的层级。
    restarts: HashMap<usize, usize>,
}

/// Word 的“第三条”“1.2”常常是自动编号，正文里没有这些字，要自己数出来。
#[derive(Default)]
pub struct Numbering {
    styles: HashMap<String, Style>,
    default_style: Option<String>,
    definitions: HashMap<String, HashMap<usize, Level>>,
    lists: HashMap<String, List>,
    /// 每个定义当前数到几。
    counters: HashMap<String, [Option<usize>; 9]>,
}

impl Numbering {
    fn new(styles: Option<&str>, lists: Option<&str>) -> Self {
        let mut this = Self::default();
        if let Some(xml) = styles.and_then(parse) {
            this.read_styles(xml.root_element());
        }
        if let Some(xml) = lists.and_then(parse) {
            this.read_lists(xml.root_element());
        }
        this
    }

    fn read_styles(&mut self, root: Node) {
        for node in root.children().filter(|n| n.tag_name().name() == "style") {
            let Some(id) = attr(node, "styleId") else {
                continue;
            };
            let name = value(node, &["name"]).unwrap_or_default().to_lowercase();
            let properties = child(node, "pPr");
            // 中文版 Word 的样式编号是 1、2，名字仍是 heading 1。
            let heading = match name.strip_prefix("heading ") {
                Some(level) => level.parse().ok(),
                None if name == "title" => Some(1),
                None => properties.and_then(outline),
            };
            let style = Style {
                parent: value(node, &["basedOn"]).map(Into::into),
                heading,
                list: properties.and_then(list_of),
            };
            let paragraph = attr(node, "type") == Some("paragraph");
            if paragraph && matches!(attr(node, "default"), Some("1" | "true")) {
                self.default_style = Some(id.into());
            }
            self.styles.insert(id.into(), style);
        }
    }

    fn read_lists(&mut self, root: Node) {
        for node in root.children() {
            match node.tag_name().name() {
                "abstractNum" => {
                    let levels = node.children().filter(|n| n.tag_name().name() == "lvl");
                    let levels = levels.filter_map(|level| {
                        let text = |name| value(level, &[name]).unwrap_or_default().to_string();
                        let definition = Level {
                            format: text("numFmt"),
                            text: text("lvlText"),
                            start: text("start").parse().unwrap_or(1),
                            style: value(level, &["pStyle"]).map(Into::into),
                        };
                        Some((attr(level, "ilvl")?.parse().ok()?, definition))
                    });
                    let id = attr(node, "abstractNumId").unwrap_or_default();
                    self.definitions.insert(id.into(), levels.collect());
                }
                "num" => {
                    let restarts = node.children().filter_map(|level| {
                        let start = value(level, &["startOverride"])?.parse().ok()?;
                        Some((attr(level, "ilvl")?.parse().ok()?, start))
                    });
                    let list = List {
                        definition: value(node, &["abstractNumId"]).unwrap_or_default().into(),
                        restarts: restarts.collect(),
                    };
                    let id = attr(node, "numId").unwrap_or_default();
                    self.lists.insert(id.into(), list);
                }
                _ => {}
            }
        }
    }

    /// 段落用的样式，从自己到上一级。坏文件可能互相引用，所以限制层数。
    fn styles_of<'a>(&'a self, id: Option<&'a str>) -> impl Iterator<Item = (&'a str, &'a Style)> {
        let find = |id: &'a str| self.styles.get_key_value(id).map(|(k, v)| (k.as_str(), v));
        let parent = move |(_, style): &(&str, &'a Style)| find(style.parent.as_deref()?);
        std::iter::successors(id.and_then(find), parent).take(20)
    }

    /// 段落开头要补上的标题标记和编号。
    pub fn prefix(&mut self, paragraph: Node) -> String {
        let properties = child(paragraph, "pPr");
        let style = properties.and_then(|p| value(p, &["pStyle"]));
        let style = style.or(self.default_style.as_deref());
        let heading = properties
            .and_then(outline)
            .or_else(|| self.styles_of(style).find_map(|(_, style)| style.heading));
        let list = match properties.and_then(list_of) {
            Some((id, level)) => Some((id, level.unwrap_or(0))),
            None => self.styles_of(style).find_map(|(name, style)| {
                let (id, level) = style.list.clone()?;
                // 样式里常常不写层级，由列表反过来指明。
                let linked = || {
                    let levels = self.definitions.get(&self.lists.get(&id)?.definition)?;
                    let linked = |level: &Level| level.style.as_deref() == Some(name);
                    Some(*levels.iter().find(|(_, level)| linked(level))?.0)
                };
                let level = level.or_else(linked).unwrap_or(0);
                Some((id, level))
            }),
        };
        let number = list.and_then(|(id, level)| self.count(&id, level));
        let mut prefix = String::new();
        if let Some(heading) = heading.filter(|heading| (1..=9).contains(heading)) {
            prefix = format!("{} ", "#".repeat(heading.min(6)));
        }
        if let Some(number) = number {
            prefix.push_str(&number);
            prefix.push(' ');
        }
        prefix
    }

    fn count(&mut self, id: &str, level: usize) -> Option<String> {
        let list = self.lists.get_mut(id)?;
        let levels = self.definitions.get(&list.definition)?;
        let definition = levels.get(&level)?;
        let counters = self.counters.entry(list.definition.clone()).or_default();
        // 重新开始只在第一次用到时生效。
        let current = counters.get_mut(level)?;
        *current = Some(match (list.restarts.remove(&level), *current) {
            (Some(start), _) => start,
            (None, Some(current)) => current.saturating_add(1),
            (None, None) => definition.start,
        });
        counters[level + 1..].fill(None);
        let indent = "  ".repeat(level);
        if definition.format == "bullet" {
            return Some(format!("{indent}-"));
        }
        let mut text = definition.text.clone();
        for (index, counter) in counters.iter().enumerate().take(level + 1) {
            let mark = format!("%{}", index + 1);
            if let Some(level) = levels.get(&index).filter(|_| text.contains(&mark)) {
                let number = counter.unwrap_or(level.start);
                text = text.replace(&mark, &format_number(number, &level.format));
            }
        }
        (!text.trim().is_empty()).then_some(text)
    }
}

fn outline(properties: Node) -> Option<usize> {
    let level: usize = value(properties, &["outlineLvl"])?.parse().ok()?;
    // 9 表示正文。
    (level < 9).then_some(level + 1)
}

fn format_number(number: usize, format: &str) -> String {
    let letters = |first: u8| {
        let index = number.saturating_sub(1);
        // 第 27 个是 AA，第 28 个是 BB。
        String::from(char::from(first + (index % 26) as u8)).repeat((index / 26 + 1).min(10))
    };
    match format {
        "none" => String::new(),
        "upperLetter" => letters(b'A'),
        "lowerLetter" => letters(b'a'),
        "upperRoman" => roman(number),
        "lowerRoman" => roman(number).to_lowercase(),
        "decimalZero" => format!("{number:02}"),
        "decimalEnclosedCircle" | "decimalEnclosedCircleChinese" => u32::try_from(number)
            .ok()
            .filter(|number| (1..=20).contains(number))
            .and_then(|number| char::from_u32(0x245f + number))
            .map_or_else(|| number.to_string(), String::from),
        "chineseCounting"
        | "chineseCountingThousand"
        | "japaneseCounting"
        | "ideographDigital"
        | "taiwaneseCountingThousand" => chinese(number, "零一二三四五六七八九", "十百千"),
        "chineseLegalSimplified" => chinese(number, "零壹贰叁肆伍陆柒捌玖", "拾佰仟"),
        _ => number.to_string(),
    }
}

fn roman(mut number: usize) -> String {
    if number > 3999 {
        return number.to_string();
    }
    let mut text = String::new();
    for (value, symbol) in [
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ] {
        text.push_str(&symbol.repeat(number / value));
        number %= value;
    }
    text
}

fn chinese(number: usize, digits: &str, units: &str) -> String {
    if number == 0 || number > 9999 {
        return number.to_string();
    }
    let digit = |digit: usize| digits.chars().nth(digit).unwrap_or_default();
    let mut text = String::new();
    let mut zero = false;
    for power in (0..4).rev() {
        let value = number / 10usize.pow(power) % 10;
        if value == 0 {
            zero = !text.is_empty();
            continue;
        }
        if std::mem::take(&mut zero) {
            text.push(digit(0));
        }
        // 十一，不写成一十一。大写数字仍写壹拾壹。
        if !(power == 1 && value == 1 && text.is_empty() && units.starts_with('十')) {
            text.push(digit(value));
        }
        if power > 0 {
            text.extend(units.chars().nth(power as usize - 1));
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::format_number;

    #[test]
    fn formats_numbers_like_word() {
        for (number, format, text) in [
            (3, "chineseCountingThousand", "三"),
            (10, "chineseCounting", "十"),
            (12, "chineseCounting", "十二"),
            (20, "chineseCounting", "二十"),
            (105, "chineseCounting", "一百零五"),
            (110, "chineseCounting", "一百一十"),
            (11, "chineseLegalSimplified", "壹拾壹"),
            (28, "lowerLetter", "bb"),
            (14, "upperRoman", "XIV"),
            (3, "decimalEnclosedCircle", "③"),
            (7, "decimalZero", "07"),
            (7, "ordinal", "7"),
        ] {
            assert_eq!(format_number(number, format), text);
        }
    }
}
