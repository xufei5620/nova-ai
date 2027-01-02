//! 用表格里的数据画图。位置和高低全部由这里的代码按数据算，AI 最多只能选用哪几列、
//! 画成什么样子。每个柱子和点都是一个部分，注释里写着原来的数值和在表格第几行。

use std::{
    collections::{BTreeMap, HashSet},
    fmt,
    fmt::Write as _,
};

use nova_core::tr;
use serde::{Deserialize, Serialize};

use crate::{
    Figure, Table,
    gather::gather,
    pie::draw_pie,
    svg::{DATA, escape},
    table::{is_missing, number},
};

pub const WIDTH: f64 = 1200.;
pub const HEIGHT: f64 = 760.;
const MARGIN: f64 = 40.;
const TICK_FONT: f64 = 20.;
const LABEL_FONT: f64 = 22.;
const MAX_BARS: usize = 120;
const MAX_POINTS: usize = 3000;
/// 类别名太长时截短，完整的在注释里。
const MAX_LABEL: usize = 14;

pub const INK: &str = "#191919";
pub const QUIET: &str = "#666666";
const GRID: &str = "#e5e5e5";
/// 相邻两种颜色对色觉障碍的人也能分清，顺序不能变。
pub const COLORS: [&str; 8] = [
    "#257de0", "#f47230", "#00b894", "#f2a600", "#ee7fac", "#008a17", "#6a4ce2", "#ec4647",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChartKind {
    Bar,
    Line,
    Scatter,
    /// 各部分占总数的多少。
    Pie,
}

/// 一个位置上有好几行时怎么合成一个数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Combine {
    Sum,
    #[serde(alias = "mean", alias = "avg")]
    Average,
    /// 数有几行。
    Count,
}

/// 图的样子。列都用列名指明，里面没有任何数据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChartSpec {
    pub kind: ChartKind,
    pub x: String,
    #[serde(deserialize_with = "one_or_many")]
    pub y: Vec<String>,
    /// 和 `y` 一一对应的误差列，画成误差线。
    #[serde(default, deserialize_with = "or_default")]
    pub error: Vec<Option<String>>,
    /// 按这一列的内容分成几组，每组一条线或一种颜色。
    #[serde(default, deserialize_with = "or_default")]
    pub series: Option<String>,
    #[serde(default, deserialize_with = "or_default")]
    pub combine: Option<Combine>,
    /// 只用这些列是这些内容的行。
    #[serde(default, deserialize_with = "or_default")]
    pub only: BTreeMap<String, Vec<String>>,
    #[serde(default, deserialize_with = "or_default")]
    pub title: String,
    #[serde(default, deserialize_with = "or_default")]
    pub x_label: String,
    #[serde(default, deserialize_with = "or_default")]
    pub y_label: String,
}

/// 模型常把用不到的写成 null。
fn or_default<'de, D, T>(from: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::deserialize(from)?.unwrap_or_default())
}

/// 只有一列时，模型有时不写方括号。
fn one_or_many<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Names {
        One(String),
        Many(Vec<String>),
    }
    Ok(match Option::deserialize(from)? {
        None => Vec::new(),
        Some(Names::One(name)) => vec![name],
        Some(Names::Many(names)) => names,
    })
}

