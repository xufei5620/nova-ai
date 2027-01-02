//! 在本机对表格的全部行筛选、分组和计算。模型自己数行、做加法会出错。

use std::{cmp::Ordering, collections::HashMap, fmt::Write as _};

use serde_json::{Value, json};

use crate::files::fold;

pub const OPERATORS: [&str; 10] = [
    "=",
    "!=",
    ">",
    ">=",
    "<",
    "<=",
    "contains",
    "not_contains",
    "empty",
    "not_empty",
];
pub const CALCULATIONS: [&str; 6] = ["sum", "average", "min", "max", "count", "count_distinct"];
const MAX_ROWS: u64 = 500;
/// 返回的内容最多这么长。
const MAX_OUTPUT: usize = 40 * 1024;
/// 一张工作表的列名最多写这么长。
const MAX_COLUMNS: usize = 2000;
/// 在前这么多行里找列名。
const HEADER_ROWS: usize = 20;
const TOTALS: [&str; 7] = ["合计", "总计", "小计", "累计", "total", "subtotal", "小計"];

type Row<'a> = (u32, Vec<&'a str>);

/// 一张工作表。列从 0 开始。
struct Table<'a> {
    titles: Vec<&'a str>,
    /// 标题的行号，0 表示没有标题。
    header: u32,
    rows: Vec<Row<'a>>,
}

struct Filter<'a> {
    column: usize,
    op: &'a str,
    value: String,
}

/// 按哪一列分组，日期可以按年、季度、月或日。
struct Group {
    column: usize,
    part: Option<DatePart>,
}

#[derive(Clone, Copy)]
enum DatePart {
    Year,
    Quarter,
    Month,
    Day,
}

struct Calculation<'a> {
    op: &'a str,
    column: Option<usize>,
    times: Option<usize>,
    label: String,
}

pub fn query(lines: &[&str], arguments: &Value) -> Result<String, String> {
    let table = Table::find(lines, arguments)?;
    let mut filters = Vec::new();
    for filter in list(arguments, "filters").filter(|filter| *filter != &json!({})) {
        filters.push(Filter {
            column: table.column(&filter["column"])?,
            op: known(&filter["op"], &OPERATORS)?,
            value: plain(&filter["value"]),
        });
    }
    let any = arguments["match_any"] == true;
    let keep = |row: &&Row| {
        let mut results = filters.iter().map(|filter| filter.accepts(&row.1));
        filters.is_empty()
            || if any {
                results.any(|ok| ok)
            } else {
                results.all(|ok| ok)
            }
    };
    let rows: Vec<_> = table.rows.iter().filter(keep).collect();
    let mut out = format!(
        "{}\nChecked all {} rows; {} matched.\n",
        table.columns(),
        table.rows.len(),
        rows.len()
    );
    let totals: Vec<_> = rows.iter().filter(|row| is_total(row)).collect();
    if !totals.is_empty() {
        let numbers: Vec<_> = totals
            .iter()
            .take(10)
            .map(|row| row.0.to_string())
            .collect();
        let _ = writeln!(
            out,
            "Warning: {} matched rows look like totals (rows {}). Exclude them with a filter if \
             they would be counted twice.",
            totals.len(),
            numbers.join(", ")
        );
    }
    let limit = arguments["limit"].as_u64().filter(|limit| *limit > 0);
    let limit = limit.unwrap_or(50).min(MAX_ROWS) as usize;
    let calculations = table.calculations(arguments)?;
    let (titles, mut results) = if calculations.is_empty() && arguments["group_by"].is_null() {
        table.select(&rows, arguments)?
    } else {
        table.calculate(&rows, arguments, &calculations, &mut out)?
    };
    if let Some(sort) = arguments["sort_by"].as_str() {
        let same = |title: &String| fold(title) == fold(sort.trim());
        let index = match titles.iter().position(same) {
            Some(index) => index,
            None => {
                let column = table.column(&arguments["sort_by"])?;
                let title = table.title(column);
                let inside = format!("({title}");
                let same = |other: &String| *other == title || other.contains(&inside);
                let index = titles.iter().position(same);
                index.ok_or_else(|| {
                    format!("cannot sort by {sort}; results have: {}", titles.join(", "))
                })?
            }
        };
        results.sort_by(|a, b| compare(&a[index], &b[index]));
        if arguments["descending"] == true {
            results.reverse();
        }
    }
    let _ = writeln!(out, "{}", titles.join("\t"));
    let mut shown = 0;
    for result in results.iter().take(limit) {
        if out.len() > MAX_OUTPUT {
            break;
        }
        let _ = writeln!(out, "{}", result.join("\t"));
        shown += 1;
    }
    if shown < results.len() {
        let _ = writeln!(out, "[{shown} of {} results shown]", results.len());
    }
    Ok(out)
}

