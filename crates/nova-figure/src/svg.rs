//! 读入和写出 SVG。文件来自 AI 或网上，所以只留下认识的图形和属性，
//! 脚本、外部链接、动画和嵌入的网页都进不来。

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt::{self, Write as _},
    str::FromStr,
};

use nova_core::tr;
use roxmltree::ParsingOptions;
use simplecss::StyleSheet;

use crate::css;

const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_NODES: u32 = 50_000;
const MAX_DEPTH: usize = 64;

const XLINK: &str = "http://www.w3.org/1999/xlink";
const SVG: &str = "http://www.w3.org/2000/svg";

/// 在屏幕上画出东西的元素。
const SHAPES: [&str; 10] = [
    "circle", "ellipse", "image", "line", "path", "polygon", "polyline", "rect", "text", "use",
];

const CONTAINERS: [&str; 29] = [
    "clipPath",
    "defs",
    "desc",
    "feBlend",
    "feColorMatrix",
    "feComposite",
    "feDropShadow",
    "feFlood",
    "feFuncA",
    "feFuncB",
    "feFuncG",
    "feFuncR",
    "feComponentTransfer",
    "feGaussianBlur",
    "feMerge",
    "feMergeNode",
    "feOffset",
    "filter",
    "g",
    "linearGradient",
    "marker",
    "mask",
    "pattern",
    "radialGradient",
    "stop",
    "symbol",
    "textPath",
    "title",
    "tspan",
];

/// 标明一个部分是程序按数据画的，AI 不能改。
pub const DATA: &str = "data-nova";

const ATTRIBUTES: &[&str] = &[
    DATA,
    "alignment-baseline",
    "baseline-shift",
    "clip-path",
    "clip-rule",
    "clipPathUnits",
    "cx",
    "cy",
    "d",
    "direction",
    "display",
    "dominant-baseline",
    "dx",
    "dy",
    "fill",
    "fill-opacity",
    "fill-rule",
    "filter",
    "filterUnits",
    "flood-color",
    "flood-opacity",
    "font-family",
    "font-size",
    "font-stretch",
    "font-style",
    "font-variant",
    "font-weight",
    "fr",
    "fx",
    "fy",
    "gradientTransform",
    "gradientUnits",
    "height",
    "in",
    "in2",
    "isolation",
    "k1",
    "k2",
    "k3",
    "k4",
    "lengthAdjust",
    "letter-spacing",
    "marker-end",
    "marker-mid",
    "marker-start",
    "markerHeight",
    "markerUnits",
    "markerWidth",
    "mask",
    "maskContentUnits",
    "maskUnits",
    "mix-blend-mode",
    "mode",
    "offset",
    "opacity",
    "operator",
    "orient",
    "overflow",
    "paint-order",
    "patternContentUnits",
    "patternTransform",
    "patternUnits",
    "points",
    "preserveAspectRatio",
    "primitiveUnits",
    "r",
    "refX",
    "refY",
    "result",
    "rotate",
    "rx",
    "ry",
    "shape-rendering",
    "slope",
    "intercept",
    "spreadMethod",
    "startOffset",
    "stdDeviation",
    "stop-color",
    "stop-opacity",
    "stroke",
    "stroke-dasharray",
    "stroke-dashoffset",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "stroke-width",
    "text-anchor",
    "text-decoration",
    "text-rendering",
    "textLength",
    "transform",
    "type",
    "values",
    "vector-effect",
    "viewBox",
    "visibility",
    "width",
    "word-spacing",
    "writing-mode",
    "x",
    "x1",
    "x2",
    "y",
    "y1",
    "y2",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    TooLarge,
    /// 不是 SVG，或格式有错。带上解析器说的原因，方便让 AI 改正。
    Invalid(String),
    /// 里面没有可以显示的图形。
    Empty,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => f.write_str(tr("这张图太大或太复杂", "This figure is too large")),
            Self::Invalid(reason) => write!(
                f,
                "{}: {reason}",
                tr("这张图的格式不对", "This figure is not valid SVG")
            ),
            Self::Empty => f.write_str(tr("图里没有内容", "This figure is empty")),
        }
    }
}

