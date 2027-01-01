//! 把结果写成用户能看的讲解和验收单。

use std::fmt::Write as _;

use nova_core::tr;

use crate::{Brief, Depth, Document, Estimate, Familiarity, Money, Outcome};

impl Brief {
    /// 用户要的是什么，用一句话复述。
    pub fn describe(&self) -> String {
        let depth = match self.depth {
            Depth::Quick => tr("快速看懂这篇论文", "The quick picture of this paper"),
            Depth::Full => tr("逐段讲解这篇论文", "This paper, section by section"),
        };
        let reader = match self.familiarity {
            Familiarity::New => tr("按完全不懂来讲", "for someone new to the field"),
            Familiarity::Some => tr("按懂一点来讲", "for someone who knows the basics"),
            Familiarity::Expert => tr("按内行来讲", "for an expert"),
        };
        format!("{depth}{}{reader}", tr("，", ", "))
    }
}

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
                    let text = &document.pages[place.page - 1].text[place.range.clone()];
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
    pub fn receipt_markdown(&self, brief: &Brief, estimate: &Estimate, currency: &str) -> String {
        let light = if self.is_done() {
            tr("🟢 做完了", "🟢 Done")
        } else {
            tr(
                "🟡 做完了，但有地方要你看一眼",
                "🟡 Done, but some things need a look",
            )
        };
        let quotes: usize = self.claims().map(|state| state.claim.places.len()).sum();
        let kept = self.claims().count();
        let corrected = self.changes.iter().filter(|c| c.after.is_some()).count();
        let removed = self.changes.len() - corrected;
        let mut out = format!("# {}\n\n{light}\n\n", tr("验收单", "Receipt"));
        let mut row = |name: &str, text: String| {
            let _ = writeln!(out, "- **{name}**{}{text}", tr("：", ": "));
        };
        row(tr("你要的", "You asked for"), brief.describe());
        row(
            tr("做了什么", "What was done"),
            tr(
                "{writer} 读了 {pages} 页，写了 {n} 条讲解",
                "{writer} read {pages} pages and wrote {n} points",
            )
            .replace("{writer}", &self.writer)
            .replace(
                "{pages}",
                &(self.pages - self.unreadable_pages.len()).to_string(),
            )
            .replace("{n}", &kept.to_string()),
        );
        row(
            tr("查过什么", "What was checked"),
            tr(
                "{quotes} 处出处都在原文里找到了；{checker} 核对了 {n} 条，改正 {fixed} 条，去掉 {removed} 条",
                "All {quotes} quotes were found in the paper. {checker} checked {n} points; {fixed} corrected, {removed} removed",
            )
            .replace("{quotes}", &quotes.to_string())
            .replace("{checker}", &self.checker)
            .replace("{n}", &self.checked.to_string())
            .replace("{fixed}", &corrected.to_string())
            .replace("{removed}", &removed.to_string()),
        );
        let mut look = Vec::new();
        if self.disputes() > 0 {
            look.push(
                tr(
                    "{n} 条两家说法不同，讲解里标了 ⚠",
                    "The two AIs disagree on {n} points, marked ⚠",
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
        if !self.independent {
            look.push(
                tr(
                    "写和查是同一家 AI，可能犯同样的错",
                    "The same company's AI wrote and checked this, so both may share a mistake",
                )
                .into(),
            );
        }
        if !self.unreadable_pages.is_empty() {
            let pages: Vec<_> = self.unreadable_pages.iter().map(usize::to_string).collect();
            look.push(
                tr(
                    "这些页没有读出文字：{pages}",
                    "No text could be read from these pages: {pages}",
                )
                .replace("{pages}", &pages.join(", ")),
            );
        }
        if !look.is_empty() {
            row(tr("要你看一眼", "Needs a look"), look.join(tr("；", "; ")));
        }
        row(
            tr("没查什么", "What was not checked"),
            tr(
                "论文本身的实验和结论对不对；图片和表格里的图像；有没有漏讲重要内容",
                "Whether the paper itself is right; images in figures; whether something important was left out",
            )
            .into(),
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
