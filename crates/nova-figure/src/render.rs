//! 画图、判断点到了哪里、检查排版，以及导出 PNG 和 PDF。

use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, OnceLock},
};

use krilla_svg::{SurfaceExt as _, SvgSettings};
use nova_core::tr;
use resvg::{
    tiny_skia::{FillRule, Paint, Pixmap, Transform},
    usvg::{self, fontdb},
};

use crate::{Figure, Key};

/// 图片最长的一边，防止比例特别的图占满内存。
const MAX_PIXELS: f32 = 8192.;
/// 没有指定字体或字体不存在时用哪个，中日文都要有字形。
const SANS_SERIF: [&str; 8] = [
    "Microsoft YaHei",
    "PingFang SC",
    "Noto Sans CJK SC",
    "Noto Sans SC",
    "Source Han Sans SC",
    "WenQuanYi Zen Hei",
    "Yu Gothic",
    "Arial",
];

/// 系统里装的字体。加载一次约需几百毫秒，所以全程共用。
#[derive(Clone)]
pub struct Fonts(Arc<fontdb::Database>);

impl Fonts {
    pub fn system() -> Self {
        static FONTS: OnceLock<Fonts> = OnceLock::new();
        FONTS
            .get_or_init(|| {
                let mut fonts = fontdb::Database::new();
                fonts.load_system_fonts();
                let installed = SANS_SERIF.into_iter().find(|name| {
                    let family = [fontdb::Family::Name(name)];
                    let query = fontdb::Query {
                        families: &family,
                        ..Default::default()
                    };
                    fonts.query(&query).is_some()
                });
                if let Some(name) = installed {
                    fonts.set_sans_serif_family(name);
                }
                Self(Arc::new(fonts))
            })
            .clone()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderError(String);

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: {}",
            tr("画不出这张图", "Cannot draw this figure"),
            self.0
        )
    }
}

impl std::error::Error for RenderError {}

/// 图上的一块长方形，单位和图的尺寸一致。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Area {
    fn right(self) -> f32 {
        self.x + self.width
    }

    fn bottom(self) -> f32 {
        self.y + self.height
    }

    fn size(self) -> f32 {
        self.width * self.height
    }

    pub(crate) fn contains(self, x: f32, y: f32, margin: f32) -> bool {
        x >= self.x - margin
            && x <= self.right() + margin
            && y >= self.y - margin
            && y <= self.bottom() + margin
    }

    fn union(self, other: Self) -> Self {
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        Self {
            x,
            y,
            width: self.right().max(other.right()) - x,
            height: self.bottom().max(other.bottom()) - y,
        }
    }

    fn shared(self, other: Self) -> f32 {
        let width = self.right().min(other.right()) - self.x.max(other.x);
        let height = self.bottom().min(other.bottom()) - self.y.max(other.y);
        width.max(0.) * height.max(0.)
    }
}

impl From<usvg::Rect> for Area {
    fn from(rect: usvg::Rect) -> Self {
        Self {
            x: rect.x(),
            y: rect.y(),
            width: rect.width(),
            height: rect.height(),
        }
    }
}

/// 点到的东西：所属的部分，以及具体是哪个图形。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
    pub part: Key,
    pub shape: Key,
}

/// 排版上的问题，AI 画的图里最常见的几种。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Issue {
    /// 文字伸到图的外面。
    OutsideFigure(String),
    /// 文字比所在的框宽。
    OutsideBox(String),
    /// 两段文字叠在一起。
    Overlap(String, String),
    /// 引用了没有定义的东西，例如箭头。
    Missing(String),
    /// 要画的内容没有画出来，或文字和要求的不一样。
    NotDrawn(String),
    /// 多出来的文字，不在要画的内容里。
    Extra(String),
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutsideFigure(text) => write!(
                f,
                "“{text}”{}",
                tr("超出了图的边缘", " runs past the edge of the figure")
            ),
            Self::OutsideBox(text) => {
                write!(f, "“{text}”{}", tr("超出了所在的框", " overflows its box"))
            }
            Self::Overlap(a, b) => write!(
                f,
                "“{a}”{}“{b}”{}",
                tr("和", " and "),
                tr("叠在一起", " overlap")
            ),
            Self::Missing(id) => write!(f, "{} #{id}", tr("缺少定义", "Missing definition for")),
            Self::NotDrawn(text) => write!(
                f,
                "“{text}”{}",
                tr(
                    "没有画出来，或文字不一致",
                    " is missing or worded differently"
                )
            ),
            Self::Extra(text) => {
                write!(f, "“{text}”{}", tr("是多出来的文字", " was not asked for"))
            }
        }
    }
}

/// 不带透明度的像素，每个像素依次是红、绿、蓝、不透明。
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