impl std::error::Error for ParseError {}

impl From<roxmltree::Error> for ParseError {
    fn from(error: roxmltree::Error) -> Self {
        match error {
            roxmltree::Error::NodesLimitReached => Self::TooLarge,
            error => Self::Invalid(error.to_string()),
        }
    }
}

/// 图里的一个元素或一段文字。编辑之后不变，只在这张图里有效。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key(pub(crate) u32);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Element(Element),
    Text(Key, String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Element {
    pub key: Key,
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Node>,
}

impl Element {
    pub fn new(key: Key, name: &str) -> Self {
        Self {
            key,
            name: name.into(),
            attrs: Vec::new(),
            children: Vec::new(),
        }
    }

    pub fn attr(&self, name: &str) -> Option<&str> {
        let (_, value) = self.attrs.iter().find(|(key, _)| key == name)?;
        Some(value)
    }

    pub fn set_attr(&mut self, name: &str, value: impl Into<String>) {
        match self.attrs.iter_mut().find(|(key, _)| key == name) {
            Some((_, old)) => *old = value.into(),
            None => self.attrs.push((name.into(), value.into())),
        }
    }

    pub fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|node| match node {
            Node::Element(element) => Some(element),
            Node::Text(..) => None,
        })
    }

    pub fn elements_mut(&mut self) -> impl Iterator<Item = &mut Element> {
        self.children.iter_mut().filter_map(|node| match node {
            Node::Element(element) => Some(element),
            Node::Text(..) => None,
        })
    }

    pub fn is_shape(&self) -> bool {
        SHAPES.contains(&self.name.as_str())
    }

    /// 只放定义、自己不会显示的元素。
    pub fn is_definition(&self) -> bool {
        matches!(
            self.name.as_str(),
            "clipPath"
                | "defs"
                | "filter"
                | "linearGradient"
                | "marker"
                | "mask"
                | "pattern"
                | "radialGradient"
                | "symbol"
        )
    }

    pub fn find(&self, key: Key) -> Option<&Element> {
        if self.key == key {
            return Some(self);
        }
        self.elements().find_map(|child| child.find(key))
    }

    pub fn find_mut(&mut self, key: Key) -> Option<&mut Element> {
        if self.key == key {
            return Some(self);
        }
        self.elements_mut().find_map(|child| child.find_mut(key))
    }

    pub fn visit<'a>(&'a self, f: &mut impl FnMut(&'a Element)) {
        f(self);
        self.elements().for_each(|child| child.visit(f));
    }

    pub fn visit_mut(&mut self, f: &mut impl FnMut(&mut Element)) {
        f(self);
        self.elements_mut().for_each(|child| child.visit_mut(f));
    }

    /// 属性里引用的其他元素。
    fn references(&self) -> impl Iterator<Item = &str> {
        self.attrs
            .iter()
            .filter_map(|(name, value)| reference(name, value))
    }

    /// 重名的 `id` 换成新名字，引用跟着换。
    pub fn rename_ids(&mut self, taken: &BTreeSet<String>) {
        let mut own = BTreeSet::new();
        self.visit(&mut |element| own.extend(element.attr("id").map(str::to_string)));
        let mut renamed = HashMap::new();
        for id in own.intersection(taken) {
            let free = (2..)
                .map(|n| format!("{id}-{n}"))
                .find(|name| !taken.contains(name) && !own.contains(name))
                .expect("编号用不完");
            renamed.insert(id.clone(), free);
        }
        if renamed.is_empty() {
            return;
        }
        self.visit_mut(&mut |element| {
            for (name, value) in &mut element.attrs {
                if name == "id" {
                    if let Some(new) = renamed.get(value) {
                        value.clone_from(new);
                    }
                } else if let Some(new) = reference(name, value).and_then(|id| renamed.get(id)) {
                    *value = write_reference(name, new);
                }
            }
        });
    }
}

/// 引用别的元素的属性值，只有两种写法，见 [`clean_value`]。
fn reference<'a>(name: &str, value: &'a str) -> Option<&'a str> {
    if name == "href" {
        value.strip_prefix('#')
    } else {
        value.strip_prefix("url(#")?.strip_suffix(')')
    }
}

