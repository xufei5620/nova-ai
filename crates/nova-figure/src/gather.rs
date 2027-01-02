//! 画图之前挑行、分组和合并。怎么合并由要求决定，数由这里算，并且写明是怎么算的。

use std::collections::HashMap;

use nova_core::tr;

use crate::{
    Table,
    chart::{ChartError, ChartKind, ChartSpec, Combine},
    table::{is_missing, line, number},
};

const MAX_GROUPS: usize = 8;

pub struct Gathered {
    pub table: Table,
    pub spec: ChartSpec,
    /// 原来的表格里有几格该是数却空着。只挑了行时由画图的一步来数。
    pub missing: Option<usize>,
    pub note: String,
}

/// 一格里合在一起的数。
#[derive(Default)]
struct Cell {
    /// 数值、原来的写法、行号。
    values: Vec<(f64, String, u64)>,
    error: String,
}

pub fn gather(table: &Table, spec: &ChartSpec) -> Result<Option<Gathered>, ChartError> {
    let find = |name: &str| {
        let column = table.column(name);
        column.ok_or_else(|| ChartError::NoColumn(name.into()))
    };
    let split = spec
        .series
        .as_deref()
        .filter(|name| !name.trim().is_empty());
    let only = spec.only.iter().filter(|(_, values)| !values.is_empty());
    let only: Vec<(usize, &Vec<String>)> = only
        .map(|(name, values)| Ok((find(name)?, values)))
        .collect::<Result<_, _>>()?;
    if split.is_none() && spec.combine.is_none() && only.is_empty() {
        return Ok(None);
    }
    let mut notes = Vec::new();
    for (column, values) in &only {
        let text = tr(
            "只画了“{column}”是{values}的行",
            "Only rows where “{column}” is {values}",
        );
        let text = text.replace("{column}", &table.headers()[*column]);
        notes.push(text.replace("{values}", &values.join(tr("、", ", "))));
    }
    let table = table.keep(|row| {
        let matches = |(column, values): &(usize, &Vec<String>)| {
            values
                .iter()
                .any(|value| value.trim() == row[*column].trim())
        };
        only.iter().all(matches)
    });
    if table.rows().is_empty() {
        return Err(ChartError::NoRows);
    }
    let plain = |spec: ChartSpec| ChartSpec {
        series: None,
        combine: None,
        only: Default::default(),
        ..spec
    };
    let separator = tr("；", "; ");
    if split.is_none() && spec.combine.is_none() {
        return Ok(Some(Gathered {
            table,
            spec: plain(spec.clone()),
            missing: None,
            note: notes.join(separator),
        }));
    }

    let x = find(&spec.x)?;
    let split = split.map(find).transpose()?;
    let counting = spec.combine == Some(Combine::Count);
    let mut columns = Vec::new();
    if !counting {
        for name in &spec.y {
            let column = find(name)?;
            if !table.is_numeric(column) {
                return Err(ChartError::NotNumbers(name.clone()));
            }
            columns.push(column);
        }
        if columns.is_empty() || (split.is_some() && columns.len() > 1) {
            return Err(ChartError::OneValue);
        }
    }
    // 合并以后，原来的误差不再成立。
    let errors: Vec<Option<usize>> = match spec.combine {
        Some(_) => Vec::new(),
        None => {
            let names = spec.error.iter();
            names
                .map(|name| name.as_deref().map(find).transpose())
                .collect::<Result<_, _>>()?
        }
    };

    let mut groups: Vec<String> = match (split, counting) {
        (Some(_), _) => Vec::new(),
        (None, true) => vec![tr("行数", "Rows").into()],
        (None, false) => spec.y.iter().map(|name| name.trim().to_string()).collect(),
    };
    let mut places: Vec<String> = Vec::new();
    let mut known: HashMap<String, usize> = HashMap::new();
    let mut cells: HashMap<(usize, usize), Cell> = HashMap::new();
    let mut missing = 0;
    // 散点图里每一行是一个点，不合并就不用找相同的位置。
    let apart = spec.kind == ChartKind::Scatter && spec.combine.is_none();
    for (index, row) in table.rows().iter().enumerate() {
        let place = match known.get(&row[x]).filter(|_| !apart) {
            Some(place) => *place,
            None => {
                places.push(row[x].clone());
                known.insert(row[x].clone(), places.len() - 1);
                places.len() - 1
            }
        };
        let group = split.map(|column| {
            let name = match row[column].trim() {
                "" => tr("（空）", "(blank)"),
                name => name,
            };
            groups
                .iter()
                .position(|known| known == name)
                .unwrap_or_else(|| {
                    groups.push(name.into());
                    groups.len() - 1
                })
        });
        let number_of_line = table.line(index);
        if counting {
            let cell = cells.entry((place, group.unwrap_or(0))).or_default();
            cell.values.push((1., "1".into(), number_of_line));
            continue;
        }
        for (order, column) in columns.iter().enumerate() {
            let text = &row[*column];
            let Some(value) = number(text) else {
                missing += 1;
                continue;
            };
            let cell = cells.entry((place, group.unwrap_or(order))).or_default();
            if spec.combine.is_none() && !cell.values.is_empty() {
                return Err(ChartError::Repeated(row[x].clone()));
            }
            cell.values.push((value, text.clone(), number_of_line));
            if let Some(Some(error)) = errors.get(order) {
                cell.error = match is_missing(&row[*error]) {
                    true => String::new(),
                    false => row[*error].clone(),
                };
            }
        }
    }
    if let Some(column) = split.filter(|_| groups.len() > MAX_GROUPS) {
        return Err(ChartError::TooManyGroups(table.headers()[column].clone()));
    }

    let mut rows = Vec::new();
    let mut sources = Vec::new();
    for (place, name) in places.iter().enumerate() {
        let mut row = vec![name.clone()];
        let mut source = vec![String::new()];
        for group in 0..groups.len() {
            let cell = cells.get(&(place, group));
            let (text, from) = cell.map_or_else(Default::default, |cell| {
                merge(&cell.values, spec.combine.unwrap_or(Combine::Sum))
            });
            row.push(text);
            source.push(from);
        }
        if errors.iter().any(Option::is_some) {
            for group in 0..groups.len() {
                let cell = cells.get(&(place, group));
                row.push(cell.map(|cell| cell.error.clone()).unwrap_or_default());
                source.push(String::new());
            }
        }
        rows.push(row);
        sources.push(source);
    }
    // 列名要能分清是哪一列。看不见的字符只在重名时用。
    let mut headers = vec![table.headers()[x].clone()];
    while groups.contains(&headers[0]) {
        headers[0].push('\u{200b}');
    }
    headers.extend(groups.iter().cloned());
    let mut error = Vec::new();
    if errors.iter().any(Option::is_some) {
        for (group, name) in groups.iter().enumerate() {
            let name = format!("{name}\u{200b}±");
            headers.push(name.clone());
            let has = errors.get(if split.is_some() { 0 } else { group });
            error.push(has.copied().flatten().map(|_| name));
        }
    }
    // 每处都只有一行时其实没有合并，不用说。
    let merged = counting || cells.values().any(|cell| cell.values.len() > 1);
    if let Some(combine) = spec.combine.filter(|_| merged) {
        let text = match combine {
            Combine::Sum => tr(
                "“{x}”相同的几行已相加",
                "Rows with the same “{x}” are added up",
            ),
            Combine::Average => tr(
                "“{x}”相同的几行取了平均",
                "Rows with the same “{x}” are averaged",
            ),
            Combine::Count => tr(
                "数的是“{x}”相同的有几行",
                "Shows how many rows have the same “{x}”",
            ),
        };
        notes.push(text.replace("{x}", &table.headers()[x]));
    }
    Ok(Some(Gathered {
        spec: plain(ChartSpec {
            x: headers[0].clone(),
            y: groups,
            error,
            ..spec.clone()
        }),
        table: Table::gathered(headers, rows, sources),
        missing: Some(missing),
        note: notes.join(separator),
    }))
}