/// 各张工作表的列，写在文件开头给模型看。
pub fn overview(lines: &[&str]) -> String {
    let mut text = String::from(
        "In each line below the first number is the row number, not a column; column A comes after it.\n",
    );
    for (name, rows) in sheets(lines) {
        let count = rows.len();
        if let Ok(table) = Table::new(rows, None) {
            let mut columns = table.columns();
            columns.truncate(columns.floor_char_boundary(MAX_COLUMNS));
            let _ = writeln!(text, "Sheet {name}, {count} rows. {columns}");
        }
    }
    text
}

fn sheets<'a>(lines: &[&'a str]) -> Vec<(&'a str, Vec<Row<'a>>)> {
    let mut sheets: Vec<(&str, Vec<Row>)> = Vec::new();
    for line in lines {
        if let Some(name) = sheet_name(line) {
            sheets.push((name, Vec::new()));
        } else if let (Some(row), Some((_, rows))) = (cells(line), sheets.last_mut()) {
            rows.push(row);
        }
    }
    sheets
}

/// 标题在哪一行。第一行常常是只占一格的大标题；有的表格一上来就是数据。
fn find_header(rows: &[Row]) -> Option<usize> {
    let filled = |row: &Row| row.1.iter().filter(|cell| !cell.is_empty()).count();
    let top = || rows.iter().take(HEADER_ROWS);
    let widest = top().map(filled).max().unwrap_or(0);
    let header = top().position(|row| filled(row) * 5 >= widest * 3)?;
    let is_data = |cell: &&str| {
        let year = |value: f64| value.fract() == 0. && (1900. ..=2100.).contains(&value);
        date(cell).is_some_and(|_| cell.len() > 7) || number(cell).is_some_and(|n| !year(n))
    };
    let data = rows[header].1.iter().any(is_data);
    (!data).then_some(header)
}

