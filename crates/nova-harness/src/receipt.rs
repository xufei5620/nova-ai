//! 把结果写成用户能看的讲解和验收单。

use std::fmt::Write as _;

use nova_core::tr;

use crate::{Document, Estimate, Independence, Money, Outcome, Status};

/// 金额。不准时注明。
pub fn show_money(money: Money, currency: &str) -> String {
    let amount = show_amount(money.spent, currency);
    if money.exact {
        amount
    } else {
        format!(
            "{amount} ({})",
            tr(
                "有的回复没有报告用量，按字数估算",
                "estimated from length, because some replies did not report usage",
            )
        )
    }
}

pub fn show_amount(amount: f64, currency: &str) -> String {
    format!("{amount:.3} {currency}")
}

fn list(pages: &[usize]) -> String {
    let pages: Vec<_> = pages.iter().map(usize::to_string).collect();
    pages.join(", ")
}

impl Outcome {
    /// 讲解。每条后面有页码，文末列出原文。
    pub fn explanation_markdown(&self, document: &Document) -> String {
        let mut out = String::new();
        let mut sources = String::new();
        let mut count = 0;
        let title = self.explanation.title.as_deref();
        let _ = writeln!(
            out,
            "# {}",
            title.unwrap_or(tr("论文讲解", "The paper explained"))
        );
        for section in &self.explanation.sections {
            let _ = writeln!(out, "\n## {}\n", section.heading);
            for state in &section.claims {
                let _ = write!(out, "- {}", state.claim.text.trim());
                if state.claim.background {
                    let note = tr("常识补充，论文里没有", "background, not from the paper");
                    let _ = write!(out, " _({note})_");
                }
                for place in &state.claim.places {
                    count += 1;
                    let _ = write!(
                        out,
                        " [{}]",
                        tr("第 {page} 页，出处 {n}", "p. {page}, source {n}")
                            .replace("{page}", &place.page.to_string())
                            .replace("{n}", &count.to_string())
                    );
                    let text = document.quoted(place);
                    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    let _ = writeln!(
                        sources,
                        "{count}. {}\n   > {text}",
                        tr("第 {page} 页", "Page {page}")
                            .replace("{page}", &place.page.to_string())
                    );
                }
                out.push('\n');
                if let Some(dispute) = &state.dispute {
                    let _ = writeln!(
                        out,
                        "  - ⚠ {} {}: {}",
                        self.checker,
                        tr("不同意，请对照原文", "disagrees; compare with the source"),
                        dispute.reason
                    );
                }
            }
        }
        let _ = write!(out, "\n## {}\n\n{sources}", tr("原文出处", "Sources"));
        out
    }

