//! 饼图：每一块占多少由这里算，名字、数值和占比列在旁边。

use std::{f64::consts::TAU, fmt::Write as _};

use nova_core::tr;

use crate::{
    Figure, Table,
    chart::{
        COLORS, Chart, ChartError, ChartSpec, HEIGHT, INK, QUIET, WIDTH, escaped, label, shorten,
    },
    svg::DATA,
    table::number,
};

const CENTER: (f64, f64) = (400., 410.);
const RADIUS: f64 = 270.;
const LIST: f64 = 760.;
const ROW: f64 = 82.;

struct Slice {
    name: String,
    value: f64,
    /// 表格里原来的写法。合在一起的没有。
    text: String,
    source: String,
    color: &'static str,
}

/// 每个名字在表格里正好一行。
pub fn draw_pie(table: &Table, spec: &ChartSpec) -> Result<Chart, ChartError> {
    let find = |name: &str| {
        let column = table.column(name);
        column.ok_or_else(|| ChartError::NoColumn(name.into()))
    };
    let x = find(&spec.x)?;
    let [y] = spec.y.as_slice() else {
        return Err(ChartError::OnePie);
    };
    let y = find(y)?;
    if !table.is_numeric(y) {
        return Err(ChartError::NotNumbers(table.headers()[y].clone()));
    }
    let mut missing = 0;
    let mut slices = Vec::new();
    for (index, row) in table.rows().iter().enumerate() {
        let Some(value) = number(&row[y]) else {
            missing += 1;
            continue;
        };
        if value < 0. {
            return Err(ChartError::NoShare);
        }
        slices.push(Slice {
            name: row[x].clone(),
            value,
            text: row[y].clone(),
            source: table.source(index, y),
            color: "",
        });
    }
    let total: f64 = slices.iter().map(|slice| slice.value).sum();
    if total <= 0. {
        return Err(ChartError::NoShare);
    }
    slices.sort_by(|a, b| b.value.total_cmp(&a.value));
    for (slice, color) in slices.iter_mut().zip(COLORS) {
        slice.color = color;
    }
    let mut note = None;
    if slices.len() > COLORS.len() {
        // 太小的几块挤在一起看不清，合成一块，并且写明合了几项。
        let small = slices.split_off(COLORS.len() - 1);
        let count = small.len().to_string();
        let value = small.iter().map(|slice| slice.value).sum();
        slices.push(Slice {
            name: tr("其他 {n} 项", "{n} others").replace("{n}", &count),
            value,
            text: String::new(),
            source: tr("表格里最小的 {n} 项相加", "the {n} smallest added up")
                .replace("{n}", &count),
            color: "#a3a3a3",
        });
        let text = tr(
            "最小的 {n} 项合成了“其他”",
            "The {n} smallest are shown together as others",
        );
        note = Some(text.replace("{n}", &count));
    }

    let mut out = String::new();
    if !spec.title.is_empty() {
        let text = label(WIDTH / 2., 68., "middle", INK, 28., &spec.title);
        let _ = write!(out, "<g><title>{}</title>{text}</g>", tr("标题", "Title"));
    }
    let header = &table.headers()[y];
    let mut from = 0.;
    let mut row = CENTER.1 - ROW * (slices.len() as f64 - 1.) / 2.;
    for slice in &slices {
        let share = slice.value / total;
        let percent = format!("{:.1}%", share * 100.);
        let (body_color, mut body) = (slice.color, String::new());
        if share > 0. {
            body = sector(from, from + share, body_color);
        }
        from += share;
        let _ = write!(
            body,
            "<rect x=\"{LIST:.1}\" y=\"{:.1}\" width=\"20\" height=\"20\" rx=\"3\" fill=\"{body_color}\"/>",
            row - 19.
        );
        body.push_str(&label(
            LIST + 34.,
            row,
            "start",
            INK,
            27.,
            &shorten(&slice.name),
        ));
        let detail = match slice.text.as_str() {
            "" => percent.clone(),
            text => format!("{percent} · {text}"),
        };
        body.push_str(&label(LIST + 34., row + 31., "start", QUIET, 23., &detail));
        row += ROW;
        let shown = match slice.text.as_str() {
            "" => String::new(),
            text => format!("{text}, "),
        };
        let about = format!("{header}: {shown}{percent}");
        let about = format!("{about}{}{}{}", tr("（", " ("), slice.source, tr("）", ")"));
        let _ = write!(
            out,
            "<g {DATA}=\"data\"><title>{}</title><desc>{}</desc>{body}</g>",
            escaped(&slice.name),
            escaped(&about)
        );
    }
    let title = match spec.title.is_empty() {
        true => tr("数据图", "Chart"),
        false => &spec.title,
    };
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {WIDTH} {HEIGHT}\">\
         <title>{}</title>{out}</svg>",
        escaped(title)
    );
    Ok(Chart {
        figure: Figure::parse(&svg).expect("程序写出的图一定读得回来"),
        missing,
        note,
    })
}

/// 从顶上开始顺时针的一块。`from` 和 `to` 是占整圈的比例。
fn sector(from: f64, to: f64, color: &str) -> String {
    let (x, y) = CENTER;
    if to - from > 0.9999 {
        return format!("<circle cx=\"{x}\" cy=\"{y}\" r=\"{RADIUS}\" fill=\"{color}\"/>");
    }
    let at = |part: f64| {
        let angle = part * TAU;
        (x + RADIUS * angle.sin(), y - RADIUS * angle.cos())
    };
    let ((ax, ay), (bx, by)) = (at(from), at(to));
    let large = i32::from(to - from > 0.5);
    format!(
        "<path d=\"M{x} {y}L{ax:.2} {ay:.2}A{RADIUS} {RADIUS} 0 {large} 1 {bx:.2} {by:.2}Z\" \
         fill=\"{color}\" stroke=\"#ffffff\" stroke-width=\"2\"/>"
    )
}
