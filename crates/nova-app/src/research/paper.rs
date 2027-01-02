//! “看懂一篇论文”要做的事，不含界面。

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use futures_channel::mpsc::{UnboundedReceiver, unbounded};
use nova_core::{Attachment, AttachmentContent, DocumentKind, Message, tr};
use nova_harness::{
    Checker, Document, Estimate, HttpWorker, Paper, Price, QuoteChecker, Reply, SecondOpinion,
    Status, Step, Task, Worker,
};
use nova_providers::ProviderConfig;

use super::{Drawn, prices};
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

/// 用户取消后不再发新的提问。已经发出去的那一次等它自己回来，结果不用。
struct Stoppable {
    worker: HttpWorker,
    stopped: Arc<AtomicBool>,
}

impl Worker for Stoppable {
    fn name(&self) -> &str {
        self.worker.name()
    }

    fn price(&self) -> Price {
        self.worker.price()
    }

    fn ask(&self, prompt: &str, max_output: u32) -> Reply {
        if self.stopped.load(Ordering::Relaxed) {
            return Reply {
                error: Some(tr("已取消", "Cancelled").into()),
                ..Reply::default()
            };
        }
        self.worker.ask(prompt, max_output)
    }
}

/// 验收单里不显示花费：Nova 还拿不到平台的真实价格，估出来的数字会误导人。
fn without_cost(receipt: &str) -> String {
    let cost = format!("- **{}**", tr("花了多少", "Cost"));
    let kept: Vec<_> = receipt
        .lines()
        .filter(|line| !line.starts_with(&cost))
        .collect();
    kept.join("\n")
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

/// 论文的全文，跟着对话走，接着提问时模型还能查。
pub fn attachment(name: &str, document: &Document) -> Attachment {
    let pages = document.pages.iter();
    let text = pages.map(|page| format!("{}\n{}\n", page_heading(page.number), page.text));
    Attachment {
        name: name.into(),
        content: AttachmentContent::Document(Arc::new(nova_core::Document {
            kind: DocumentKind::Pdf,
            text: text.collect(),
            count: document.pages.len() as u32,
            recognized: 0,
            images: Vec::new(),
            notice: None,
        })),
    }
}

fn page_heading(number: usize) -> String {
    tr("[第 {} 页]", "[Page {}]").replace("{}", &number.to_string())
}

/// 讲解写成一问一答，放进新对话。
pub fn chat(finished: &Finished, paper: Attachment) -> Drawn {
    let first = finished.explanation.lines().next().unwrap_or_default();
    let title = first.trim_start_matches('#').trim();
    let request = Message {
        attachments: vec![paper],
        ..Message::user(tr("讲讲这篇论文", "Explain this paper"))
    };
    Drawn {
        title: title.chars().take(30).collect(),
        request,
        reply: Message::assistant(format!("{}\n\n{}", finished.explanation, finished.receipt)),
    }
}

pub enum Update {
    Step(Step),
    Done(Result<Finished, String>),
}

/// 在另一个线程上跑完整个流程，进度和结果从返回的通道里来。
pub fn start(
    document: Arc<Document>,
    writer: Choice,
    checker: Choice,
    answers: Vec<usize>,
    estimate: Estimate,
) -> (UnboundedReceiver<Update>, Arc<AtomicBool>) {
    let (tx, rx) = unbounded();
    let language = language();
    let stopped = Arc::new(AtomicBool::new(false));
    let stoppable = |choice: &Choice| Stoppable {
        worker: choice.worker(),
        stopped: stopped.clone(),
    };
    let (writer, checker) = (stoppable(&writer), stoppable(&checker));
    let work = move || {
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
        let result = task.run(estimate.limit, &mut |step, _| {
            let _ = steps.unbounded_send(Update::Step(step));
        });
        let result = match result {
            Ok(outcome) => Ok(Finished {
                status: outcome.status(),
                explanation: outcome.explanation_markdown(&document),
                receipt: without_cost(&outcome.receipt_markdown(&estimate, "")),
            }),
            Err(stop) => Err(tr("停下了：{reason}。", "Stopped: {reason}.")
                .replace("{reason}", &stop.reason.to_string())),
        };
        let _ = tx.unbounded_send(Update::Done(result));
    };
    // 线程起不来时通道直接关闭，界面当作中断处理。
    let _ = thread::Builder::new()
        .name("nova-research".into())
        .spawn(work);
    (rx, stopped)
}

#[cfg(test)]
mod tests {
    use super::without_cost;

    #[test]
    fn leaves_the_cost_out_of_the_receipt() {
        let receipt = "- **你要的**：甲\n- **花了多少**：0.1\n- **Cost**: 0.1\n- **做了什么**：乙";
        let shown = without_cost(receipt);
        assert!(shown.contains("甲") && shown.contains("乙"));
        // 两种语言只会出现当前的一种，另一种照原样留着。
        assert_eq!(shown.lines().count(), 3);
    }
}