pub fn write_reference(name: &str, id: &str) -> String {
    if name == "href" {
        format!("#{id}")
    } else {
        format!("url(#{id})")
    }
}

pub struct Parsed {
    pub root: Element,
    /// 被去掉的内容，给用户看。
    pub removed: BTreeSet<String>,
}

/// 读入一张完整的图，`next` 是下一个可用的编号。
pub fn parse(text: &str, next: &mut u32) -> Result<Parsed, ParseError> {
    if text.len() > MAX_BYTES {
        return Err(ParseError::TooLarge);
    }
    let options = ParsingOptions {
        // 外部实体只能来自 DTD。很多工具导出的文件带 DOCTYPE，但浏览器也不需要它。
        allow_dtd: false,
        nodes_limit: MAX_NODES,
        ..ParsingOptions::default()
    };
    let text = without_doctype(text);
    let document = roxmltree::Document::parse_with_options(&text, options)?;
    let node = document.root_element();
    if node.tag_name().name() != "svg" {
        return Err(ParseError::Invalid("<svg> expected".into()));
    }
    let sheet = css::style_sheet(&document);
    let mut reader = Reader {
        sheet: &sheet,
        next,
        removed: BTreeSet::new(),
        ids: HashSet::new(),
    };
    let mut root = reader.element(node, "#000000", 0)?;
    if !root.attrs.iter().any(|(name, _)| name == "viewBox")
        && let (Some(width), Some(height)) = (size(&root, "width"), size(&root, "height"))
    {
        root.set_attr("viewBox", format!("0 0 {width} {height}"));
    }
    Ok(Parsed {
        root,
        removed: reader.removed,
    })
}

fn size(root: &Element, name: &str) -> Option<f64> {
    let length = svgtypes::Length::from_str(root.attr(name)?).ok()?;
    use svgtypes::LengthUnit::{None as Plain, Px};
    (matches!(length.unit, Plain | Px) && length.number > 0.).then_some(length.number)
}

/// 去掉不带内部定义的 DOCTYPE。带内部定义的留着，由解析器拒绝。
fn without_doctype(text: &str) -> String {
    let text = text.trim_start_matches('\u{feff}').trim_start();
    if let Some(start) = text.find("<!DOCTYPE")
        && let Some(length) = text[start..].find('>')
        && !text[start..start + length].contains('[')
    {
        return format!("{}{}", &text[..start], &text[start + length + 1..]);
    }
    text.into()
}

struct Reader<'a> {
    sheet: &'a StyleSheet<'a>,
    next: &'a mut u32,
    removed: BTreeSet<String>,
    ids: HashSet<String>,
}

