//! 读用户的表格。数据图里的每个数字都从这里来。

use std::fmt;

use nova_core::tr;

const MAX_BYTES: usize = 20 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableError {
    TooLarge,
    /// 不是文字表格，例如直接选了 Excel 文件。
    NotText,
    /// 至少要有一行列名和一行数据。
    Empty,
}

impl fmt::Display for TableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooLarge => tr("表格超过 20 MB", "The table is larger than 20 MB"),
            Self::NotText => tr(
                "只能读 CSV 表格。Excel 文件请先另存为 CSV",
                "Only CSV tables can be read. Save Excel files as CSV first",
            ),
            Self::Empty => tr(
                "表格里没有数据。第一行要是列名，下面是数据",
                "The table has no data. The first row must be column names",
            ),
        })
    }
}

impl std::error::Error for TableError {}

/// 第一行是列名的表格，单元格保持原来的文字。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
    /// 每一行在原文件里的行号，写进注释方便核对。
    lines: Vec<u64>,
    /// 汇总出来的表格里，每一格是从哪里来的。原样的表格没有。
    sources: Vec<Vec<String>>,
}

impl Table {
    /// 读 CSV，或用制表符、分号分隔的文字。编码自动判断，中文 Excel 存的 CSV 常常不是 UTF-8。
    pub fn read(bytes: &[u8]) -> Result<Self, TableError> {
        if bytes.len() > MAX_BYTES {
            return Err(TableError::TooLarge);
        }
        let text = decode(bytes)?;
        let first = text.lines().find(|line| !line.trim().is_empty());
        let first = first.ok_or(TableError::Empty)?;
        // 一样多时，越靠后的越优先。
        let separator = b"\t;,"
            .iter()
            .max_by_key(|separator| first.bytes().filter(|byte| byte == *separator).count());
        let mut reader = csv::ReaderBuilder::new()
            .delimiter(*separator.unwrap_or(&b','))
            .flexible(true)
            .has_headers(false)
            .trim(csv::Trim::All)
            .from_reader(text.as_bytes());
        let records = reader.records().filter_map(Result::ok).map(|record| {
            let line = record.position().map_or(0, |position| position.line());
            (line, record.iter().map(Into::into).collect())
        });
        Self::from_rows(records)
    }

    /// 已经读好的各行，前面是原文件里的行号。列名之前可以有只占一格的大标题。
    pub fn from_rows(
        rows: impl IntoIterator<Item = (u64, Vec<String>)>,
    ) -> Result<Self, TableError> {
        let filled = |row: &Vec<String>| row.iter().filter(|cell| !cell.trim().is_empty()).count();
        let mut all: Vec<_> = rows
            .into_iter()
            .filter(|(_, row)| filled(row) > 0)
            .collect();
        let header = all.iter().position(|(_, row)| filled(row) > 1).unwrap_or(0);
        let mut all = all.drain(header..);
        let (_, headers) = all.next().ok_or(TableError::Empty)?;
        let headers = name_columns(headers);
        let (mut rows, mut lines) = (Vec::new(), Vec::new());
        for (line, mut row) in all {
            lines.push(line);
            row.resize(headers.len(), String::new());
            rows.push(row);
        }
        if rows.is_empty() {
            return Err(TableError::Empty);
        }
        Ok(Self {
            headers,
            rows,
            lines,
            sources: Vec::new(),
        })
    }

    /// 汇总出来的表格，每一格带上它的出处。
    pub(crate) fn gathered(
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
        sources: Vec<Vec<String>>,
    ) -> Self {
        Self {
            headers,
            lines: vec![0; rows.len()],
            rows,
            sources,
        }
    }

    /// 只留下一部分行，行号不变。
    pub(crate) fn keep(&self, wanted: impl Fn(&[String]) -> bool) -> Self {
        let kept = self.rows.iter().zip(&self.lines);
        let kept = kept.filter(|(row, _)| wanted(row));
        let (rows, lines) = kept.map(|(row, line)| (row.clone(), *line)).unzip();
        Self {
            headers: self.headers.clone(),
            rows,
            lines,
            sources: Vec::new(),
        }
    }