impl<'a> Table<'a> {
    fn find(lines: &[&'a str], arguments: &Value) -> Result<Self, String> {
        let mut sheets = sheets(lines);
        let names: Vec<_> = sheets.iter().map(|(name, _)| *name).collect();
        let wanted = arguments["sheet"].as_str().map(fold);
        let index = match &wanted {
            Some(wanted) => names.iter().position(|name| fold(name) == *wanted),
            None if names.len() == 1 => Some(0),
            None => None,
        };
        let index = index.ok_or_else(|| format!("choose a sheet: {}", names.join(", ")))?;
        let rows = sheets.swap_remove(index).1;
        let header = arguments["header_row"].as_u64().filter(|row| *row > 0);
        let header = if arguments["no_titles"] == true {
            Some(0)
        } else {
            header
        };
        Self::new(rows, header)
    }

    /// `header` 是标题的行号，0 表示没有标题。
    fn new(mut rows: Vec<Row<'a>>, header: Option<u64>) -> Result<Self, String> {
        let header = match header {
            Some(0) => None,
            Some(number) => {
                let found = rows.iter().position(|row| u64::from(row.0) == number);
                Some(found.ok_or("no such header_row")?)
            }
            None => find_header(&rows),
        };
        let (titles, number) = match header {
            Some(header) => (rows[header].1.clone(), rows[header].0),
            None => (Vec::new(), 0),
        };
        rows.drain(..header.map_or(0, |header| header + 1));
        Ok(Self {
            titles,
            header: number,
            rows,
        })
    }

    /// 每一列的字母和标题。模型容易把行号当成第一列。
    fn columns(&self) -> String {
        let top = self.rows.iter().take(HEADER_ROWS);
        let widest = top.map(|row| row.1.len()).max().unwrap_or(0);
        let column = |column: usize| match self.titles.get(column) {
            Some(title) if !title.is_empty() => format!("{}={title}", name(column)),
            _ => name(column),
        };
        let columns: Vec<_> = (0..widest.max(self.titles.len())).map(column).collect();
        let source = match self.header {
            0 => "no title row".to_string(),
            row => format!("titles from row {row}"),
        };
        format!("Columns ({source}): {}", columns.join(", "))
    }

    /// 按列名或字母找到一列。
    fn column(&self, name: &Value) -> Result<usize, String> {
        let name = plain(name);
        let wanted = fold(name.trim());
        let found = self.titles.iter().position(|title| fold(title) == wanted);
        found.or_else(|| letter(&name)).ok_or_else(|| {
            let titles = (0..self.titles.len()).map(|column| self.title(column));
            let titles: Vec<_> = titles.collect();
            format!("no column {name:?}. Columns: {}", titles.join(", "))
        })
    }

    fn title(&self, column: usize) -> String {
        match self.titles.get(column) {
            Some(title) if !title.is_empty() => (*title).into(),
            _ => name(column),
        }
    }

    fn calculations<'b>(&self, arguments: &'b Value) -> Result<Vec<Calculation<'b>>, String> {
        let mut calculations = Vec::new();
        for value in list(arguments, "calculations") {
            let op = known(&value["op"], &CALCULATIONS)?;
            let optional = |key: &str| match &value[key] {
                Value::Null => Ok(None),
                column => self.column(column).map(Some),
            };
            let (column, times) = (optional("column")?, optional("times")?);
            if column.is_none() && op != "count" {
                return Err(format!("{op} needs a column"));
            }
            let title = column.map_or("rows".into(), |column| self.title(column));
            let times_title = times.map(|column| format!("*{}", self.title(column)));
            let label = format!("{op}({title}{})", times_title.unwrap_or_default());
            calculations.push(Calculation {
                op,
                column,
                times,
                label,
            });
        }
        Ok(calculations)
    }

    fn select(
        &self,
        rows: &[&Row],
        arguments: &Value,
    ) -> Result<(Vec<String>, Vec<Vec<String>>), String> {
        let mut columns = Vec::new();
        for column in list(arguments, "columns") {
            columns.push(self.column(column)?);
        }
        if columns.is_empty() {
            let widest = rows.iter().map(|row| row.1.len()).max().unwrap_or(0);
            columns = (0..widest.max(self.titles.len())).collect();
        }
        let mut titles = vec!["row".to_string()];
        titles.extend(columns.iter().map(|column| self.title(*column)));
        let result = |row: &&Row| {
            let cells = columns
                .iter()
                .map(|column| cell(&row.1, *column).to_string());
            std::iter::once(row.0.to_string()).chain(cells).collect()
        };
        Ok((titles, rows.iter().map(result).collect()))
    }

    fn calculate(
        &self,
        rows: &[&Row],
        arguments: &Value,
        calculations: &[Calculation],
        out: &mut String,
    ) -> Result<(Vec<String>, Vec<Vec<String>>), String> {
        let mut groups = Vec::new();
        for group in list(arguments, "group_by") {
            let part = match group["part"].as_str() {
                Some("year") => Some(DatePart::Year),
                Some("quarter") => Some(DatePart::Quarter),
                Some("month") => Some(DatePart::Month),
                Some("day") => Some(DatePart::Day),
                _ => None,
            };
            // 有的模型直接给列名。
            let column = if group.is_string() {
                group
            } else {
                &group["column"]
            };
            groups.push(Group {
                column: self.column(column)?,
                part,
            });
        }
        let mut order: Vec<Vec<String>> = Vec::new();
        let mut members: HashMap<Vec<String>, Vec<&Row>> = HashMap::new();
        for row in rows {
            let key: Vec<_> = groups.iter().map(|group| group.key(&row.1)).collect();
            let entry = members.entry(key.clone()).or_insert_with(|| {
                order.push(key);
                Vec::new()
            });
            entry.push(row);
        }
        if groups.is_empty() && order.is_empty() {
            order.push(Vec::new());
        }
        order.sort_by(|a, b| {
            let pairs = a.iter().zip(b);
            let mut orders = pairs.map(|(a, b)| compare(a, b));
            orders
                .find(|order| order.is_ne())
                .unwrap_or(Ordering::Equal)
        });
        let mut titles: Vec<_> = groups
            .iter()
            .map(|group| self.title(group.column))
            .collect();
        titles.extend(
            calculations
                .iter()
                .map(|calculation| calculation.label.clone()),
        );
        if calculations.is_empty() {
            titles.push("count(rows)".into());
        }
        let mut skipped: Vec<Vec<u32>> = vec![Vec::new(); calculations.len()];
        let mut results = Vec::new();
        for key in order {
            let rows = members.remove(&key).unwrap_or_default();
            let mut result = key;
            for (calculation, skipped) in calculations.iter().zip(&mut skipped) {
                result.push(calculation.run(&rows, skipped));
            }
            if calculations.is_empty() {
                result.push(rows.len().to_string());
            }
            results.push(result);
        }
        for (calculation, skipped) in calculations.iter().zip(skipped) {
            if !skipped.is_empty() {
                let numbers: Vec<_> = skipped.iter().take(10).map(u32::to_string).collect();
                let _ = writeln!(
                    out,
                    "Warning: {} left out {} rows whose cells are not numbers (rows {}).",
                    calculation.label,
                    skipped.len(),
                    numbers.join(", ")
                );
            }
        }
        Ok((titles, results))
    }
}

