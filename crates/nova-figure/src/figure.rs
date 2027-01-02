//! 一张图，以及对它的修改。每次修改只动选中的部分，其余内容原样保留。

use std::{
    collections::{BTreeSet, HashMap},
    fmt,
    str::FromStr,
};

use crate::svg::{self, DATA, Element, Ids, Key, Node, ParseError, write_reference};

const MARKERS: [&str; 3] = ["marker-start", "marker-mid", "marker-end"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Color {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:02x}{:02x}{:02x}", self.red, self.green, self.blue)
    }
}

impl FromStr for Color {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, ()> {
        let color = svgtypes::Color::from_str(value.trim()).map_err(|_| ())?;
        Ok(Self {
            red: color.red,
            green: color.green,
            blue: color.blue,
        })
    }
}

/// 可以选中的一个部分。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub key: Key,
    /// 名字和注释，没有时为空。
    pub title: String,
    pub note: String,
}

/// 一行可以改的文字。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextRun {
    pub key: Key,
    pub text: String,
}

/// 图里的一处文字，以及它属于哪个部分。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Label {
    /// 部分的 `id`。不属于任何部分时为空。
    pub id: String,
    /// 同一个部分的几行接在一起，去掉了空白。
    pub text: String,
}

/// 修改前先复制一份就能撤销。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Figure {
    root: Element,
    next: u32,
    removed: BTreeSet<String>,
}

impl Figure {
    pub fn parse(text: &str) -> Result<Self, ParseError> {
        let mut next = 0;
        let parsed = svg::parse(text, &mut next)?;
        let figure = Self {
            root: parsed.root,
            next,
            removed: parsed.removed,
        };
        if figure.shapes().is_empty() {
            return Err(ParseError::Empty);
        }
        Ok(figure)
    }

    pub(crate) fn root(&self) -> &Element {
        &self.root
    }

    pub(crate) fn root_mut(&mut self) -> &mut Element {
        &mut self.root
    }

    /// 标准的 SVG，可以放进论文，也能再用 Nova 打开。
    pub fn to_svg(&self) -> String {
        svg::write(&self.root, Ids::Keep)
    }

    pub(crate) fn to_keyed_svg(&self) -> String {
        svg::write(&self.root, Ids::Keys)
    }

    /// 读入时去掉的内容。不为空时，图可能和原来看到的不一样。
    pub fn removed(&self) -> &BTreeSet<String> {
        &self.removed
    }

    pub(crate) fn missing_references(&self) -> BTreeSet<String> {
        svg::missing_references(&self.root)
    }

    /// 整张图的名字。
    pub fn title(&self) -> String {
        label(&self.root, "title")
    }

    pub fn part(&self, key: Key) -> Option<Part> {
        self.root.find(key).map(part)
    }

    /// 所有有名字的部分，从下层到上层。
    pub fn parts(&self) -> Vec<Part> {
        let mut parts = Vec::new();
        self.root.visit(&mut |element| {
            if element.key != self.root.key && is_named(element) {
                parts.push(part(element));
            }
        });
        parts
    }

    /// 会显示出来的图形，从下层到上层。
    pub(crate) fn shapes(&self) -> Vec<&Element> {
        shapes(&self.root)
    }

    /// 某个部分里的图形。
    pub(crate) fn shapes_in(&self, key: Key) -> Vec<Key> {
        let part = self.root.find(key).map(shapes).unwrap_or_default();
        part.into_iter().map(|shape| shape.key).collect()
    }

    /// 按部分列出图里所有的文字。里层部分的文字不算在外层里。
    pub fn labels(&self) -> Vec<Label> {
        let owners = self.owners();
        let mut labels: Vec<(Key, Label)> = Vec::new();
        for shape in self.shapes() {
            let runs = self.texts(shape.key).into_iter().map(|run| run.text);
            let text = runs.collect::<String>().replace(char::is_whitespace, "");
            if text.is_empty() {
                continue;
            }
            let owner = owners[&shape.key];
            match labels.iter_mut().find(|(key, _)| *key == owner) {
                Some((_, label)) => label.text.push_str(&text),
                None => {
                    let id = self.root.find(owner).and_then(|part| part.attr("id"));
                    let id = id.unwrap_or_default().into();
                    labels.push((owner, Label { id, text }));
                }
            }
        }
        labels.into_iter().map(|(_, label)| label).collect()
    }