    /// 这一格的数来自哪里，写进注释方便核对。
    pub(crate) fn source(&self, row: usize, column: usize) -> String {
        match self.sources.get(row) {
            Some(sources) => sources[column].clone(),
            None => line(self.lines[row]),
        }
    }

    pub fn headers(&self) -> &[String] {
        &self.headers
    }

    pub fn rows(&self) -> &[Vec<String>] {
        &self.rows
    }

    pub(crate) fn line(&self, row: usize) -> u64 {
        self.lines[row]
    }

    pub(crate) fn column(&self, name: &str) -> Option<usize> {
        self.headers.iter().position(|header| header == name.trim())
    }

    /// 有数字，而且非空的单元格都是数字。
    pub(crate) fn is_numeric(&self, column: usize) -> bool {
        let mut cells = self
            .rows
            .iter()
            .map(|row| row[column].as_str())
            .filter(|cell| !is_missing(cell))
            .peekable();
        cells.peek().is_some() && cells.all(|cell| number(cell).is_some())
    }
}

/// 用户直接在话里写的数据没有行号，记作 0。
pub(crate) fn line(number: u64) -> String {
    if number == 0 {
        return tr("你写的数", "from your message").into();
    }
    tr("表格第 {n} 行", "line {n} of the table").replace("{n}", &number.to_string())
}

/// 没有名字或重名的列补上编号，画图时才能指明是哪一列。
fn name_columns(headers: Vec<String>) -> Vec<String> {
    let mut named: Vec<String> = Vec::new();
    for (index, header) in headers.into_iter().enumerate() {
        let base = match header.is_empty() {
            true => format!("{} {}", tr("列", "Column"), index + 1),
            false => header,
        };
        let mut name = base.clone();
        let mut count = 2;
        while named.contains(&name) {
            name = format!("{base} ({count})");
            count += 1;
        }
        named.push(name);
    }
    named
}

fn decode(bytes: &[u8]) -> Result<String, TableError> {
    let unicode = bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]);
    if !unicode && bytes.contains(&0) {
        return Err(TableError::NotText);
    }
    // `decode` 会先看文件开头的编码标记。
    let (text, _, broken) = encoding_rs::UTF_8.decode(bytes);
    if !broken {
        return Ok(text.into_owned());
    }
    let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Allow);
    detector.feed(bytes, true);
    let encoding = detector.guess(None, chardetng::Utf8Detection::Allow);
    let (text, _, broken) = encoding.decode(bytes);
    match broken {
        true => Err(TableError::NotText),
        false => Ok(text.into_owned()),
    }
}

pub fn is_missing(cell: &str) -> bool {
    matches!(
        cell.to_ascii_lowercase().as_str(),
        "" | "-" | "--" | "—" | "na" | "n/a" | "nan" | "null" | "none" | "." | "缺失"
    )
}

/// 认得千分位逗号、百分号和全角负号。其他写法不猜，当作不是数字。
pub fn number(cell: &str) -> Option<f64> {
    let cell = cell.trim().replace(['−', '－'], "-");
    let cell = cell.strip_suffix(['%', '％']).unwrap_or(&cell).trim();
    let plain = match cell.contains(',') {
        true => {
            let (whole, fraction) = cell.split_once('.').unwrap_or((cell, ""));
            let mut groups = whole.trim_start_matches(['-', '+']).split(',');
            let first = groups.next()?;
            if first.is_empty() || first.len() > 3 || !groups.all(|group| group.len() == 3) {
                return None;
            }
            format!("{}.{fraction}0", whole.replace(',', ""))
        }
        false => cell.to_string(),
    };
    // Rust 也把 "inf" 和 "nan" 当作数字。
    let digits = plain.bytes().any(|byte| byte.is_ascii_digit());
    plain
        .parse::<f64>()
        .ok()
        .filter(|value| digits && value.is_finite())
}
