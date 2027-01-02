//! 把零散的行按阅读顺序排好。

use crate::Line;

/// 同一行的放在一起，双栏的先读左栏。
pub fn text(mut lines: Vec<Line>) -> String {
    lines.sort_by(|a, b| a.top.total_cmp(&b.top));
    let mut text = String::new();
    for column in columns(lines) {
        for row in rows(column) {
            for (index, line) in row.iter().enumerate() {
                if index > 0 {
                    text.push('\t');
                }
                text.push_str(&line.text);
            }
            text.push('\n');
        }
    }
    text
}

/// 从上到下的一行行，每行从左到右。
fn rows(lines: Vec<Line>) -> Vec<Vec<Line>> {
    let mut rows: Vec<Vec<Line>> = Vec::new();
    let mut lines = lines;
    lines.sort_by(|a, b| (a.top + a.bottom).total_cmp(&(b.top + b.bottom)));
    for line in lines {
        let center = (line.top + line.bottom) / 2.;
        match rows.last_mut() {
            // 中线落在上一项的中间部分，就是同一行。
            Some(row) if same_row(&row[row.len() - 1], center) => row.push(line),
            _ => rows.push(vec![line]),
        }
    }
    for row in &mut rows {
        row.sort_by(|a, b| a.left.total_cmp(&b.left));
    }
    rows
}

fn same_row(line: &Line, center: f32) -> bool {
    let quarter = (line.bottom - line.top) / 4.;
    center < line.bottom - quarter && center > line.top + quarter
}

/// 双栏的文章分成几段，按先左后右排。表格也有竖着的空白，但它的格子填不满，以此区分。
fn columns(lines: Vec<Line>) -> Vec<Vec<Line>> {
    let left = lines.iter().map(|l| l.left).fold(f32::MAX, f32::min);
    let right = lines.iter().map(|l| l.right).fold(0., f32::max);
    let crossing = |x: f32| lines.iter().filter(|l| l.left < x && l.right > x).count();
    let gutter = (35..=65)
        .map(|percent| left + (right - left) * percent as f32 / 100.)
        .min_by_key(|x| crossing(*x));
    let Some(gutter) = gutter.filter(|x| crossing(*x) * 4 <= lines.len()) else {
        return vec![lines];
    };
    let full = |side: Vec<&Line>, width: f32| {
        let wide = side.iter().filter(|l| l.right - l.left > width * 0.7);
        side.len() >= 5 && wide.count() * 2 >= side.len()
    };
    let side = |is_left: bool| {
        let on_side = |l: &&Line| {
            if is_left {
                l.right <= gutter
            } else {
                l.left >= gutter
            }
        };
        lines.iter().filter(on_side).collect::<Vec<_>>()
    };
    if !full(side(true), gutter - left) || !full(side(false), right - gutter) {
        return vec![lines];
    }
    // 横跨两栏的标题和图注把页面分成上下几段。
    let mut groups = vec![Vec::new()];
    let (mut left, mut right) = (Vec::new(), Vec::new());
    for line in lines {
        if line.right <= gutter {
            left.push(line);
        } else if line.left >= gutter {
            right.push(line);
        } else {
            groups.extend([std::mem::take(&mut left), std::mem::take(&mut right)]);
            groups.push(vec![line]);
        }
    }
    groups.extend([left, right]);
    groups.retain(|group| !group.is_empty());
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, left: f32, top: f32, right: f32) -> Line {
        Line {
            text: text.into(),
            score: 1.,
            left,
            top,
            right,
            bottom: top + 20.,
        }
    }

    #[test]
    fn tables_stay_in_rows_and_articles_in_columns() {
        let table = (0..6).flat_map(|row| {
            let top = row as f32 * 30.;
            [
                line(&format!("b{row}"), 600., top + 3., 700.),
                line(&format!("a{row}"), 0., top, 100.),
            ]
        });
        assert!(text(table.collect()).starts_with("a0\tb0\na1\tb1\n"));

        let mut article = vec![line("标题", 100., 0., 900.)];
        for row in 0..5 {
            let top = 40. + row as f32 * 30.;
            article.push(line(&format!("左{row}"), 0., top, 480.));
            article.push(line(&format!("右{row}"), 520., top, 1000.));
        }
        assert_eq!(
            text(article),
            "标题\n左0\n左1\n左2\n左3\n左4\n右0\n右1\n右2\n右3\n右4\n"
        );
    }
}