    pub fn part_by_id(&self, id: &str) -> Option<Key> {
        find_id(&self.root, id).map(|part| part.key)
    }

    pub fn texts(&self, key: Key) -> Vec<TextRun> {
        fn runs(element: &Element, out: &mut Vec<TextRun>) {
            for node in &element.children {
                match node {
                    Node::Text(key, text) if !text.trim().is_empty() => out.push(TextRun {
                        key: *key,
                        text: text.split_whitespace().collect::<Vec<_>>().join(" "),
                    }),
                    Node::Element(child) if matches!(child.name.as_str(), "tspan" | "textPath") => {
                        runs(child, out)
                    }
                    _ => {}
                }
            }
        }
        let mut out = Vec::new();
        for shape in self.root.find(key).map(shapes).unwrap_or_default() {
            if shape.name == "text" {
                runs(shape, &mut out);
            }
        }
        out
    }

    /// 改一行文字。`run` 来自 [`texts`](Self::texts)。
    pub fn set_text(&mut self, run: Key, new: &str) {
        self.root.visit_mut(&mut |element| {
            for node in &mut element.children {
                if let Node::Text(key, text) = node
                    && *key == run
                {
                    *text = new.into();
                }
            }
        });
    }

    pub fn set_title(&mut self, key: Key, text: &str) {
        self.set_label(key, "title", text);
    }

    pub fn set_note(&mut self, key: Key, text: &str) {
        self.set_label(key, "desc", text);
    }

    fn set_label(&mut self, key: Key, name: &str, text: &str) {
        self.next += 2;
        let (label, run) = (Key(self.next - 1), Key(self.next));
        let Some(element) = self.root.find_mut(key) else {
            return;
        };
        element
            .children
            .retain(|node| !matches!(node, Node::Element(child) if child.name == name));
        if text.trim().is_empty() {
            return;
        }
        let mut child = Element::new(label, name);
        child.children.push(Node::Text(run, text.trim().into()));
        // 浏览器只认排在最前面的 title。
        let position = usize::from(
            name == "desc"
                && element
                    .elements()
                    .next()
                    .is_some_and(|first| first.name == "title"),
        );
        let position = position.min(element.children.len());
        element.children.insert(position, Node::Element(child));
    }

    /// 某个部分用到的颜色，按出现的先后。渐变不算。
    pub fn colors(&self, key: Key) -> Vec<Color> {
        let mut colors = Vec::new();
        for paint in self.paints(key) {
            if !colors.contains(&paint.color) {
                colors.push(paint.color);
            }
        }
        colors
    }

    /// 把某个部分里的一种颜色换成另一种。
    pub fn recolor(&mut self, key: Key, from: Color, to: Color) {
        let mut arrows = BTreeSet::new();
        for paint in self.paints(key) {
            if paint.color != from {
                continue;
            }
            if let Some(element) = self.root.find_mut(paint.element) {
                element.set_attr(paint.attribute, to.to_string());
                if paint.attribute == "stroke" {
                    arrows.insert(paint.element);
                }
            }
        }
        for line in arrows {
            self.recolor_arrows(line, from, to);
        }
    }

    /// 箭头是几条线共用的定义。复制一份再改，其他线不受影响。
    fn recolor_arrows(&mut self, line: Key, from: Color, to: Color) {
        for name in MARKERS {
            // 箭头可能写在线所在的组上。
            let Some(id) = self.inherited(line, name).and_then(reference_id) else {
                continue;
            };
            let Some(mut copy) = find_id(&self.root, &id).cloned() else {
                continue;
            };
            if !self.colors(copy.key).contains(&from) {
                continue;
            }
            let suffix = to.to_string().replace('#', "");
            let copy_id = format!("{id}-{suffix}");
            if find_id(&self.root, &copy_id).is_none() {
                copy.visit_mut(&mut |element| {
                    element.attrs.retain(|(name, _)| name != "id");
                });
                copy.set_attr("id", copy_id.clone());
                self.renumber(&mut copy);
                let key = copy.key;
                let mut defs = Element::new(self.fresh(), "defs");
                defs.children.push(Node::Element(copy));
                self.root.children.insert(0, Node::Element(defs));
                self.recolor(key, from, to);
            }
            if let Some(element) = self.root.find_mut(line) {
                element.set_attr(name, write_reference(name, &copy_id));
            }
        }
    }