impl ChartSpec {
    /// 不用 AI 时的默认样子：第一列作横轴，其余的数值列都画上。
    pub fn guess(table: &Table) -> Option<Self> {
        let mut numeric = (1..table.headers().len()).filter(|column| table.is_numeric(*column));
        let y: Vec<_> = numeric
            .by_ref()
            .take(COLORS.len())
            .map(|column| table.headers()[column].clone())
            .collect();
        if y.is_empty() {
            return None;
        }
        let kind = if table.is_numeric(0) {
            ChartKind::Line
        } else {
            ChartKind::Bar
        };
        Some(Self {
            kind,
            x: table.headers()[0].clone(),
            x_label: table.headers()[0].clone(),
            y_label: if y.len() == 1 {
                y[0].clone()
            } else {
                String::new()
            },
            y,
            error: Vec::new(),
            series: None,
            combine: None,
            only: BTreeMap::new(),
            title: String::new(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChartError {
    /// 表格里没有这一列。
    NoColumn(String),
    /// 这一列没有数字。
    NotNumbers(String),
    /// 没有选数值列，或选得太多。
    WrongCount,
    /// 同一个横轴值有好几行。取平均会改变数据的含义，不能替用户决定。
    Repeated(String),
    TooMany,
    /// 按这一列分组，组太多。
    TooManyGroups(String),
    /// 分组时只能画一列数。
    OneValue,
    /// 饼图只能画一列数。
    OnePie,
    /// 有负数，或加起来是零，算不出占比。
    NoShare,
    /// 按条件挑不出任何一行。
    NoRows,
}

impl fmt::Display for ChartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoColumn(name) => {
                write!(
                    f,
                    "{}“{name}”",
                    tr("表格里没有这一列：", "No such column: ")
                )
            }
            Self::NotNumbers(name) => write!(
                f,
                "“{name}”{}",
                tr("这一列不全是数字", " is not a column of numbers")
            ),
            Self::WrongCount => f.write_str(tr(
                "数值列要选 1 到 8 列，散点图最多 3 列",
                "Choose 1 to 8 value columns, at most 3 for a scatter plot",
            )),
            Self::Repeated(value) => write!(
                f,
                "“{value}”{}",
                tr(
                    "在表格里有好几行。可以说清楚要相加、取平均，还是按哪一列分开画",
                    " appears in several rows. Say whether to add them up, average them, or split them by a column"
                )
            ),
            Self::TooMany => f.write_str(tr(
                "数据太多，一张图放不下",
                "There is too much data for one figure",
            )),
            Self::TooManyGroups(name) => write!(
                f,
                "“{name}”{}",
                tr(
                    "分出来的组超过 8 个，请说清楚只画哪几个",
                    " has more than 8 groups. Say which ones to draw"
                )
            ),
            Self::OneValue => f.write_str(tr(
                "分组画的时候只能选一个数值列",
                "Choose one value column when splitting into groups",
            )),
            Self::OnePie => f.write_str(tr(
                "饼图只能选一个数值列",
                "A pie chart needs exactly one value column",
            )),
            Self::NoShare => f.write_str(tr(
                "有负数或全是零，算不出各占多少，请改画柱状图",
                "Shares cannot be worked out with negative or all-zero values. Use a bar chart",
            )),
            Self::NoRows => f.write_str(tr("表格里没有符合条件的行", "No rows in the table match")),
        }
    }
}

impl std::error::Error for ChartError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chart {
    pub figure: Figure,
    /// 空着、没有画出来的单元格有几个。要告诉用户，不能悄悄略过。
    pub missing: usize,
    /// 挑过行或合并过行时，说明是怎么做的。也要告诉用户。
    pub note: Option<String>,
}

struct Value {
    value: f64,
    /// 表格里原来的写法。
    text: String,
    error: Option<(f64, String)>,
}

struct Series<'a> {
    name: &'a str,
    column: usize,
    color: &'static str,
    marker: usize,
    /// 每行一个，空着的没有。
    values: Vec<Option<Value>>,
}

pub fn draw_chart(table: &Table, spec: &ChartSpec) -> Result<Chart, ChartError> {
    let pie = spec.kind == ChartKind::Pie;
    let draw = if pie { draw_pie } else { draw_plain };
    // 饼图看的是各占多少，同名的几行加在一起才对。
    let whole = pie.then(|| ChartSpec {
        series: None,
        combine: spec.combine.or(Some(Combine::Sum)),
        ..spec.clone()
    });
    let spec = whole.as_ref().unwrap_or(spec);
    let Some(gathered) = gather(table, spec)? else {
        return draw(table, spec);
    };
    let chart = draw(&gathered.table, &gathered.spec)?;
    let notes = [Some(gathered.note), chart.note];
    let notes: Vec<_> = notes
        .into_iter()
        .flatten()
        .filter(|n| !n.is_empty())
        .collect();
    Ok(Chart {
        missing: gathered.missing.unwrap_or(chart.missing),
        note: (!notes.is_empty()).then(|| notes.join(tr("；", "; "))),
        ..chart
    })
}

/// 每个位置正好对应表格里的一格。
fn draw_plain(table: &Table, spec: &ChartSpec) -> Result<Chart, ChartError> {
    let find = |name: &str| {
        let column = table.column(name);
        column.ok_or_else(|| ChartError::NoColumn(name.into()))
    };
    let numeric = |name: &str| {
        let column = find(name)?;
        match table.is_numeric(column) {
            true => Ok(column),
            false => Err(ChartError::NotNumbers(name.into())),
        }
    };
    let x = find(&spec.x)?;
    let most = match spec.kind {
        ChartKind::Scatter => 3,
        _ => COLORS.len(),
    };
    if spec.y.is_empty() || spec.y.len() > most {
        return Err(ChartError::WrongCount);
    }
    if spec.kind == ChartKind::Scatter && !table.is_numeric(x) {
        return Err(ChartError::NotNumbers(spec.x.clone()));
    }
    let columns: Vec<_> = spec
        .y
        .iter()
        .map(|name| numeric(name))
        .collect::<Result<_, _>>()?;
    let mut rows: Vec<usize> = (0..table.rows().len()).collect();
    let mut missing = 0;
    // 横轴按数值排，年份不连续时间隔也是对的。
    let x_values = (spec.kind != ChartKind::Bar && table.is_numeric(x)).then(|| {
        let values: Vec<_> = table.rows().iter().map(|row| number(&row[x])).collect();
        rows.retain(|row| values[*row].is_some());
        missing += values.len() - rows.len();
        rows.sort_by(|a, b| values[*a].partial_cmp(&values[*b]).expect("都是数字"));
        values
    });
    if spec.kind != ChartKind::Scatter {
        let mut seen = HashSet::new();
        for row in &rows {
            let cell = &table.rows()[*row][x];
            if !seen.insert(cell) {
                return Err(ChartError::Repeated(cell.clone()));
            }
        }
    }
    let limit = match spec.kind {
        ChartKind::Bar => MAX_BARS,
        _ => MAX_POINTS,
    };
    if rows.len() * spec.y.len() > limit {
        return Err(ChartError::TooMany);
    }

    let mut series = Vec::new();
    for (index, column) in columns.into_iter().enumerate() {
        let error = match spec.error.get(index) {
            Some(Some(name)) => Some(numeric(name)?),
            _ => None,
        };
        let values: Vec<_> = rows
            .iter()
            .map(|row| {
                let cells = &table.rows()[*row];
                let error = error.filter(|column| !is_missing(&cells[*column]));
                Some(Value {
                    value: number(&cells[column])?,
                    text: cells[column].clone(),
                    error: error.and_then(|column| {
                        Some((number(&cells[column])?.abs(), cells[column].clone()))
                    }),
                })
            })
            .collect();
        missing += values.iter().filter(|value| value.is_none()).count();
        series.push(Series {
            name: &table.headers()[column],
            column,
            color: COLORS[index],
            marker: index,
            values,
        });
    }

    let mut plot = Plot::new(table, spec, rows, x, x_values, series);
    plot.draw();
    let svg = plot.finish();
    let figure = Figure::parse(&svg).expect("程序写出的图一定读得回来");
    Ok(Chart {
        figure,
        missing,
        note: None,
    })
}

/// 整齐的刻度：1、2、5 乘以 10 的整数次方。
struct Scale {
    low: f64,
    high: f64,
    step: f64,
}

impl Scale {
    fn new(low: f64, high: f64, ticks: f64) -> Self {
        let (low, high) = match high - low {
            span if span > 0. => (low, high),
            _ => {
                let pad = if low == 0. { 1. } else { low.abs() * 0.1 };
                (low - pad, high + pad)
            }
        };
        let rough = (high - low) / ticks;
        let power = 10f64.powf(rough.log10().floor());
        let step = [1., 2., 5., 10.]
            .into_iter()
            .map(|times| times * power)
            .find(|step| *step >= rough * 0.999)
            .unwrap_or(power * 10.);
        Self {
            low: (low / step + 1e-9).floor() * step,
            high: (high / step - 1e-9).ceil() * step,
            step,
        }
    }

