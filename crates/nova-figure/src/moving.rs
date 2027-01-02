//! 拖动一个部分，连着它的箭头一起动。

use std::{fmt::Write as _, str::FromStr};

use svgtypes::{PathParser, PathSegment, PointsParser, Transform};

use crate::{
    Area, Figure, Key,
    svg::{Element, Node},
};

/// 箭头的端点离框这么近，就算连着。箭头和框之间常留一点空。
const ATTACHED: f32 = 14.;

type Point = (f64, f64);

impl Figure {
    /// 把一个部分移动 `dx`、`dy`，`area` 是它现在的位置。按数据画的部分不能移动，
    /// 位置变了就和坐标轴对不上，返回 `false`。
    pub fn shift(&mut self, key: Key, area: Area, dx: f64, dy: f64) -> bool {
        if self.is_data(key) {
            return false;
        }
        let Some(around) = around(self.root(), key, Transform::default()) else {
            return false;
        };
        let Some((x, y)) = undo_linear(around, dx, dy) else {
            return false;
        };
        stretch_lines(self.root_mut(), key, area, (dx, dy), true);
        let Some(part) = self.root_mut().find_mut(key) else {
            return false;
        };
        let old = part.attr("transform").unwrap_or_default();
        let new = match old.parse::<Transform>() {
            // 连续拖动时合成一个，不越写越长。
            Ok(t) if (t.a, t.b, t.c, t.d) == (1., 0., 0., 1.) => {
                format!("translate({} {})", tidy(t.e + x), tidy(t.f + y))
            }
            _ => format!("translate({} {}) {old}", tidy(x), tidy(y)),
        };
        part.set_attr("transform", new.trim());
        true
    }
}

fn tidy(value: f64) -> f64 {
    (value * 100.).round() / 100.
}

/// 部分外面的各层一共做了什么变换。
fn around(element: &Element, key: Key, outer: Transform) -> Option<Transform> {
    if element.key == key {
        return Some(outer);
    }
    let own = element.attr("transform").unwrap_or_default();
    let own = Transform::from_str(own).unwrap_or_default();
    let inner = Transform {
        a: outer.a * own.a + outer.c * own.b,
        b: outer.b * own.a + outer.d * own.b,
        c: outer.a * own.c + outer.c * own.d,
        d: outer.b * own.c + outer.d * own.d,
        e: 0.,
        f: 0.,
    };
    element
        .elements()
        .find_map(|child| around(child, key, inner))
}

/// 外层放大或转过时，屏幕上的距离要换算成里面的距离。
fn undo_linear(t: Transform, dx: f64, dy: f64) -> Option<Point> {
    let size = t.a * t.d - t.b * t.c;
    (size.abs() > 1e-9).then(|| ((t.d * dx - t.c * dy) / size, (t.a * dy - t.b * dx) / size))
}

/// 只处理没有变换过的直线和折线，其余的留在原处，不乱改。
fn stretch_lines(element: &mut Element, moved: Key, area: Area, by: Point, top: bool) {
    if element.key == moved || element.is_definition() {
        return;
    }
    if !top && element.attr("transform").is_some() {
        return;
    }
    if let Some(mut points) = points(element)
        && element.attr("fill").is_none_or(|fill| fill == "none")
        && stretch(&mut points, area, by)
    {
        write_points(element, &points);
    }
    for child in &mut element.children {
        if let Node::Element(child) = child {
            stretch_lines(child, moved, area, by, false);
        }
    }
}

fn points(element: &Element) -> Option<Vec<Point>> {
    let number = |name| element.attr(name).unwrap_or("0").parse::<f64>().ok();
    let points = match element.name.as_str() {
        "line" => vec![
            (number("x1")?, number("y1")?),
            (number("x2")?, number("y2")?),
        ],
        "polyline" => PointsParser::from(element.attr("points")?).collect(),
        "path" => path_points(element.attr("d")?)?,
        _ => return None,
    };
    (points.len() >= 2 && points.first() != points.last()).then_some(points)
}

/// 一笔画成的折线。有曲线或分成几段的不算。
fn path_points(path: &str) -> Option<Vec<Point>> {
    let mut points: Vec<Point> = Vec::new();
    for segment in PathParser::from(path) {
        let (x, y) = points.last().copied().unwrap_or_default();
        let base = |abs: bool| if abs { (0., 0.) } else { (x, y) };
        let point = match segment.ok()? {
            PathSegment::MoveTo { abs, x, y } if points.is_empty() => {
                let base = base(abs);
                (base.0 + x, base.1 + y)
            }
            PathSegment::LineTo { abs, x, y } => {
                let base = base(abs);
                (base.0 + x, base.1 + y)
            }
            PathSegment::HorizontalLineTo { abs, x } => (base(abs).0 + x, y),
            PathSegment::VerticalLineTo { abs, y } => (x, base(abs).1 + y),
            _ => return None,
        };
        points.push(point);
    }
    Some(points)
}

/// 移动连着的那一头。横平竖直的折线保持横平竖直。
fn stretch(points: &mut [Point], area: Area, by: Point) -> bool {
    let attached = |point: Point| area.contains(point.0 as f32, point.1 as f32, ATTACHED);
    let (start, end) = (attached(points[0]), attached(points[points.len() - 1]));
    match (start, end) {
        (false, false) => return false,
        (true, true) => {
            for point in points.iter_mut() {
                *point = (point.0 + by.0, point.1 + by.1);
            }
            return true;
        }
        _ => {}
    }
    if end {
        points.reverse();
    }
    let (first, second) = (points[0], points[1]);
    points[0] = (first.0 + by.0, first.1 + by.1);
    if points.len() > 2 {
        if (first.0 - second.0).abs() < 0.01 {
            points[1].0 += by.0;
        } else if (first.1 - second.1).abs() < 0.01 {
            points[1].1 += by.1;
        }
        if let [start, turn, back, last] = points {
            // 中间拐弯的地方也按比例挪，框拖近了不会盖住它。
            let same = |a: f64, b: f64| (a - b).abs() < 0.01;
            let scaled = |old: f64, from: f64, to: f64, last: f64| {
                last + (old - last) * (to - last) / (from - last)
            };
            if same(start.1, turn.1)
                && same(turn.0, back.0)
                && same(back.1, last.1)
                && !same(first.0, last.0)
            {
                turn.0 = scaled(turn.0, first.0, start.0, last.0);
                back.0 = turn.0;
            } else if same(start.0, turn.0)
                && same(turn.1, back.1)
                && same(back.0, last.0)
                && !same(first.1, last.1)
            {
                turn.1 = scaled(turn.1, first.1, start.1, last.1);
                back.1 = turn.1;
            }
        }
    }
    if end {
        points.reverse();
    }
    true
}

fn write_points(element: &mut Element, points: &[Point]) {
    match element.name.as_str() {
        "line" => {
            let (from, to) = (points[0], points[1]);
            for (name, value) in [("x1", from.0), ("y1", from.1), ("x2", to.0), ("y2", to.1)] {
                element.set_attr(name, tidy(value).to_string());
            }
        }
        "polyline" => {
            let points: Vec<_> = points
                .iter()
                .map(|(x, y)| format!("{},{}", tidy(*x), tidy(*y)))
                .collect();
            element.set_attr("points", points.join(" "));
        }
        _ => {
            let mut path = String::new();
            for (index, (x, y)) in points.iter().enumerate() {
                let command = if index == 0 { 'M' } else { 'L' };
                let _ = write!(path, "{command}{} {}", tidy(*x), tidy(*y));
            }
            element.set_attr("d", path);
        }
    }
}
