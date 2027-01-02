//! “看懂一篇论文”要做的事，不含界面。

use std::{sync::Arc, thread};

use futures_channel::mpsc::{UnboundedReceiver, unbounded};
use nova_core::tr;
use nova_harness::{
    Checker, Document, Estimate, HttpWorker, Money, Paper, QuoteChecker, SecondOpinion, Status,
    Step, Task,
};
use nova_providers::ProviderConfig;

use super::prices;
use crate::model::{Models, Provider};

/// 可以用来讲解或核对的一个模型：设置里每家当前选的那个。
#[derive(Clone)]
pub struct Choice {
    pub provider: Provider,
    pub config: ProviderConfig,
}

impl Choice {
    pub fn label(&self) -> String {
        format!("{} · {}", self.provider.label(), self.config.model())
    }

    fn worker(&self) -> HttpWorker {
        HttpWorker {
            price: prices::of(self.config.model()),
            config: self.config.clone(),
        }
    }
}

/// 正在聊天用的那家排在最前。
pub fn choices(models: &Models) -> Vec<Choice> {
    let mut found: Vec<_> = models
        .ready
        .iter()
        .map(|(provider, config)| Choice {
            provider: *provider,
            config: config.clone(),
        })
        .collect();
    found.sort_by_key(|choice| choice.provider != models.active);
    found
}

/// 默认让最便宜的来核对：试过的错里，换贵的或换一家都没有多抓到。
pub fn cheapest(choices: &[Choice]) -> usize {
    let cost = |choice: &Choice| {
        let price = prices::of(choice.config.model());
        price.input + price.output
    };
    (0..choices.len())
        .min_by(|a, b| cost(&choices[*a]).total_cmp(&cost(&choices[*b])))
        .unwrap_or(0)
}

/// 花费的单位。价格是按美元估的。
pub fn currency() -> &'static str {
    tr("美元", "USD")
}

fn language() -> &'static str {
    tr("Simplified Chinese", "English")
}

/// 不联网，不花钱。
pub fn estimate(
    document: &Document,
    writer: &Choice,
    checker: &Choice,
    answers: &[usize],
) -> Result<Estimate, String> {
    let (writer, checker) = (writer.worker(), checker.worker());
    let checkers: [&dyn Checker; 2] = [&QuoteChecker, &SecondOpinion];
    let task = Task {
        skill: &Paper,
        checkers: &checkers,
        document,
        writer: &writer,
        checker: &checker,
        answers,
        language: language(),
    };
    task.estimate().map_err(|reason| reason.to_string())
}

pub struct Finished {
    pub status: Status,
    pub explanation: String,
    pub receipt: String,
}

pub enum Update {
    Step(Step, Money),
    Done(Result<Finished, String>),
}

/// 在另一个线程上跑完整个流程，进度和结果从返回的通道里来。
pub fn start(
    document: Arc<Document>,
    writer: Choice,
    checker: Choice,
    answers: Vec<usize>,
    estimate: Estimate,
) -> UnboundedReceiver<Update> {
    let (tx, rx) = unbounded();
    let language = language();
    let currency = currency();
    let work = move || {
        let (writer, checker) = (writer.worker(), checker.worker());
        let checkers: [&dyn Checker; 2] = [&QuoteChecker, &SecondOpinion];
        let task = Task {
            skill: &Paper,
            checkers: &checkers,
            document: &document,
            writer: &writer,
            checker: &checker,
            answers: &answers,
            language,
        };
        let steps = tx.clone();
        let result = task.run(estimate.limit, &mut |step, money| {
            let _ = steps.unbounded_send(Update::Step(step, money));
        });
        let result = match result {
            Ok(outcome) => Ok(Finished {
                status: outcome.status(),
                explanation: outcome.explanation_markdown(&document),
                receipt: outcome.receipt_markdown(&estimate, currency),
            }),
            Err(stop) => Err(tr(
                "停下了：{reason}。已花 {money}。",
                "Stopped: {reason}. Spent {money}.",
            )
            .replace("{reason}", &stop.reason.to_string())
            .replace("{money}", &nova_harness::show_money(stop.money, currency))),
        };
        let _ = tx.unbounded_send(Update::Done(result));
    };
    // 线程起不来时通道直接关闭，界面当作中断处理。
    let _ = thread::Builder::new()
        .name("nova-research".into())
        .spawn(work);
    rx
}