    fn ticks(&self) -> Vec<f64> {
        let count = ((self.high - self.low) / self.step).round() as usize;
        (0..=count)
            .map(|index| self.low + index as f64 * self.step)
            .collect()
    }

    fn label(&self, value: f64, grouped: bool) -> String {
        let value = if value.abs() < self.step * 1e-6 {
            0.
        } else {
            value
        };
        if self.step < 1e-6 || self.high.abs().max(self.low.abs()) >= 1e12 {
            return format!("{value:.2e}");
        }
        let decimals = (-self.step.log10().floor()).max(0.) as usize;
        let text = format!("{value:.decimals$}");
        if !grouped || value.abs() < 10_000. {
            return text;
        }
        let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
        let (sign, digits) = match whole.strip_prefix('-') {
            Some(digits) => ("-", digits),
            None => ("", whole),
        };
        let mut out = String::from(sign);
        for (index, digit) in digits.chars().enumerate() {
            if index > 0 && (digits.len() - index).is_multiple_of(3) {
                out.push(',');
            }
            out.push(digit);
        }
        if !fraction.is_empty() {
            out.push('.');
            out.push_str(fraction);
        }
        out
    }
}

/// 估计文字宽度，用来留边距。画好后还会按真实字体检查。
fn text_width(text: &str, size: f64) -> f64 {
    let units: f64 = text
        .chars()
        .map(|c| if c.is_ascii() { 0.58 } else { 1.0 })
        .sum();
    units * size
}

pub fn shorten(text: &str) -> String {
    match text.chars().count() > MAX_LABEL {
        true => text.chars().take(MAX_LABEL - 1).chain(['…']).collect(),
        false => text.into(),
    }
}

pub fn escaped(text: &str) -> String {
    let mut out = String::new();
    escape(text, &mut out);
    out
}

struct Plot<'a> {
    table: &'a Table,
    spec: &'a ChartSpec,
    rows: Vec<usize>,
    x: usize,
    /// 横轴是数值时，表格每一行的值。
    x_values: Option<Vec<Option<f64>>>,
    series: Vec<Series<'a>>,
    y_scale: Scale,
    x_scale: Option<Scale>,
    left: f64,
    right: f64,
    top: f64,
    bottom: f64,
    tilted: bool,
    out: String,
}