impl Filter<'_> {
    fn accepts(&self, row: &[&str]) -> bool {
        let cell = cell(row, self.column).trim();
        let order = || compare(cell, self.value.trim());
        // 空格子不算小于任何数。
        let filled = !cell.is_empty();
        match self.op {
            "=" => order().is_eq(),
            "!=" => order().is_ne(),
            ">" => filled && order().is_gt(),
            ">=" => filled && order().is_ge(),
            "<" => filled && order().is_lt(),
            "<=" => filled && order().is_le(),
            "contains" => fold(cell).contains(&fold(&self.value)),
            "not_contains" => !fold(cell).contains(&fold(&self.value)),
            "empty" => !filled,
            _ => filled,
        }
    }
}

impl Group {
    fn key(&self, row: &[&str]) -> String {
        let cell = cell(row, self.column).trim();
        match date(cell).zip(self.part) {
            Some(([year, month, day], part)) => match part {
                DatePart::Year => year.to_string(),
                DatePart::Quarter => format!("{year} Q{}", month.div_ceil(3)),
                DatePart::Month => format!("{year}-{month:02}"),
                DatePart::Day => format!("{year}-{month:02}-{day:02}"),
            },
            _ => cell.into(),
        }
    }
}

impl Calculation<'_> {
    fn run(&self, rows: &[&Row], skipped: &mut Vec<u32>) -> String {
        let Some(column) = self.column else {
            return rows.len().to_string();
        };
        let cells = rows.iter().map(|row| (row, cell(&row.1, column).trim()));
        let cells = cells.filter(|(_, cell)| !cell.is_empty());
        match self.op {
            "count" => return cells.count().to_string(),
            "count_distinct" => {
                let distinct: std::collections::HashSet<_> = cells.map(|(_, cell)| cell).collect();
                return distinct.len().to_string();
            }
            // 日期也能比大小。
            "min" | "max" if self.times.is_none() => {
                let cells: Vec<_> = cells.collect();
                let dates = cells.iter().filter(|(_, cell)| date(cell).is_some());
                if dates.count() * 2 > cells.len() {
                    let dates = cells.iter().map(|(_, cell)| *cell);
                    let dates = dates.filter(|cell| date(cell).is_some());
                    let best = match self.op {
                        "min" => dates.min_by(|a, b| compare(a, b)),
                        _ => dates.max_by(|a, b| compare(a, b)),
                    };
                    return best.unwrap_or_default().into();
                }
            }
            _ => {}
        }
        let cells = rows.iter().map(|row| (row, cell(&row.1, column).trim()));
        let (mut numbers, before) = (Vec::new(), skipped.len());
        for (row, text) in cells.filter(|(_, cell)| !cell.is_empty()) {
            let times = match self.times {
                Some(times) => number(cell(&row.1, times)),
                None => Some(1.),
            };
            match number(text).zip(times) {
                Some((value, times)) => numbers.push(value * times),
                None => skipped.push(row.0),
            }
        }
        if numbers.is_empty() {
            return if skipped.len() > before {
                "no numbers"
            } else {
                ""
            }
            .into();
        }
        show(match self.op {
            "sum" => sum(&numbers),
            "average" => sum(&numbers) / numbers.len() as f64,
            "min" => numbers.iter().copied().fold(f64::INFINITY, f64::min),
            _ => numbers.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        })
    }
}