    /// 验收单。
    pub fn receipt_markdown(&self, estimate: &Estimate, currency: &str) -> String {
        let light = match self.status() {
            Status::Clear => tr(
                "🟢 查过了，没发现问题",
                "🟢 Checked, and no problems were found",
            ),
            Status::Disputed => tr(
                "🟡 查完了，有的地方讲解和核对说法不同，要你看一眼",
                "🟡 Checked, but the check disagrees on some points",
            ),
            Status::Incomplete => tr(
                "⚪ 没有查完，先别当作都对",
                "⚪ Not fully checked, so don't rely on it yet",
            ),
        };
        let quotes: usize = self.claims().map(|state| state.claim.places.len()).sum();
        let kept = self.claims().count();
        let count = |unfounded: bool, kept: bool| {
            self.changes
                .iter()
                .filter(|change| change.unfounded == unfounded && change.after.is_some() == kept)
                .count()
                .to_string()
        };
        let mut out = format!("# {}\n\n{light}\n\n", tr("验收单", "Receipt"));
        let mut row = |name: &str, text: String| {
            let _ = writeln!(out, "- **{name}**{}{text}", tr("：", ": "));
        };
        row(tr("你要的", "You asked for"), self.asked.clone());
        row(
            tr("做了什么", "What was done"),
            tr(
                "{writer} 读了 {pages} 页，写了 {n} 条讲解",
                "{writer} read {pages} pages and wrote {n} points",
            )
            .replace("{writer}", &self.writer)
            .replace(
                "{pages}",
                &(self.pages - self.garbled_pages.len() - self.sparse_pages.len()).to_string(),
            )
            .replace("{n}", &kept.to_string()),
        );
        row(
            tr("查过什么", "What was checked"),
            tr(
                "{quotes} 处引文在原文里都有（这只说明原文有这句话，不说明讲对了），另有 {lost} 条找不到引文，已去掉；{checker} 对照引文核对了 {n} 条，改正 {fixed} 条，去掉 {removed} 条",
                "All {quotes} quotes are in the paper (this shows the words are there, not that the point is right); {lost} points without a real quote were removed. {checker} compared {n} points with their quotes; {fixed} corrected, {removed} removed",
            )
            .replace("{quotes}", &quotes.to_string())
            .replace("{lost}", &count(true, false))
            .replace("{checker}", &self.checker)
            .replace("{n}", &self.checked.to_string())
            .replace("{fixed}", &count(false, true))
            .replace("{removed}", &count(false, false)),
        );
        let who = match self.independence {
            Independence::Different => tr(
                "和写讲解的不是同一家",
                "From a different company than the writer",
            ),
            Independence::Same => tr("和写讲解的是同一家", "From the same company as the writer"),
            Independence::Unknown => tr(
                "看不出和写讲解的是不是同一家",
                "It is not clear whether it is from the same company as the writer",
            ),
        };
        if self.checked > 0 {
            row(
                tr("谁来核对", "Who checked"),
                format!("{} ({who})", self.checker),
            );
        }
        let mut look = Vec::new();
        if self.disputes() > 0 {
            look.push(
                tr(
                    "{n} 条讲解和核对说法不同，讲解里标了 ⚠",
                    "The check disagrees on {n} points, marked ⚠",
                )
                .replace("{n}", &self.disputes().to_string()),
            );
        }
        if self.unchecked > 0 {
            let reason = self
                .check_problem
                .as_deref()
                .unwrap_or(tr("核对方没有回答", "the checker gave no answer"));
            look.push(
                tr(
                    "{n} 条没有核对：{reason}",
                    "{n} points were not checked: {reason}",
                )
                .replace("{n}", &self.unchecked.to_string())
                .replace("{reason}", reason),
            );
        }
        if !self.garbled_pages.is_empty() {
            look.push(
                tr(
                    "这些页读出来是乱码：{pages}",
                    "The text of these pages came out garbled: {pages}",
                )
                .replace("{pages}", &list(&self.garbled_pages)),
            );
        }
        if !look.is_empty() {
            row(tr("要你看一眼", "Needs a look"), look.join(tr("；", "; ")));
        }
        let mut not_checked = self.not_checked.to_string();
        if !self.sparse_pages.is_empty() {
            not_checked.push_str(tr("；", "; "));
            not_checked.push_str(
                &tr(
                    "第 {pages} 页几乎没有文字，可能是封面、空白页或整页的图",
                    "pages with almost no text, such as covers, blanks or full-page images: {pages}",
                )
                .replace("{pages}", &list(&self.sparse_pages)),
            );
        }
        row(
            tr("没查什么", "What was not checked"),
            self.not_checked.into(),
        );
        row(
            tr("用了哪些插件", "Plugins used"),
            self.plugins.join(tr("、", ", ")),
        );
        row(
            tr("花了多少", "Cost"),
            format!(
                "{} ({} {})",
                show_money(self.money, currency),
                tr("开始前估计", "estimated before starting:"),
                show_amount(estimate.likely, currency)
            ),
        );
        if !self.changes.is_empty() {
            let _ = writeln!(out, "\n## {}\n", tr("改过的地方", "Changes"));
            for change in &self.changes {
                // 说法没变，只是换了能找到的引文。
                if change.after.as_deref() == Some(change.before.as_str()) {
                    let _ = writeln!(
                        out,
                        "- {}: {}\n  - {}: {}",
                        tr("说法没变，换了引文", "Same point, new quote"),
                        change.before,
                        tr("原因", "Why"),
                        change.reason
                    );
                    continue;
                }
                let after = change.after.as_deref().unwrap_or(tr("去掉了", "Removed"));
                let _ = writeln!(
                    out,
                    "- {}: {}\n  - {}: {after}\n  - {}: {}",
                    tr("原来", "Before"),
                    change.before,
                    tr("现在", "Now"),
                    tr("原因", "Why"),
                    change.reason
                );
            }
        }
        out
    }
}
