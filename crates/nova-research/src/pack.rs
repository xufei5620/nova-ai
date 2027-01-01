//! 资料包：一个地区或一种规范的要求。检查的方法在程序里，要求写在这里。

use std::sync::LazyLock;

use nova_core::tr;
use regex::Regex;

use crate::Manuscript;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pack {
    /// 只做不依赖规范的检查。
    General,
    /// 中国国家标准 GB/T 7714。
    Gb7714,
    /// APA 第 7 版。
    Apa7,
}

/// `[J]`、`[M/OL]` 这类文献类型标识。
pub(crate) static TYPE_MARK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\[［](?:[A-Z]{1,2}|DB|CP|EB)(?:/(?:OL|CD|MT|DK))?[\]］]").expect("valid")
});

impl Pack {
    pub const ALL: [Self; 3] = [Self::General, Self::Gb7714, Self::Apa7];

    /// 不随语言变化，用来保存设置。
    pub fn id(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Gb7714 => "gb7714",
            Self::Apa7 => "apa7",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::General => tr("通用", "General"),
            Self::Gb7714 => tr("中国国标 GB/T 7714", "GB/T 7714 (China)"),
            Self::Apa7 => tr("APA 第 7 版", "APA 7th edition"),
        }
    }

    /// 按稿子自己的写法挑。拿不准就用通用的，不硬套规范。
    pub fn detect(manuscript: &Manuscript) -> Self {
        let all = manuscript.references.len();
        if all == 0 {
            return Self::General;
        }
        let marked = count(manuscript, |text| TYPE_MARK.is_match(text));
        let apa = count(manuscript, |text| APA_YEAR.is_match(text));
        if marked * 2 >= all {
            Self::Gb7714
        } else if apa * 2 >= all {
            Self::Apa7
        } else {
            Self::General
        }
    }

    /// 每条参考文献都要有文献类型标识。
    pub(crate) fn wants_type_mark(self) -> bool {
        self == Self::Gb7714
    }

    /// 按编号引用时，编号要按正文里第一次出现的先后排。
    pub(crate) fn wants_citation_order(self) -> bool {
        self == Self::Gb7714
    }

    /// 年份写在作者后面的括号里。
    pub(crate) fn wants_year_in_parentheses(self) -> bool {
        self == Self::Apa7
    }
}

/// “Smith, J. (2020).” 或 “(2020, May 3).”
pub(crate) static APA_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\((?:(?:1[5-9]|20)\d{2}[a-z]?(?:,[^)]{0,20})?|n\.d\.|in press)\)\.?")
        .expect("valid")
});

fn count(manuscript: &Manuscript, test: impl Fn(&str) -> bool) -> usize {
    manuscript
        .references
        .iter()
        .filter(|reference| test(&reference.text))
        .count()
}
