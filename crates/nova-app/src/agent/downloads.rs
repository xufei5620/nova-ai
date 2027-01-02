//! 各工具组件的下载。整个应用只有一份，一次下载一个，关掉对话也不会中断。

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use futures_util::StreamExt as _;
use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        progress::ProgressCircle,
    },
    prelude::*,
    *,
};
use nova_agents::{AgentKind, InstallStep, Setup};
use nova_core::tr;
use nova_store::Store;

use super::AgentHost;

/// 打开应用后提前下载的。其余的等用户选了再下载，免得白占空间。
const AHEAD: [AgentKind; 2] = [AgentKind::Claude, AgentKind::Codex];
/// 打开应用后先让界面和网络空出来。
const AHEAD_DELAY: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Download {
    /// 在等前一个下载完。
    Waiting,
    Working(InstallStep),
    Failed(String),
}

impl Download {
    /// 整体完成的百分比。运行环境比组件小得多，只占前面一小段。
    pub fn percent(&self) -> u8 {
        match self {
            Self::Working(InstallStep::Runtime(percent)) => percent / 10,
            Self::Working(InstallStep::Connector(percent)) => *percent,
            Self::Waiting | Self::Failed(_) => 0,
        }
    }
}

pub struct Downloaded(pub AgentKind);

pub struct Downloads {
    host: Arc<dyn AgentHost>,
    store: Store,
    states: HashMap<AgentKind, Download>,
    queue: VecDeque<(AgentKind, bool)>,
    /// 正在下载的，和让它停下的开关。
    current: Option<(AgentKind, Arc<AtomicBool>)>,
}

impl EventEmitter<Downloaded> for Downloads {}

struct Shared(Entity<Downloads>);
impl Global for Shared {}

/// 用户取消过的不再自动下载。
fn skip_key(kind: AgentKind) -> String {
    format!("agent-skip-{}", kind.key())
}

impl Downloads {
    pub fn shared(host: &Arc<dyn AgentHost>, store: &Store, cx: &mut App) -> Entity<Self> {
        if let Some(Shared(downloads)) = cx.try_global::<Shared>() {
            return downloads.clone();
        }
        let (host, store) = (host.clone(), store.clone());
        let downloads = cx.new(|_| Self {
            host,
            store,
            states: HashMap::new(),
            queue: VecDeque::new(),
            current: None,
        });
        cx.set_global(Shared(downloads.clone()));
        downloads
    }

    pub fn get(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<Shared>()
            .map(|Shared(downloads)| downloads.clone())
    }

    /// 正在下载的那个完成了百分之几。
    pub fn percent(&self) -> Option<u8> {
        let (kind, _) = self.current.as_ref()?;
        Some(self.state(*kind)?.percent())
    }

    pub fn state(&self, kind: AgentKind) -> Option<&Download> {
        self.states.get(&kind)
    }

    /// 还没下载的提前下载好，用户打开时就能直接用。
    pub fn prepare_ahead(&self, cx: &mut Context<Self>) {
        let (host, store) = (self.host.clone(), self.store.clone());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AHEAD_DELAY).await;
            for kind in AHEAD {
                // 读不出设置时也不下载，可能是用户取消过。
                let Ok(Ok(skipped)) = store.setting(&skip_key(kind)).await else {
                    continue;
                };
                if skipped.as_deref() == Some("true") {
                    continue;
                }
                let host = host.clone();
                let setup = cx.background_spawn(async move { host.check(kind) }).await;
                if let Setup::NeedsInstall { reuse, .. } = setup {
                    let _ = this.update(cx, |this, cx| this.enqueue(kind, reuse, false, cx));
                }
            }
        })
        .detach();
    }

    /// 用户点了下载，排到最前面。
    pub fn start(&mut self, kind: AgentKind, reuse: bool, cx: &mut Context<Self>) {
        drop(self.store.set_setting(&skip_key(kind), "false".into()));
        self.enqueue(kind, reuse, true, cx);
    }

    fn enqueue(&mut self, kind: AgentKind, reuse: bool, first: bool, cx: &mut Context<Self>) {
        let working = self.current.as_ref();
        if working.is_some_and(|(now, stop)| *now == kind && !stop.load(Ordering::Relaxed)) {
            return;
        }
        let known = self.queue.iter().any(|(queued, _)| *queued == kind);
        if known && !first {
            return;
        }
        self.queue.retain(|(queued, _)| *queued != kind);
        if first {
            self.queue.push_front((kind, reuse));
        } else {
            self.queue.push_back((kind, reuse));
        }
        self.states.insert(kind, Download::Waiting);
        self.next(cx);
        cx.notify();
    }

    pub fn cancel(&mut self, kind: AgentKind, cx: &mut Context<Self>) {
        drop(self.store.set_setting(&skip_key(kind), "true".into()));
        self.states.remove(&kind);
        self.queue.retain(|(queued, _)| *queued != kind);
        if let Some((_, stop)) = self.current.as_ref().filter(|(now, _)| *now == kind) {
            stop.store(true, Ordering::Relaxed);
        }
        cx.notify();
    }

    fn next(&mut self, cx: &mut Context<Self>) {
        if self.current.is_some() {
            return;
        }
        let Some((kind, reuse)) = self.queue.pop_front() else {
            return;
        };
        let stop = Arc::new(AtomicBool::new(false));
        self.current = Some((kind, stop.clone()));
        self.states
            .insert(kind, Download::Working(InstallStep::Connector(0)));
        let (progress, mut steps) = futures_channel::mpsc::unbounded();
        let (host, flag) = (self.host.clone(), stop.clone());
        let result = cx.background_spawn(async move {
            host.install(kind, reuse, &|step| {
                let _ = progress.unbounded_send(step);
                !flag.load(Ordering::Relaxed)
            })
        });
        cx.spawn(async move |this, cx| {
            let stopped = || stop.load(Ordering::Relaxed);
            // 装完或失败时发送端关闭，循环结束。
            while let Some(step) = steps.next().await {
                let _ = this.update(cx, |this, cx| {
                    if !stopped() {
                        this.states.insert(kind, Download::Working(step));
                        cx.notify();
                    }
                });
            }
            let result = result.await;
            let _ = this.update(cx, |this, cx| {
                this.current = None;
                match result {
                    Ok(()) => {
                        this.states.remove(&kind);
                        cx.emit(Downloaded(kind));
                    }
                    // 取消之后又点了下载的，已经重新排上了。
                    Err(_) if stopped() => {}
                    Err(error) => {
                        this.states.insert(kind, Download::Failed(error));
                    }
                }
                this.next(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// 新对话页上的一行进度，没有在下载时不显示。
    pub fn render_line(this: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        let (kind, _) = this.read(cx).current.as_ref()?;
        let kind = *kind;
        let state = this.read(cx).state(kind)?;
        let text = format!(
            "{} {} {}%",
            tr("正在后台准备", "Getting ready:"),
            kind.label(),
            state.percent()
        );
        let downloads = this.clone();
        Some(
            div()
                .flex()
                .items_center()
                .justify_center()
                .gap_2()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(
                    ProgressCircle::new("ahead-progress")
                        .small()
                        .value(f32::from(state.percent())),
                )
                .child(text)
                .child(
                    Button::new("cancel-ahead")
                        .ghost()
                        .xsmall()
                        .label(tr("取消", "Cancel"))
                        .tooltip(tr(
                            "不提前准备，用到时再下载",
                            "Download it later, when you need it",
                        ))
                        .on_click(move |_, _, cx| {
                            downloads.update(cx, |this, cx| this.cancel(kind, cx))
                        }),
                )
                .into_any_element(),
        )
    }
}