/// 补偿求和，几万个小数加起来也不会偏。
fn sum(numbers: &[f64]) -> f64 {
    let (mut total, mut lost) = (0f64, 0f64);
    for value in numbers {
        let next = total + value;
        lost += if total.abs() >= value.abs() {
            (total - next) + value
        } else {
            (value - next) + total
        };
        total = next;
    }
    total + lost
}

/// 去掉二进制小数带来的尾数。
fn show(value: f64) -> String {
    let rounded: f64 = format!("{value:.13e}").parse().unwrap_or(value);
    rounded.to_string()
}

fn sheet_name(line: &str) -> Option<&str> {
    let line = ["[工作表: ", "[Sheet: "]
        .iter()
        .find_map(|start| line.strip_prefix(start))?;
    Some(line.rsplit_once(']')?.0)
}

/// 拆开一行。隔得很远的单元格写成 `AZ7=值`。
fn cells(line: &str) -> Option<Row<'_>> {
    let mut parts = line.split('\t');
    let row: u32 = parts.next()?.parse().ok()?;
    let mut cells = Vec::new();
    for part in parts {
        let far = part.split_once('=').and_then(|(place, value)| {
            let column = letter(place.strip_suffix(&row.to_string())?)?;
            (column > cells.len() + 20 && column < 20_000).then_some((column, value))
        });
        match far {
            Some((column, value)) => {
                cells.resize(column, "");
                cells.push(value);
            }
            None => cells.push(part),
        }
    }
    Some((row, cells))
}

fn cell<'a>(row: &[&'a str], column: usize) -> &'a str {
    row.get(column).copied().unwrap_or_default()
}

/// `A` 是 0，`AA` 是 26。
fn letter(name: &str) -> Option<usize> {
    let name = name.trim();
    if name.is_empty() || name.len() > 3 || !name.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let value = name.bytes().fold(0, |value, letter| {
        value * 26 + usize::from(letter.to_ascii_uppercase() - b'A') + 1
    });
    Some(value - 1)
}

fn name(mut column: usize) -> String {
    let mut name = String::new();
    loop {
        name.insert(0, char::from(b'A' + (column % 26) as u8));
        if column < 26 {
            return name;
        }
        column = column / 26 - 1;
    }
}