impl<'a> Plot<'a> {
    fn new(
        table: &'a Table,
        spec: &'a ChartSpec,
        rows: Vec<usize>,
        x: usize,
        x_values: Option<Vec<Option<f64>>>,
        series: Vec<Series<'a>>,
    ) -> Self {
        let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
        for value in series
            .iter()
            .flat_map(|series| series.values.iter().flatten())
        {
            let error = value.error.as_ref().map_or(0., |(error, _)| *error);
            low = low.min(value.value - error);
            high = high.max(value.value + error);
        }
        if low > high {
            (low, high) = (0., 1.);
        }
        if spec.kind == ChartKind::Bar {
            // 柱子的长短代表大小，必须从零开始。
            (low, high) = (low.min(0.), high.max(0.));
            if (low, high) == (0., 0.) {
                high = 1.;
            }
            if low < 0. {
                // 数字写在负的柱子下面，给它留出位置。
                low -= (high - low) * 0.08;
            }
        }
        let y_scale = Scale::new(low, high, 5.);
        let x_scale = x_values.as_ref().map(|values| {
            let shown = || rows.iter().filter_map(|row| values[*row]);
            let (low, high) = (
                shown().fold(f64::INFINITY, f64::min),
                shown().fold(f64::NEG_INFINITY, f64::max),
            );
            match spec.kind {
                ChartKind::Scatter => Scale::new(low, high, 6.),
                // 折线图两头贴着数据，不留空。
                _ if high > low => Scale {
                    low,
                    high,
                    ..Scale::new(low, high, 8.)
                },
                _ => Scale::new(low, high, 2.),
            }
        });

        let widest = y_scale
            .ticks()
            .into_iter()
            .map(|tick| text_width(&y_scale.label(tick, true), TICK_FONT))
            .fold(0., f64::max);
        let mut left = MARGIN + widest + 14.;
        if !spec.y_label.is_empty() {
            left += LABEL_FONT + 14.;
        }
        let right = WIDTH - MARGIN - 24.;
        let mut top = MARGIN + 20.;
        if !spec.title.is_empty() {
            top += 46.;
        }
        if series.len() > 1 {
            top += 40. * legend_rows(&series, right - left).len() as f64;
        }
        let mut bottom = HEIGHT - MARGIN - TICK_FONT - 14.;
        if !spec.x_label.is_empty() {
            bottom -= LABEL_FONT + 16.;
        }
        let mut tilted = false;
        if x_scale.is_none() {
            let widest = rows
                .iter()
                .map(|row| text_width(&shorten(&table.rows()[*row][x]), TICK_FONT))
                .fold(0., f64::max);
            tilted = widest > (right - left) / rows.len().max(1) as f64 - 10.;
            if tilted {
                // 斜着写的字往左下伸。
                bottom -= widest * 0.64;
                left = left.max(MARGIN + widest * 0.77);
            }
        }
        Self {
            table,
            spec,
            rows,
            x,
            x_values,
            series,
            y_scale,
            x_scale,
            left,
            right,
            top,
            bottom,
            tilted,
            out: String::new(),
        }
    }