impl Reader<'_> {
    fn key(&mut self) -> Key {
        *self.next += 1;
        Key(*self.next)
    }

    fn element(
        &mut self,
        node: roxmltree::Node,
        color: &str,
        depth: usize,
    ) -> Result<Element, ParseError> {
        if depth > MAX_DEPTH {
            return Err(ParseError::TooLarge);
        }
        let mut element = Element::new(self.key(), node.tag_name().name());
        let styles = css::declarations(self.sheet, node);
        let find = |name: &str| {
            let style = styles.iter().rev().find(|(key, _)| key == name);
            style.map(|(_, value)| value.as_str())
        };
        // `currentColor` 换成具体的颜色，之后改颜色时才知道是什么。
        let color = find("color")
            .or(node.attribute("color"))
            .filter(|value| svgtypes::Color::from_str(value).is_ok())
            .unwrap_or(color)
            .to_string();

        for attribute in node.attributes() {
            self.attribute(&mut element, attribute.name(), attribute.value(), &color);
        }
        for (name, value) in &styles {
            self.attribute(&mut element, name, value, &color);
        }

        let keeps_text = matches!(
            element.name.as_str(),
            "text" | "tspan" | "textPath" | "title" | "desc"
        );
        self.children(&mut element, node, keeps_text, &color, depth)?;
        Ok(element)
    }

    fn children(
        &mut self,
        element: &mut Element,
        node: roxmltree::Node,
        keeps_text: bool,
        color: &str,
        depth: usize,
    ) -> Result<(), ParseError> {
        if depth > MAX_DEPTH {
            return Err(ParseError::TooLarge);
        }
        for child in node.children() {
            if child.is_text() {
                if keeps_text {
                    let key = self.key();
                    let text = child.text().unwrap_or_default().into();
                    element.children.push(Node::Text(key, text));
                }
                continue;
            }
            if !child.is_element() {
                continue;
            }
            let name = child.tag_name().name();
            let namespace = child.tag_name().namespace();
            if namespace.is_some_and(|uri| uri != SVG) {
                // 画图软件自己的数据，不影响显示，不用告诉用户。
                continue;
            }
            match name {
                "a" | "switch" => self.children(element, child, keeps_text, color, depth + 1)?,
                "style" | "metadata" => {}
                "svg" => {
                    element
                        .children
                        .push(Node::Element(self.element(child, color, depth + 1)?))
                }
                _ if SHAPES.contains(&name) || CONTAINERS.contains(&name) => {
                    let child = self.element(child, color, depth + 1)?;
                    if child.name != "image" || child.attr("href").is_some() {
                        element.children.push(Node::Element(child));
                    }
                }
                _ => {
                    self.removed.insert(format!("<{name}>"));
                }
            }
        }
        Ok(())
    }

    fn attribute(&mut self, element: &mut Element, name: &str, value: &str, color: &str) {
        let value = value.trim();
        if name == "id" {
            if is_name(value) && self.ids.insert(value.into()) {
                element.set_attr("id", value);
            }
            return;
        }
        if name == "href" {
            let inside = value.strip_prefix('#').is_some_and(is_name);
            if inside || (element.name == "image" && is_embedded_image(value)) {
                element.set_attr(name, value);
            } else {
                self.removed.insert(tr("外部链接", "External links").into());
            }
            return;
        }
        if name == "space" && value == "preserve" {
            element.set_attr("xml:space", value);
            return;
        }
        if name.starts_with("on") {
            self.removed.insert(tr("脚本", "Scripts").into());
            return;
        }
        if !ATTRIBUTES.contains(&name) {
            return;
        }
        let Some(value) = clean_value(value) else {
            self.removed.insert(tr("外部链接", "External links").into());
            return;
        };
        if matches!(name, "fill" | "stroke" | "stop-color" | "flood-color") {
            let value = if value.eq_ignore_ascii_case("currentcolor") {
                color
            } else {
                &value
            };
            set_color(element, name, value);
            return;
        }
        element.set_attr(name, value);
    }
}

/// 颜色统一写成 `#rrggbb`，透明度另外写，Word 等软件才都认得。
fn set_color(element: &mut Element, name: &str, value: &str) {
    let Ok(color) = svgtypes::Color::from_str(value) else {
        element.set_attr(name, value);
        return;
    };
    let hex = format!("#{:02x}{:02x}{:02x}", color.red, color.green, color.blue);
    element.set_attr(name, hex);
    let opacity = match name {
        "stop-color" => "stop-opacity",
        "flood-color" => "flood-opacity",
        "fill" => "fill-opacity",
        _ => "stroke-opacity",
    };
    if color.alpha < 255 && element.attr(opacity).is_none() {
        element.set_attr(opacity, format!("{:.3}", f32::from(color.alpha) / 255.));
    }
}

fn is_name(value: &str) -> bool {
    !value.is_empty()
        && !value
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "\"'()<>&#".contains(c))
}

/// 直接放在文件里的位图。嵌入的 SVG 不收，里面可能又有脚本。
fn is_embedded_image(value: &str) -> bool {
    ["png", "jpeg", "jpg", "gif", "webp"]
        .iter()
        .any(|kind| value.starts_with(&format!("data:image/{kind};base64,")))
}