struct Shape {
    key: Key,
    part: Key,
    area: Area,
    kind: Kind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    /// 能把文字框起来的图形。
    Box,
    Other,
}

/// 排好版、可以显示和点选的图。改过之后要重新生成。
pub struct Scene {
    tree: usvg::Tree,
    shapes: Vec<Shape>,
}

impl Scene {
    /// 在后台线程上调用，复杂的图需要一些时间。
    pub fn new(figure: &Figure, fonts: &Fonts) -> Result<Self, RenderError> {
        let options = usvg::Options {
            fontdb: fonts.0.clone(),
            font_family: "sans-serif".into(),
            // 默认会按文件名去读本机的图片。
            image_href_resolver: usvg::ImageHrefResolver {
                resolve_string: Box::new(|_, _| None),
                ..Default::default()
            },
            ..Default::default()
        };
        let tree = usvg::Tree::from_str(&figure.to_keyed_svg(), &options)
            .map_err(|error| RenderError(error.to_string()))?;
        let owners = figure.owners();
        let kinds: HashMap<_, _> = figure
            .shapes()
            .into_iter()
            .map(|shape| {
                let kind = match shape.name.as_str() {
                    "text" => Kind::Text,
                    "rect" | "circle" | "ellipse" | "polygon" => Kind::Box,
                    _ => Kind::Other,
                };
                (shape.key, kind)
            })
            .collect();
        let mut shapes = Vec::new();
        collect(tree.root(), &mut |key, area| {
            if let Some(kind) = kinds.get(&key) {
                shapes.push(Shape {
                    key,
                    part: owners.get(&key).copied().unwrap_or(key),
                    area,
                    kind: *kind,
                });
            }
        });
        Ok(Self { tree, shapes })
    }

    pub fn width(&self) -> f32 {
        self.tree.size().width()
    }

    pub fn height(&self) -> f32 {
        self.tree.size().height()
    }

    /// 某个部分占的位置。看不见的部分没有。
    pub fn area(&self, figure: &Figure, key: Key) -> Option<Area> {
        let inside = figure.shapes_in(key);
        self.shapes
            .iter()
            .filter(|shape| inside.contains(&shape.key))
            .map(|shape| shape.area)
            .reduce(Area::union)
    }

    /// 这个位置是哪个部分。`reach` 是允许点偏多少，细线才点得到。
    pub fn hit(&self, x: f32, y: f32, reach: f32) -> Option<Hit> {
        let near = || {
            self.shapes
                .iter()
                .rev()
                .filter(move |shape| !self.is_background(shape) && shape.area.contains(x, y, reach))
        };
        let exact = near().find(|shape| match shape.kind {
            Kind::Text => shape.area.contains(x, y, 0.),
            _ => self.is_drawn_at(shape.key, x, y, reach, false),
        });
        // 没有填色的框，点在里面也算。
        let inside = || {
            near()
                .filter(|shape| shape.kind == Kind::Box)
                .filter(|shape| self.is_drawn_at(shape.key, x, y, reach, true))
                .min_by(|a, b| a.area.size().total_cmp(&b.area.size()))
        };
        exact.or_else(inside).map(|shape| Hit {
            part: shape.part,
            shape: shape.key,
        })
    }

    /// 铺满整张图的底色。点它等于点空白处。
    fn is_background(&self, shape: &Shape) -> bool {
        shape.kind == Kind::Box && shape.area.size() >= self.width() * self.height() * 0.95
    }

    /// 只画这个图形在这一点附近的一小块，看有没有颜色。弯的、转过的图形也准。
    /// `solid` 表示没有填色的图形也当成实心的。
    fn is_drawn_at(&self, key: Key, x: f32, y: f32, reach: f32, solid: bool) -> bool {
        const SIDE: u32 = 9;
        let Some(node) = self.tree.node_by_id(&format!("k{}", key.0)) else {
            return false;
        };
        let Some(mut pixels) = Pixmap::new(SIDE, SIDE) else {
            return false;
        };
        let scale = SIDE as f32 / (reach * 2.).max(f32::EPSILON);
        let view = Transform::from_translate(reach - x, reach - y).post_scale(scale, scale);
        trace(node, view, solid, &mut pixels);
        pixels.pixels().iter().any(|pixel| pixel.alpha() > 32)
    }