    fn y(&self, value: f64) -> f64 {
        let part = (value - self.y_scale.low) / (self.y_scale.high - self.y_scale.low);
        self.bottom - part * (self.bottom - self.top)
    }

    /// 每个类别占多宽。
    fn slot(&self) -> f64 {
        (self.right - self.left) / self.rows.len().max(1) as f64
    }

    /// 第几个（不是表格第几行）数据在横轴上的位置。
    fn x(&self, index: usize) -> f64 {
        let value = self
            .x_values
            .as_ref()
            .and_then(|values| values[self.rows[index]]);
        match (&self.x_scale, value) {
            (Some(scale), Some(value)) => self.x_at(scale, value),
            _ => self.left + (index as f64 + 0.5) * self.slot(),
        }
    }

    fn x_at(&self, scale: &Scale, value: f64) -> f64 {
        let part = (value - scale.low) / (scale.high - scale.low);
        self.left + part * (self.right - self.left)
    }

    fn part(&mut self, data: bool, title: &str, note: &str, body: &str) {
        let mark = match data {
            true => format!(" {DATA}=\"data\""),
            false => String::new(),
        };
        let _ = write!(self.out, "<g{mark}><title>{}</title>", escaped(title));
        if !note.is_empty() {
            let _ = write!(self.out, "<desc>{}</desc>", escaped(note));
        }
        let _ = write!(self.out, "{body}</g>");
    }

    fn draw(&mut self) {
        self.draw_axes();
        self.draw_names();
        if self.series.len() > 1 {
            self.draw_legend();
        }
        let series = std::mem::take(&mut self.series);
        match self.spec.kind {
            ChartKind::Bar => self.draw_bars(&series),
            ChartKind::Line => {
                for series in &series {
                    self.draw_line(series);
                }
                self.draw_points(&series);
            }
            ChartKind::Scatter | ChartKind::Pie => self.draw_points(&series),
        }
    }