/// 引用写成统一的 `url(#名字)`，指向文件外面的不收。
fn clean_value(value: &str) -> Option<String> {
    let lower = value.to_ascii_lowercase();
    let Some(start) = lower.find("url") else {
        // CSS 可以用反斜杠把 url 写成别的样子。
        return (!value.contains('\\')).then(|| value.into());
    };
    if start != 0 {
        // 字体名等文字里碰巧有 url 三个字母。
        return (!lower.contains("url(") && !value.contains('\\')).then(|| value.into());
    }
    let rest = value[3..].strip_prefix('(')?;
    let (target, _fallback) = rest.split_once(')')?;
    let target = target.trim().trim_matches(['"', '\'']);
    let id = target.strip_prefix('#')?;
    is_name(id).then(|| write_reference("fill", id))
}

/// 写出时 `id` 怎么处理。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Ids {
    /// 照原样。
    Keep,
    /// 每个元素都用编号当 `id`，画图后能对应回来。
    Keys,
}

pub fn write(root: &Element, ids: Ids) -> String {
    let mut names = HashMap::new();
    if ids == Ids::Keys {
        root.visit(&mut |element| {
            if let Some(id) = element.attr("id") {
                names.insert(id, element.key);
            }
        });
    }
    let mut out = String::new();
    Writer {
        ids,
        names,
        out: &mut out,
    }
    .element(root, true, false);
    out.push('\n');
    out
}

/// 单独写出一个部分，给 AI 看。
pub fn write_part(element: &Element) -> String {
    let mut out = String::new();
    Writer {
        ids: Ids::Keep,
        names: HashMap::new(),
        out: &mut out,
    }
    .element(element, false, false);
    out
}

struct Writer<'a> {
    ids: Ids,
    names: HashMap<&'a str, Key>,
    out: &'a mut String,
}

impl Writer<'_> {
    fn element(&mut self, element: &Element, root: bool, inline: bool) {
        let _ = write!(self.out, "<{}", element.name);
        if root {
            self.attribute("xmlns", SVG);
            self.attribute("xmlns:xlink", XLINK);
        }
        if self.ids == Ids::Keys {
            self.attribute("id", &format!("k{}", element.key.0));
        }
        for (name, value) in &element.attrs {
            if self.ids == Ids::Keys {
                if name == "id" {
                    continue;
                }
                if let Some(key) = reference(name, value).and_then(|id| self.names.get(id)) {
                    let value = write_reference(name, &format!("k{}", key.0));
                    self.reference(name, &value);
                    continue;
                }
            }
            self.reference(name, value);
        }
        if element.children.is_empty() {
            self.out.push_str("/>");
            return;
        }
        self.out.push('>');
        // 文字里多一个换行会多出一个空格。
        let inline = inline || matches!(element.name.as_str(), "text" | "title" | "desc");
        for child in &element.children {
            if !inline {
                self.out.push('\n');
            }
            match child {
                Node::Element(child) => self.element(child, false, inline),
                Node::Text(_, text) => escape(text, self.out),
            }
        }
        if !inline {
            self.out.push('\n');
        }
        let _ = write!(self.out, "</{}>", element.name);
    }

    fn reference(&mut self, name: &str, value: &str) {
        // 老一些的软件只认 xlink:href。
        self.attribute(if name == "href" { "xlink:href" } else { name }, value);
    }

    fn attribute(&mut self, name: &str, value: &str) {
        let _ = write!(self.out, " {name}=\"");
        escape(value, self.out);
        self.out.push('"');
    }
}

pub fn escape(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            // XML 里不能出现的字符，用户可能从别处粘贴进来。
            c if c.is_control() && !matches!(c, '\n' | '\t') => {}
            '\u{fffe}' | '\u{ffff}' => {}
            c => out.push(c),
        }
    }
}

/// 引用了但不存在的名字，AI 常漏写箭头的定义。
pub fn missing_references(root: &Element) -> BTreeSet<String> {
    let mut ids = HashSet::new();
    root.visit(&mut |element| ids.extend(element.attr("id")));
    let mut missing = BTreeSet::new();
    root.visit(&mut |element| {
        let unknown = element.references().filter(|id| !ids.contains(id));
        missing.extend(unknown.map(str::to_string));
    });
    missing
}