    fn inherited(&self, key: Key, name: &str) -> Option<String> {
        fn walk(element: &Element, key: Key, name: &str, value: Option<&str>) -> Option<String> {
            let value = element.attr(name).or(value);
            if element.key == key {
                return value.map(Into::into);
            }
            element
                .elements()
                .find_map(|child| walk(child, key, name, value))
        }
        walk(&self.root, key, name, None)
    }

    fn paints(&self, key: Key) -> Vec<Paint> {
        let mut out = Vec::new();
        paints(&self.root, key, false, ("#000000", "none"), &mut out);
        out
    }

    /// 这个部分，或它里面、外面的部分，是不是程序按数据画的。
    pub fn is_data(&self, key: Key) -> bool {
        fn inside(element: &Element) -> bool {
            element.attr(DATA).is_some() || element.elements().any(inside)
        }
        self.inherited(key, DATA).is_some() || self.root.find(key).is_some_and(inside)
    }

    /// 图里有没有按数据画的部分。
    pub fn has_data(&self) -> bool {
        self.is_data(self.root.key)
    }

    pub fn remove(&mut self, key: Key) {
        self.root.visit_mut(&mut |element| {
            element
                .children
                .retain(|node| !matches!(node, Node::Element(child) if child.key == key));
        });
    }

    /// 单独写出一个部分，并给它一个 `id`，方便让 AI 指明改的是哪里。
    pub(crate) fn part_svg(&mut self, key: Key) -> Option<(String, String)> {
        let taken = self.ids();
        let part = self.root.find_mut(key)?;
        let id = match part.attr("id") {
            Some(id) => id.to_string(),
            None => {
                let free = (1..).map(|n| format!("part-{n}"));
                let id = free.into_iter().find(|id| !taken.contains(id))?;
                part.set_attr("id", id.clone());
                id
            }
        };
        Some((id, svg::write_part(part)))
    }

    fn ids(&self) -> BTreeSet<String> {
        let mut ids = BTreeSet::new();
        self.root
            .visit(&mut |element| ids.extend(element.attr("id").map(str::to_string)));
        ids
    }

    /// 用新的内容替换一个部分。编号不变，所以仍然选中着；新内容没写名字和注释时保留原来的。
    pub(crate) fn replace(&mut self, key: Key, fragment: &str) -> Result<(), ParseError> {
        let old = self
            .part(key)
            .ok_or_else(|| ParseError::Invalid("no such part".into()))?;
        let id = self.root.find(key).and_then(|part| part.attr("id"));
        let id = id.map(str::to_string);
        let wrapped = if fragment.trim_start().starts_with("<svg") {
            fragment.to_string()
        } else {
            format!(
                "<svg xmlns=\"http://www.w3.org/2000/svg\" \
                 xmlns:xlink=\"http://www.w3.org/1999/xlink\">{fragment}</svg>"
            )
        };
        let parsed = svg::parse(&wrapped, &mut self.next)?;
        let mut new = parsed.root;
        if shapes(&new).is_empty() {
            return Err(ParseError::Empty);
        }
        if let Some(id) = &id
            && let Some(same) = find_id(&new, id)
        {
            // AI 有时把整张图都发回来，只取要改的部分。
            new = same.clone();
        } else if new.children.len() == 1
            && let Some(Node::Element(only)) = new.children.pop_if(|node| {
                matches!(node, Node::Element(child) if child.is_shape() || child.name == "g")
            })
        {
            new = only;
        } else {
            new.name = "g".into();
            new.attrs.clear();
        }

        let mut others = self.clone();
        others.removed.extend(parsed.removed);
        if let Some(part) = others.root.find_mut(key) {
            *part = Element::new(key, "g");
        }
        new.rename_ids(&others.ids());
        if let Some(id) = id
            && new.attr("id").is_none()
        {
            new.set_attr("id", id);
        }
        new.key = key;
        if let Some(part) = others.root.find_mut(key) {
            *part = new;
        }
        let now = others.part(key).expect("刚刚放进去");
        if now.title.is_empty() {
            others.set_title(key, &old.title);
        }
        if now.note.is_empty() {
            others.set_note(key, &old.note);
        }
        *self = others;
        Ok(())
    }