    fn draw_axes(&mut self) {
        let (left, right, bottom) = (self.left, self.right, self.bottom);
        let mut body = String::new();
        for tick in self.y_scale.ticks() {
            let y = self.y(tick);
            let _ = write!(
                body,
                "<line x1=\"{left:.1}\" x2=\"{right:.1}\" y1=\"{y:.1}\" y2=\"{y:.1}\" \
                 stroke=\"{GRID}\" stroke-width=\"1\"/>{}",
                label(
                    left - 12.,
                    y + 7.,
                    "end",
                    QUIET,
                    TICK_FONT,
                    &self.y_scale.label(tick, true)
                )
            );
        }
        let note = tr("刻度按数据自动定", "The ticks are set from the data");
        self.part(true, tr("纵轴", "Vertical axis"), note, &body);

        let base = match self.spec.kind {
            ChartKind::Bar => self.y(0.),
            _ => bottom,
        };
        let mut body = format!(
            "<line x1=\"{left:.1}\" x2=\"{right:.1}\" y1=\"{base:.1}\" y2=\"{base:.1}\" \
             stroke=\"{QUIET}\" stroke-width=\"1.5\"/>"
        );
        for (x, text) in self.x_ticks() {
            let y = bottom + TICK_FONT + 10.;
            if self.tilted {
                let _ = write!(
                    body,
                    "<g transform=\"translate({x:.1} {:.1}) rotate(-40)\">{}</g>",
                    bottom + 20.,
                    label(0., 0., "end", QUIET, TICK_FONT, &text)
                );
            } else {
                body.push_str(&label(x, y, "middle", QUIET, TICK_FONT, &text));
            }
        }
        self.part(true, tr("横轴", "Horizontal axis"), "", &body);
    }

    fn x_ticks(&self) -> Vec<(f64, String)> {
        let cell = |row: usize| &self.table.rows()[row][self.x];
        let Some(scale) = &self.x_scale else {
            // 太密时隔几个写一个。
            let every = (26. / self.slot()).ceil().max(1.) as usize;
            return (0..self.rows.len())
                .step_by(every)
                .map(|index| (self.x(index), shorten(cell(self.rows[index]))))
                .collect();
        };
        // 点不多时，直接把数据里的值当刻度，例如年份。
        if self.spec.kind == ChartKind::Line {
            let ticks: Vec<_> = (0..self.rows.len())
                .map(|index| (self.x(index), cell(self.rows[index]).clone()))
                .collect();
            let room = |pair: &[(f64, String)]| {
                let needed =
                    (text_width(&pair[0].1, TICK_FONT) + text_width(&pair[1].1, TICK_FONT)) / 2.;
                pair[1].0 - pair[0].0 > needed + 12.
            };
            if ticks.windows(2).all(room) {
                return ticks;
            }
        }
        let first = (scale.low / scale.step - 1e-9).ceil() * scale.step;
        let count = ((scale.high - first) / scale.step + 1e-9).floor() as usize;
        (0..=count)
            .map(|index| first + index as f64 * scale.step)
            .map(|tick| (self.x_at(scale, tick), scale.label(tick, false)))
            .collect()
    }

    /// 标题和两条轴的名称。这些不是数据，可以让 AI 改。
    fn draw_names(&mut self) {
        let middle = (self.left + self.right) / 2.;
        let spec = self.spec;
        if !spec.title.is_empty() {
            let text = label(WIDTH / 2., MARGIN + 28., "middle", INK, 28., &spec.title);
            self.part(false, tr("标题", "Title"), "", &text);
        }
        if !spec.x_label.is_empty() {
            let y = HEIGHT - MARGIN - 4.;
            let text = label(middle, y, "middle", INK, LABEL_FONT, &spec.x_label);
            self.part(false, tr("横轴名称", "Horizontal axis name"), "", &text);
        }
        if !spec.y_label.is_empty() {
            let y = (self.top + self.bottom) / 2.;
            let text = format!(
                "<g transform=\"translate({:.1} {y:.1}) rotate(-90)\">{}</g>",
                MARGIN + LABEL_FONT - 4.,
                label(0., 0., "middle", INK, LABEL_FONT, &spec.y_label)
            );
            self.part(false, tr("纵轴名称", "Vertical axis name"), "", &text);
        }
    }