    /// 排版有没有问题。按真实的字体量，不靠猜。
    pub fn issues(&self, figure: &Figure) -> Vec<Issue> {
        let text_of = |key| {
            let runs = figure.texts(key).into_iter().map(|run| run.text);
            runs.collect::<Vec<_>>().join(" ")
        };
        let missing = figure.missing_references().into_iter();
        let mut issues: Vec<_> = missing.map(Issue::Missing).collect();
        let texts: Vec<_> = self
            .shapes
            .iter()
            .filter(|shape| shape.kind == Kind::Text)
            .collect();
        for (index, text) in texts.iter().enumerate() {
            let area = text.area;
            if area.x < -1.
                || area.y < -1.
                || area.right() > self.width() + 1.
                || area.bottom() > self.height() + 1.
            {
                issues.push(Issue::OutsideFigure(text_of(text.key)));
            } else if let Some(outer) = self.box_around(text)
                && (area.x < outer.x - 1. || area.right() > outer.right() + 1.)
            {
                issues.push(Issue::OutsideBox(text_of(text.key)));
            }
            for other in &texts[index + 1..] {
                // 行距小的两行，边缘会稍微碰到。
                let small = area.size().min(other.area.size());
                if area.shared(other.area) > small * 0.3 {
                    issues.push(Issue::Overlap(text_of(text.key), text_of(other.key)));
                }
            }
        }
        issues
    }

    /// 文字写在同一部分的哪个框里，取最小的。文字很长时中心可能已经在框外，所以两头也看。
    fn box_around(&self, text: &Shape) -> Option<Area> {
        let area = text.area;
        let y = area.y + area.height / 2.;
        let points = [area.x + 1., area.x + area.width / 2., area.right() - 1.];
        self.shapes
            .iter()
            .filter(|shape| shape.kind == Kind::Box && shape.part == text.part)
            .map(|shape| shape.area)
            .filter(|outer| points.iter().any(|x| outer.contains(*x, y, 0.)))
            .min_by(|a, b| a.size().total_cmp(&b.size()))
    }

    /// 按指定的宽度画在白底上。
    pub fn draw(&self, width: f32) -> Option<Picture> {
        let pixels = self.pixels(width)?;
        Some(Picture {
            width: pixels.width(),
            height: pixels.height(),
            rgba: pixels.take(),
        })
    }

    fn pixels(&self, width: f32) -> Option<Pixmap> {
        let longest = self.width().max(self.height());
        let scale = (width / self.width()).min(MAX_PIXELS / longest);
        let side = |length: f32| (length * scale).round().max(1.) as u32;
        let mut pixels = Pixmap::new(side(self.width()), side(self.height()))?;
        pixels.fill(resvg::tiny_skia::Color::WHITE);
        let transform = Transform::from_scale(scale, scale);
        resvg::render(&self.tree, transform, &mut pixels.as_mut());
        Some(pixels)
    }

    pub fn to_png(&self, width: f32) -> Result<Vec<u8>, RenderError> {
        self.pixels(width)
            .ok_or_else(|| RenderError("size".into()))?
            .encode_png()
            .map_err(|error| RenderError(error.to_string()))
    }

    /// PDF 里仍是矢量图，文字可以选中，字体嵌在文件里。
    pub fn to_pdf(&self) -> Result<Vec<u8>, RenderError> {
        let size = krilla::geom::Size::from_wh(self.width(), self.height())
            .ok_or_else(|| RenderError("size".into()))?;
        let page = krilla::page::PageSettings::new(size);
        let mut document = krilla::Document::new();
        {
            let mut page = document.start_page_with(page);
            let mut surface = page.surface();
            surface.draw_svg(&self.tree, size, SvgSettings::default());
            surface.finish();
            page.finish();
        }
        document
            .finish()
            .map_err(|error| RenderError(format!("{error:?}")))
    }
}

/// 用纯色画出形状。`resvg::render_node` 画不了水平和垂直的线，所以自己画。
fn trace(node: &usvg::Node, view: Transform, solid: bool, pixels: &mut Pixmap) {
    let path = match node {
        usvg::Node::Path(path) => path,
        usvg::Node::Group(group) => {
            for child in group.children() {
                trace(child, view, solid, pixels);
            }
            return;
        }
        // 图片和文字按所在的长方形算。
        usvg::Node::Image(_) | usvg::Node::Text(_) => {
            pixels.fill(resvg::tiny_skia::Color::BLACK);
            return;
        }
    };
    let (paint, view) = (Paint::default(), view.pre_concat(path.abs_transform()));
    if solid || path.fill().is_some() {
        pixels.fill_path(path.data(), &paint, FillRule::EvenOdd, view, None);
    }
    if let Some(stroke) = path.stroke() {
        pixels.stroke_path(path.data(), &paint, &stroke.to_tiny_skia(), view, None);
    }
}

/// 找出带编号的图形，从下层到上层。
fn collect(group: &usvg::Group, found: &mut impl FnMut(Key, Area)) {
    for node in group.children() {
        let key = node.id().strip_prefix('k').and_then(|id| id.parse().ok());
        if let Some(key) = key {
            found(Key(key), node.abs_stroke_bounding_box().into());
        }
        if let usvg::Node::Group(group) = node {
            collect(group, found);
        }
    }
}