    fn fresh(&mut self) -> Key {
        self.next += 1;
        Key(self.next)
    }

    fn renumber(&mut self, element: &mut Element) {
        element.visit_mut(&mut |element| {
            element.key = self.fresh();
            for node in &mut element.children {
                if let Node::Text(key, _) = node {
                    *key = self.fresh();
                }
            }
        });
    }

    /// 每个图形属于哪个部分：离它最近的、有名字的一层，没有就是它自己。
    pub(crate) fn owners(&self) -> HashMap<Key, Key> {
        fn walk(element: &Element, owner: Option<Key>, out: &mut HashMap<Key, Key>) {
            let owner = if is_named(element) {
                Some(element.key)
            } else {
                owner
            };
            if element.is_shape() {
                out.insert(element.key, owner.unwrap_or(element.key));
            }
            element.elements().for_each(|child| walk(child, owner, out));
        }
        let mut out = HashMap::new();
        for child in self.root.elements() {
            walk(child, None, &mut out);
        }
        out
    }
}

struct Paint {
    element: Key,
    attribute: &'static str,
    color: Color,
}

/// 从根往下找，把继承来的颜色也算上。
fn paints(
    element: &Element,
    key: Key,
    mut inside: bool,
    (fill, stroke): (&str, &str),
    out: &mut Vec<Paint>,
) {
    inside |= element.key == key;
    let fill = element.attr("fill").unwrap_or(fill);
    let stroke = element.attr("stroke").unwrap_or(stroke);
    if inside {
        let shape = element.is_shape() && !matches!(element.name.as_str(), "image" | "use");
        let span = matches!(element.name.as_str(), "tspan" | "textPath");
        for (attribute, value) in [("fill", fill), ("stroke", stroke)] {
            // 文字里的一小段只在自己写了颜色时才算。
            let shown = shape && !(attribute == "fill" && element.name == "line")
                || span && element.attr(attribute).is_some();
            if shown && let Ok(color) = value.parse() {
                out.push(Paint {
                    element: element.key,
                    attribute,
                    color,
                });
            }
        }
    }
    for child in element.elements() {
        // 选中的是图形时，不把共用的定义算进来。
        if !child.is_definition() || !inside {
            paints(child, key, inside, (fill, stroke), out);
        }
    }
}

fn find_id<'a>(element: &'a Element, id: &str) -> Option<&'a Element> {
    if element.attr("id") == Some(id) {
        return Some(element);
    }
    element.elements().find_map(|child| find_id(child, id))
}

fn reference_id(value: String) -> Option<String> {
    Some(value.strip_prefix("url(#")?.strip_suffix(')')?.into())
}

fn shapes(element: &Element) -> Vec<&Element> {
    fn walk<'a>(element: &'a Element, out: &mut Vec<&'a Element>) {
        if element.is_shape() {
            out.push(element);
        } else if !element.is_definition() {
            element.elements().for_each(|child| walk(child, out));
        }
    }
    let mut out = Vec::new();
    walk(element, &mut out);
    out
}

fn is_named(element: &Element) -> bool {
    !label(element, "title").is_empty()
}

fn label(element: &Element, name: &str) -> String {
    let Some(child) = element.elements().find(|child| child.name == name) else {
        return String::new();
    };
    let text: String = child
        .children
        .iter()
        .filter_map(|node| match node {
            Node::Text(_, text) => Some(text.as_str()),
            Node::Element(_) => None,
        })
        .collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn part(element: &Element) -> Part {
    Part {
        key: element.key,
        title: label(element, "title"),
        note: label(element, "desc"),
    }
}