    fn draw_legend(&mut self) {
        let mut body = String::new();
        let rows = legend_rows(&self.series, self.right - self.left);
        let mut y = self.top - 40. * rows.len() as f64;
        for row in rows {
            let mut x = self.left;
            for index in row {
                let series = &self.series[index];
                let key = match self.spec.kind {
                    ChartKind::Bar => format!(
                        "<rect x=\"{x:.1}\" y=\"{:.1}\" width=\"18\" height=\"18\" rx=\"3\" fill=\"{}\"/>",
                        y - 9.,
                        series.color
                    ),
                    _ => marker(series.marker, x + 9., y, 7., series.color),
                };
                body.push_str(&key);
                let text = shorten(series.name);
                body.push_str(&label(x + 28., y + 7., "start", INK, TICK_FONT, &text));
                x += legend_width(series.name);
            }
            y += 40.;
        }
        self.part(true, tr("图例", "Legend"), "", &body);
    }

    /// 一个数据的名字和注释，写明原来的数值和出处。
    fn describe(&self, series: &Series, index: usize, value: &Value) -> (String, String) {
        let row = self.rows[index];
        let x = &self.table.rows()[row][self.x];
        let title = match self.spec.kind {
            ChartKind::Scatter => format!("{} {x}", self.table.headers()[self.x]),
            _ => x.clone(),
        };
        let error = match &value.error {
            Some((_, text)) => format!(" ± {text}"),
            None => String::new(),
        };
        let source = self.table.source(row, series.column);
        let note = format!(
            "{}: {}{error}{}{source}{}",
            series.name,
            value.text,
            tr("（", " ("),
            tr("）", ")")
        );
        (title, note)
    }

    fn error_bar(&self, x: f64, value: &Value) -> String {
        let Some((error, _)) = value.error else {
            return String::new();
        };
        let (low, high) = (self.y(value.value - error), self.y(value.value + error));
        let (a, b) = (x - 8., x + 8.);
        format!(
            "<path d=\"M{x:.1} {low:.1}V{high:.1}M{a:.1} {low:.1}H{b:.1}M{a:.1} {high:.1}H{b:.1}\" \
             fill=\"none\" stroke=\"{INK}\" stroke-width=\"1.5\"/>"
        )
    }

    fn draw_bars(&mut self, series: &[Series]) {
        let slot = self.slot();
        let width = (slot * 0.76 / series.len() as f64).min(56.);
        let gap = if width > 8. { 2. } else { 0. };
        let group = width * series.len() as f64;
        // 每个数都写会很乱，只有一组而且放得下时才写。
        let widest = series
            .iter()
            .flat_map(|series| series.values.iter().flatten())
            .map(|value| text_width(&value.text, TICK_FONT))
            .fold(0., f64::max);
        let numbers = series.len() == 1 && widest < slot - 8.;
        let zero = self.y(0.);
        for index in 0..self.rows.len() {
            for (order, series) in series.iter().enumerate() {
                let Some(value) = &series.values[index] else {
                    continue;
                };
                let left = self.x(index) - group / 2. + order as f64 * width + gap / 2.;
                let wide = width - gap;
                let mut body = bar(left, zero, wide, self.y(value.value), series.color);
                let center = left + wide / 2.;
                body.push_str(&self.error_bar(center, value));
                if numbers {
                    let error = value.error.as_ref().map_or(0., |(error, _)| *error);
                    let y = match value.value < 0. {
                        true => self.y(value.value - error) + TICK_FONT + 4.,
                        false => self.y(value.value + error) - 8.,
                    };
                    body.push_str(&label(center, y, "middle", INK, TICK_FONT, &value.text));
                }
                let (title, note) = self.describe(series, index, value);
                self.part(true, &title, &note, &body);
            }
        }
    }

