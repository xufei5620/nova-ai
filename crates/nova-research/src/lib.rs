//! 科研和论文的功能。试验阶段，应用还没有用到它。
//!
//! 除了按论文画图（[`draw_diagram`]），这里的检查全部由程序完成：不调用模型，不联网，不花钱，也不改用户的稿子。
//! 每个结果都指回稿子里的位置。拿不准的一律写成“请核对”，不下结论。

mod diagram;
mod figures;
mod manuscript;
mod pack;
mod references;
mod report;

pub use diagram::{Diagram, DiagramError, Source, draw_diagram};
pub use manuscript::{Manuscript, Reference, Where};
pub use pack::Pack;
pub use references::Style;
pub use report::{Issue, Kind, Report};

/// 检查一篇稿子。`pack` 为空时按稿子自己的写法挑一个。
pub fn check(manuscript: &Manuscript, pack: Option<Pack>) -> Report {
    let pack = pack.unwrap_or_else(|| Pack::detect(manuscript));
    let (style, citations, mut issues) = references::check(manuscript, pack);
    issues.extend(figures::check(manuscript));
    for issue in &mut issues {
        if matches!(
            issue.kind,
            Kind::MissingReference | Kind::CitationOrder | Kind::FigureMissing
        ) {
            issue.around = manuscript.sentence(issue.at, &issue.excerpt);
        }
    }
    issues.sort_by_key(|issue| (issue.at.line, issue.kind));
    Report {
        pack,
        style,
        references: manuscript.references.len(),
        citations,
        has_reference_list: manuscript.reference_heading.is_some(),
        issues,
    }
}
