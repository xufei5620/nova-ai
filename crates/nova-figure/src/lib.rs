//! 可编辑的矢量图。图里每个部分都能单独选中、看注释、改字、改颜色，或让 AI 只改这一处，
//! 最后导出成 SVG、PNG 或 PDF。不依赖界面框架。
//!
//! 图就是标准的 SVG：每个部分是一个带 `<title>`（名字）和 `<desc>`（注释）的元素，
//! 所以导出的文件在浏览器里把鼠标放上去也能看到名字。

mod ai;
mod chart;
mod css;
mod figure;
mod gather;
mod moving;
mod pie;
mod render;
mod svg;
mod table;

pub use ai::{
    AskError, CHART_RULES, FIGURE_RULES, Reply, ask, choose_chart, edit_part, generate,
    generate_checked, revise,
};
pub use chart::{Chart, ChartError, ChartKind, ChartSpec, Combine, draw_chart};
pub use figure::{Color, Figure, Label, Part, TextRun};
pub use render::{Area, Fonts, Hit, Issue, Picture, RenderError, Scene};
pub use svg::{Key, ParseError};
pub use table::{Table, TableError};