    fn draw_line(&mut self, series: &Series) {
        let mut path = String::new();
        let mut joined = false;
        for (index, value) in series.values.iter().enumerate() {
            // 空着的地方断开，不连过去。
            let Some(value) = value else {
                joined = false;
                continue;
            };
            let command = if joined { 'L' } else { 'M' };
            let (x, y) = (self.x(index), self.y(value.value));
            let _ = write!(path, "{command}{x:.1} {y:.1}");
            joined = true;
        }
        if path.is_empty() {
            return;
        }
        let body = format!(
            "<path d=\"{path}\" fill=\"none\" stroke=\"{}\" stroke-width=\"3\" \
             stroke-linejoin=\"round\" stroke-linecap=\"round\"/>",
            series.color
        );
        let note = tr(
            "按表格里的数据连成的线",
            "Line through the values in the table",
        );
        self.part(true, series.name, note, &body);
    }

    fn draw_points(&mut self, series: &[Series]) {
        let radius = match self.rows.len() {
            0..=60 => 6.,
            61..=300 => 4.5,
            _ => 3.,
        };
        for series in series {
            for (index, value) in series.values.iter().enumerate() {
                let Some(value) = value else { continue };
                let x = self.x(index);
                let body = format!(
                    "{}{}",
                    self.error_bar(x, value),
                    marker(series.marker, x, self.y(value.value), radius, series.color)
                );
                let (title, note) = self.describe(series, index, value);
                self.part(true, &title, &note, &body);
            }
        }
    }

    fn finish(self) -> String {
        let title = match self.spec.title.is_empty() {
            true => tr("数据图", "Chart"),
            false => &self.spec.title,
        };
        format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {WIDTH} {HEIGHT}\">\
             <title>{}</title>{}</svg>",
            escaped(title),
            self.out
        )
    }
}

pub fn label(x: f64, y: f64, anchor: &str, color: &str, size: f64, text: &str) -> String {
    format!(
        "<text x=\"{x:.1}\" y=\"{y:.1}\" font-family=\"sans-serif\" font-size=\"{size}\" \
         text-anchor=\"{anchor}\" fill=\"{color}\">{}</text>",
        escaped(text)
    )
}

/// 从零线长出来的柱子，只有顶端是圆角。
fn bar(x: f64, zero: f64, width: f64, tip: f64, color: &str) -> String {
    let round = 4f64.min(width / 2.).min((tip - zero).abs());
    let turn = if tip < zero { round } else { -round };
    let (right, a, b) = (x + width, x + round, x + width - round);
    format!(
        "<path d=\"M{x:.1} {zero:.1}V{:.1}Q{x:.1} {tip:.1} {a:.1} {tip:.1}H{b:.1}\
         Q{right:.1} {tip:.1} {right:.1} {:.1}V{zero:.1}Z\" fill=\"{color}\"/>",
        tip + turn,
        tip + turn
    )
}

/// 每组的形状也不同，印成黑白仍然分得清。
fn marker(kind: usize, x: f64, y: f64, r: f64, color: &str) -> String {
    let points = |points: &[(f64, f64)]| {
        let points: Vec<_> = points
            .iter()
            .map(|(dx, dy)| format!("{:.1},{:.1}", x + dx * r, y + dy * r))
            .collect();
        format!("<polygon points=\"{}\"", points.join(" "))
    };
    let shape = match kind % 4 {
        0 => format!("<circle cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"{r}\""),
        1 => points(&[(-0.9, -0.9), (0.9, -0.9), (0.9, 0.9), (-0.9, 0.9)]),
        2 => points(&[(0., -1.2), (1.15, 0.85), (-1.15, 0.85)]),
        _ => points(&[(0., -1.3), (1.3, 0.), (0., 1.3), (-1.3, 0.)]),
    };
    format!("{shape} fill=\"{color}\" stroke=\"#ffffff\" stroke-width=\"1.5\"/>")
}

fn legend_width(name: &str) -> f64 {
    text_width(&shorten(name), TICK_FONT) + 60.
}

fn legend_rows(series: &[Series], room: f64) -> Vec<Vec<usize>> {
    let mut rows = vec![Vec::new()];
    let mut used = 0.;
    for (index, series) in series.iter().enumerate() {
        let width = legend_width(series.name);
        if used + width > room && used > 0. {
            rows.push(Vec::new());
            used = 0.;
        }
        used += width;
        rows.last_mut().expect("至少有一行").push(index);
    }
    rows
}