/// 认得 `5,800`、`¥1,200.50`、`25%`、`(300)` 和全角数字。
fn number(text: &str) -> Option<f64> {
    let text = fold(text);
    let text = text.trim();
    let (text, sign) = match text.strip_prefix('(').and_then(|t| t.strip_suffix(')')) {
        Some(inner) => (inner, -1.),
        None => (text, 1.),
    };
    let (text, scale) = match text.strip_suffix('%') {
        Some(text) => (text, 0.01),
        None => (text, 1.),
    };
    let currency = |c: char| matches!(c, '¥' | '￥' | '$' | '€' | '£' | '₩' | '元' | '円' | ' ');
    let text = text.trim_matches(currency).replace(',', "");
    let digits = text
        .trim_start_matches(['-', '+'])
        .trim_start_matches(currency);
    // `inf` 和 `nan` 是文字，不是数。
    if !digits.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
        return None;
    }
    let minus = if text.starts_with('-') { -1. } else { 1. };
    Some(digits.parse::<f64>().ok()? * sign * scale * minus)
}

/// 年、月、日，后面可以有时间。认得 `2026-01-14`、`2026/1/4` 和 `2026年1月4日`。
fn date(text: &str) -> Option<[u32; 3]> {
    if !text.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let mut parts = text.split(|c: char| !c.is_ascii_digit());
    let (year, month) = (parts.next()?, parts.next()?);
    if year.len() != 4 || !text[4..].starts_with(['-', '/', '.', '年']) {
        return None;
    }
    let (year, month) = (year.parse().ok()?, month.parse().ok()?);
    let day = parts.next().and_then(|day| day.parse().ok());
    // `2026.5` 更可能是数。
    if day.is_none() && text[4..].starts_with('.') {
        return None;
    }
    let day = day.unwrap_or(1);
    ((1..=12).contains(&month) && (1..=31).contains(&day)).then_some([year, month, day])
}

/// 都是数就按数比，都是日期就按日期比，否则按文字比。
fn compare(a: &str, b: &str) -> Ordering {
    if let (Some(x), Some(y)) = (date(a), date(b)) {
        let time = |text: &str| {
            let time = text.split_once([' ', 'T']).map(|(_, time)| time.trim());
            time.unwrap_or_default().to_string()
        };
        return x.cmp(&y).then_with(|| time(a).cmp(&time(b)));
    }
    if let (Some(x), Some(y)) = (number(a), number(b)) {
        return x.total_cmp(&y);
    }
    fold(a).cmp(&fold(b))
}

fn is_total(row: &Row) -> bool {
    row.1.iter().take(3).any(|cell| {
        let cell = fold(cell).replace([' ', ':', '：'], "");
        TOTALS.contains(&cell.as_str())
    })
}

fn list<'a>(arguments: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    arguments[key].as_array().into_iter().flatten()
}

fn known<'a>(value: &'a Value, allowed: &[&str]) -> Result<&'a str, String> {
    let value = value.as_str().unwrap_or_default();
    match allowed.contains(&value) {
        true => Ok(value),
        false => Err(format!("op must be one of: {}", allowed.join(", "))),
    }
}

fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHEET: &str = "[工作表: 账]\n1\t2026 年账目\n2\t日期\t项目\t金额\t数量\n\
        3\t2026-01-05\t房租\t5,800\t1\n4\t2026-01-20\t水费\t0.1\t3\n\
        5\t2026-02-01\t房租\t¥5,800\t2\n6\t2026/2/3\t水费\t0.2\n7\t2026-02-09\t水费\t待定\t1\n\
        8\t合计\t\t11600.3\n\n[工作表: 空（隐藏）]\n1\tA\n";

    fn run(mut arguments: Value) -> Result<String, String> {
        arguments["sheet"] = "账".into();
        query(&SHEET.lines().collect::<Vec<_>>(), &arguments)
    }

    fn rows(arguments: Value) -> Vec<String> {
        let result = run(arguments).unwrap();
        let rows = result.lines().filter(|line| !line.starts_with("Warning"));
        rows.skip(3).map(Into::into).collect()
    }

    #[test]
    fn adds_up_groups() {
        let arguments = json!({
            "filters": [{ "column": "日期", "op": "!=", "value": "合计" }],
            "group_by": [{ "column": "日期", "part": "month" }, { "column": "B" }],
            "calculations": [{ "op": "sum", "column": "金额" }, { "op": "count" }],
        });
        let result = run(arguments.clone()).unwrap();
        assert!(
            result.contains("\nChecked all 6 rows; 5 matched.\n"),
            "{result}"
        );
        assert!(result.contains("left out 1 rows whose cells are not numbers (rows 7)"));
        assert_eq!(
            rows(arguments),
            [
                "2026-01\t房租\t5800\t1",
                "2026-01\t水费\t0.1\t1",
                "2026-02\t房租\t5800\t1",
                "2026-02\t水费\t0.2\t2",
            ]
        );
    }

    #[test]
    fn multiplies_sorts_and_selects() {
        let arguments = json!({
            "filters": [{ "column": "项目", "op": "=", "value": "房租" }],
            "calculations": [{ "op": "sum", "column": "金额", "times": "数量" }],
        });
        assert_eq!(rows(arguments), ["17400"]);
        let arguments = json!({
            "group_by": [{ "column": "日期", "part": "quarter" }],
            "calculations": [{ "op": "max", "column": "金额" }],
        });
        assert_eq!(rows(arguments), ["2026 Q1\t5800", "合计\t11600.3"]);
        let arguments = json!({
            "filters": [{ "column": "日期", "op": ">=", "value": "2026-02-01" }, { "column": "C", "op": "<", "value": 6000 }],
            "columns": ["金额"], "sort_by": "金额", "descending": true, "limit": 1,
        });
        assert_eq!(rows(arguments), ["5\t¥5,800", "[1 of 2 results shown]"]);
    }

    #[test]
    fn warns_about_totals_and_bad_columns() {
        let result = run(json!({ "calculations": [{ "op": "max", "column": "日期" }] })).unwrap();
        assert!(result.contains("look like totals (rows 8)") && result.ends_with("2026-02-09\n"));
        let error = run(json!({ "columns": ["不存在"] })).unwrap_err();
        assert!(error.contains("日期, 项目, 金额, 数量"), "{error}");
        assert!(query(&SHEET.lines().collect::<Vec<_>>(), &json!({})).is_err());
    }

    #[test]
    fn finds_titles_only_when_there_are_any() {
        let titled = SHEET.lines().collect::<Vec<_>>();
        let text = overview(&titled);
        assert!(
            text.contains("Columns (titles from row 2): A=日期, B=项目"),
            "{text}"
        );
        let bare = [
            "[工作表: 账]",
            "1\t2026-01-01\t房租\t0",
            "2\t2026-01-02\t房租\t3.5",
        ];
        assert!(overview(&bare).ends_with("Columns (no title row): A, B, C\n"));
        let sum = json!({ "calculations": [{ "op": "sum", "column": "C" }, { "op": "count" }] });
        assert!(query(&bare, &sum).unwrap().ends_with("\n3.5\t2\n"));
        let years = ["[工作表: 账]", "1\t项目\t2024\t2025", "2\t房租\t5\t6"];
        assert!(overview(&years).contains("B=2024"));
    }

    #[test]
    fn reads_numbers_and_far_cells() {
        for (text, value) in [
            ("25%", 0.25),
            ("(300)", -300.),
            ("-¥1,200.5", -1200.5),
            ("１２", 12.),
        ] {
            assert_eq!(number(text), Some(value), "{text}");
        }
        for text in ["inf", "房", "2026-01-01", ""] {
            assert_eq!(number(text), None, "{text}");
        }
        let (row, cells) = cells("7\ta\tAZ7=x").unwrap();
        assert_eq!((row, cells.len(), cells[51]), (7, 52, "x"));
    }
}
