use std::io::Cursor;

use calamine::{
    Data, ExcelDateTime, Reader as _, Sheet, SheetType, SheetVisible, Xls, XlsError, Xlsx,
};
use nova_core::tr;

use crate::{ReadError, fill, output::Output, package::Package};

pub fn read(package: Package, out: &mut Output) -> Result<(), ReadError> {
    let mut book: Xlsx<_> = calamine::open_workbook_from_rs(Cursor::new(package.into_bytes()))
        .map_err(|_| ReadError::Unreadable)?;
    let sheets = book.sheets_metadata().to_vec();
    for sheet in sheets.iter().filter(|s| s.typ == SheetType::WorkSheet) {
        // 逐格读：整张读进来时，一个很远的单元格就会占满内存。
        let mut cells = book
            .worksheet_cells_reader(&sheet.name)
            .map_err(|_| ReadError::Unreadable)?;
        let next = || {
            let cell = cells.next_cell_with_formula().ok()??;
            let value = show(&Data::from(cell.value));
            // 有的程序生成的表格只写了公式，没有算出结果。
            let value = match cell.formula {
                Some(formula) if value.is_empty() => format!("={formula}"),
                _ => value,
            };
            Some((cell.pos, value))
        };
        if !write(sheet, std::iter::from_fn(next), out) {
            break;
        }
    }
    Ok(())
}

/// 旧版的 .xls，以及有密码的新版文件。
pub fn read_old(bytes: Vec<u8>, out: &mut Output) -> Result<(), ReadError> {
    let has = |name: &str| {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        bytes.windows(name.len()).any(|window| window == name)
    };
    if has("EncryptedPackage") {
        return Err(ReadError::Encrypted);
    }
    // Word 文件里可能嵌着表格，所以先看是不是 Word 或 PPT。
    if has("WordDocument") || has("PowerPoint Document") {
        return Err(ReadError::OldFormat);
    }
    let mut book: Xls<_> =
        calamine::open_workbook_from_rs(Cursor::new(bytes)).map_err(|error| match error {
            XlsError::Password => ReadError::Encrypted,
            _ => ReadError::Unreadable,
        })?;
    let sheets = book.sheets_metadata().to_vec();
    for sheet in sheets.iter().filter(|s| s.typ == SheetType::WorkSheet) {
        let range = book
            .worksheet_range(&sheet.name)
            .map_err(|_| ReadError::Unreadable)?;
        let (top, left) = range.start().unwrap_or_default();
        let cells = range
            .used_cells()
            .map(|(row, column, data)| ((top + row as u32, left + column as u32), show(data)));
        if !write(sheet, cells, out) {
            break;
        }
    }
    Ok(())
}

pub fn read_csv(name: &str, text: &str, out: &mut Output) {
    let first = text.lines().next().unwrap_or_default();
    let count = |mark: char| first.matches(mark).count();
    let delimiter = [',', ';', '\t']
        .into_iter()
        .max_by_key(|mark| (count(*mark), *mark == ','));
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delimiter.unwrap_or(',') as u8)
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());
    let records = reader.records().filter_map(Result::ok).enumerate();
    let cells = records.flat_map(|(row, record)| {
        let cells = record.iter().enumerate();
        let cells = cells.map(|(column, value)| ((row as u32, column as u32), value.to_string()));
        cells.collect::<Vec<_>>()
    });
    let sheet = Sheet {
        name: name.into(),
        typ: SheetType::WorkSheet,
        visible: SheetVisible::Visible,
    };
    write(&sheet, cells, out);
}

/// 每行开头是行号，各列用制表符分开，这样能按 B12 这样的位置来说。返回 `false` 表示已经写满。
fn write(
    sheet: &Sheet,
    cells: impl Iterator<Item = ((u32, u32), String)>,
    out: &mut Output,
) -> bool {
    let mut heading = format!("[{}: {}]", tr("工作表", "Sheet"), sheet.name);
    if sheet.visible != SheetVisible::Visible {
        heading.push_str(tr("（隐藏）", " (hidden)"));
    }
    let mut cells = cells.filter(|(_, value)| !value.is_empty()).peekable();
    if cells.peek().is_none() {
        return true;
    }
    if !out.has_room() {
        let place = tr("工作表 {} 之前", "the sheet before {}");
        out.stopped_at(&fill(place, &[&sheet.name]));
        return false;
    }
    out.heading(&heading);
    let (mut row, mut next_column, mut line) = (0, 0, String::new());
    for ((cell_row, column), value) in cells {
        if line.is_empty() || cell_row != row {
            out.line(&line);
            if !out.has_room() {
                let place = tr("第 {} 行（工作表 {}）", "row {} of sheet {}");
                out.stopped_at(&fill(place, &[&(row + 1), &sheet.name]));
                return false;
            }
            row = cell_row;
            out.count += 1;
            next_column = 0;
            line = (row + 1).to_string();
        }
        // 中间隔了很多空列时直接写列名，不用一长串制表符。
        line.push('\t');
        if column.saturating_sub(next_column) > 20 {
            line.push_str(&format!("{}{}=", column_name(column), row + 1));
        } else {
            line.extend((next_column..column).map(|_| '\t'));
        }
        next_column = column + 1;
        line.extend(value.trim().chars().map(|c| match c {
            '\n' | '\r' | '\t' => ' ',
            c => c,
        }));
    }
    out.line(&line);
    true
}

fn column_name(mut column: u32) -> String {
    let mut name = Vec::new();
    loop {
        name.push(char::from(b'A' + (column % 26) as u8));
        if column < 26 {
            return name.iter().rev().collect();
        }
        column = column / 26 - 1;
    }
}

fn show(data: &Data) -> String {
    match data {
        Data::Float(value) => number(*value),
        Data::DateTime(value) => date(value),
        Data::Empty => String::new(),
        other => other.to_string(),
    }
}

/// Excel 最多显示 15 位有效数字，0.1+0.2 不应该显示成 0.30000000000000004。
fn number(value: f64) -> String {
    let rounded = format!("{value:.14e}").parse().unwrap_or(value);
    rounded.to_string()
}

fn date(value: &ExcelDateTime) -> String {
    if value.is_duration() {
        let seconds = (value.as_f64() * 86400.).round() as i64;
        let (sign, seconds) = (if seconds < 0 { "-" } else { "" }, seconds.abs());
        let (minutes, hours) = (seconds / 60 % 60, seconds / 3600);
        return format!("{sign}{hours}:{minutes:02}:{:02}", seconds % 60);
    }
    let (year, month, day, hour, minute, second, _) = value.to_ymd_hms_milli();
    let date = format!("{year}-{month:02}-{day:02}");
    let time = format!("{hour:02}:{minute:02}:{second:02}");
    // 只有时间时，日期部分是 0。
    match value.as_f64() {
        value if value < 1. => time,
        value if value.fract() == 0. => date,
        _ => format!("{date} {time}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_columns_and_numbers() {
        for (column, name) in [(0, "A"), (25, "Z"), (26, "AA"), (701, "ZZ"), (16383, "XFD")] {
            assert_eq!(column_name(column), name);
        }
        for (value, text) in [(0.1 + 0.2, "0.3"), (3., "3"), (-1234.5, "-1234.5")] {
            assert_eq!(number(value), text);
        }
    }
}