/// 合成一个数，并说明它的出处。
fn merge(values: &[(f64, String, u64)], combine: Combine) -> (String, String) {
    if let ([(_, text, from)], false) = (values, combine == Combine::Count) {
        return (text.clone(), line(*from));
    }
    let count = values.len();
    let sum: f64 = values.iter().map(|(value, ..)| value).sum();
    let plain = |text: &str| text.trim().trim_end_matches(['%', '％']).to_string();
    let digits = |text: &String| plain(text).split_once('.').map_or(0, |(_, end)| end.len());
    let digits = values
        .iter()
        .map(|(_, text, _)| digits(text))
        .max()
        .unwrap_or(0);
    let percent = values
        .iter()
        .all(|(_, text, _)| text.trim().ends_with(['%', '％']));
    let unit = if percent { "%" } else { "" };
    let (text, from) = match combine {
        Combine::Sum => (
            format!("{sum:.digits$}{unit}"),
            tr("表格里 {n} 行相加", "sum of {n} rows"),
        ),
        Combine::Average => {
            let digits = digits + 2;
            let average = format!("{:.digits$}", sum / count as f64);
            let average = average.trim_end_matches('0').trim_end_matches('.');
            (
                format!("{average}{unit}"),
                tr("表格里 {n} 行的平均", "average of {n} rows"),
            )
        }
        Combine::Count => (count.to_string(), tr("表格里的行数", "number of rows")),
    };
    (text, from.replace("{n}", &count.to_string()))
}
