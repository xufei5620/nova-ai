//! 设置里的“AI 工具”页：安装、更新、打开各家的工具，切换它们用哪个账号。
//!
//! 每个工具的下载各走各的线程，离开这一页或同时聊天都不受影响。

use crate::choice::Choice as _;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    thread,
    time::Duration,
};

use futures_channel::{mpsc, oneshot};
use futures_util::StreamExt as _;
use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        progress::Progress as Bar,
    },
    prelude::*,
    *,
};
use nova_core::{Language, language, tr};
use nova_tools::{
    Bucket, Cancel, Choice, Error, Installation, LoginState, Machine, Mode, Options, Progress,
    Service, Settings, Status, Tool, apply, behind_proxy, explain_exit, find, install,
    install_as_admin, latest, newer, open, status, update, version, website,
};

use crate::{agent::Downloads, brand::Brand};

/// 一家公司和它的工具。
struct Vendor {
    name: &'static str,
    logo: Logo,
    tools: &'static [Tool],
}

enum Logo {
    Brand(Brand),
    /// 没有官方标志可用时写一个字。
    Letter(&'static str),
}

fn vendors() -> [Vendor; 6] {
    [
        Vendor {
            name: "OpenAI",
            logo: Logo::Brand(Brand::OpenAi),
            tools: &[Tool::ChatGpt, Tool::CodexCli],
        },
        Vendor {
            name: "Anthropic",
            logo: Logo::Brand(Brand::Claude),
            tools: &[Tool::ClaudeDesktop, Tool::ClaudeCode],
        },
        Vendor {
            name: "DeepSeek",
            logo: Logo::Brand(Brand::DeepSeek),
            tools: &[Tool::DeepSeek],
        },
        Vendor {
            name: tr("腾讯", "Tencent"),
            logo: Logo::Letter(tr("腾", "T")),
            tools: &[Tool::WorkBuddy],
        },
        Vendor {
            name: "xAI",
            logo: Logo::Brand(Brand::Grok),
            tools: &[Tool::GrokBuild],
        },
        Vendor {
            name: "Google",
            logo: Logo::Letter("G"),
            tools: &[Tool::Antigravity, Tool::Agy],
        },
    ]
}

fn title(tool: Tool) -> &'static str {
    match tool {
        Tool::ChatGpt => tr("ChatGPT 桌面端", "ChatGPT desktop"),
        Tool::ClaudeDesktop => tr("Claude 桌面端", "Claude desktop"),
        Tool::DeepSeek => tr("DeepSeek 桌面端", "DeepSeek desktop"),
        Tool::WorkBuddy => tr("WorkBuddy 桌面端", "WorkBuddy desktop"),
        Tool::Antigravity => tr("Antigravity 桌面端", "Antigravity desktop"),
        Tool::Agy => tr("agy（Antigravity 命令行版）", "agy (Antigravity CLI)"),
        _ => tool.name(),
    }
}

fn about(tool: Tool) -> &'static str {
    match tool {
        Tool::ChatGpt => tr(
            "聊天、写作和编程都在一个窗口里。约 820 MB。",
            "Chat, writing and coding in one window. About 820 MB.",
        ),
        Tool::CodexCli => tr(
            "命令行版，在终端窗口里用。账号设置和 ChatGPT 桌面端共用。",
            "Runs in a terminal window. Shares its account settings with ChatGPT desktop.",
        ),
        Tool::ClaudeDesktop => tr(
            "约 310 MB，装好后再准备约 1.4 GB 的工作区文件。安装时 Windows 会请你点“是”。",
            "About 310 MB, then about 1.4 GB of workspace files. Windows asks you to approve the install.",
        ),
        Tool::ClaudeCode => tr("命令行版，在终端窗口里用。", "Runs in a terminal window."),
        Tool::DeepSeek => tr(
            "DeepSeek 官方的编程和办公助手。约 280 MB。",
            "DeepSeek's own assistant for coding and office work. About 280 MB.",
        ),
        Tool::WorkBuddy => tr(
            "腾讯的办公和编程助手，国内版。",
            "Tencent's assistant for office work and coding, China edition.",
        ),
        Tool::GrokBuild => tr(
            "命令行版，在终端窗口里用。约 210 MB。",
            "Runs in a terminal window. About 210 MB.",
        ),
        Tool::Antigravity => tr(
            "Google 的编程助手。约 190 MB。",
            "Google's coding assistant. About 190 MB.",
        ),
        Tool::Agy => tr(
            "在终端窗口里用。约 320 MB。",
            "Runs in a terminal window. About 320 MB.",
        ),
    }
}

/// 正在做的事。
struct Job {
    cancel: Cancel,
    progress: Option<Progress>,
}

/// 没有成功的原因，和可以怎么办。
struct Problem {
    text: SharedString,
    retry: Retry,
    /// 正在走代理，可以问要不要直连。
    proxy: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Retry {
    Install,
    /// 要用户同意管理员权限。
    Admin,
    Update,
    /// 打开时出的问题，不用重新安装。
    None,
}

#[derive(Default)]
struct Row {
    installed: Option<Installation>,
    latest: Option<String>,
    job: Option<Job>,
    problem: Option<Problem>,
}

impl Row {
    fn has_update(&self) -> bool {
        let installed = self.installed.as_ref().and_then(|i| i.version.as_deref());
        match (self.latest.as_deref(), installed) {
            (Some(latest), Some(installed)) => newer(latest, installed),
            _ => false,
        }
    }
}

enum Step {
    Progress(Progress),
    Done(Result<Installation, (Error, bool)>),
}

pub struct ToolsView {
    machine: Option<Machine>,
    rows: BTreeMap<Tool, Row>,
    ticked: BTreeSet<Tool>,
    accounts: BTreeMap<Settings, Result<Status, SharedString>>,
    switching: Option<Settings>,
    /// 切换没有成功的原因。
    refused: BTreeMap<Settings, SharedString>,
    /// 第一次检查完了没有，之前不显示“安装”，免得闪一下。
    checked: bool,
}

/// 在单独的线程里做会卡住的事，不占用界面和聊天的线程。
fn run<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> oneshot::Receiver<T> {
    let (sender, receiver) = oneshot::channel();
    thread::spawn(move || {
        let _ = sender.send(work());
    });
    receiver
}

fn options<'a>(direct: bool, cancel: Cancel, progress: &'a dyn Fn(Progress)) -> Options<'a> {
    Options {
        direct,
        // Nova 账号上线后换成 `Bucket::Ask`，只给有余额或订阅的用户用。
        bucket: Bucket::Open,
        cancel,
        progress,
    }
}

impl ToolsView {
    /// `store` 是 Nova 放备份和下载文件的文件夹。
    pub fn new(store: PathBuf, cx: &mut Context<Self>) -> Self {
        let this = Self {
            machine: Machine::current(store).ok(),
            rows: Tool::ALL.map(|tool| (tool, Row::default())).into(),
            ticked: BTreeSet::new(),
            accounts: BTreeMap::new(),
            switching: None,
            refused: BTreeMap::new(),
            checked: false,
        };
        if let Some(downloads) = Downloads::get(cx) {
            cx.observe(&downloads, |_, _, cx| cx.notify()).detach();
        }
        this
    }

    /// 还在下载或安装，这时不要自动重启 Nova。
    pub fn is_busy(&self) -> bool {
        self.switching.is_some() || self.rows.values().any(|row| row.job.is_some())
    }

    fn row(&mut self, tool: Tool) -> &mut Row {
        self.rows.entry(tool).or_default()
    }

    /// 打开这一页时重新看一遍，用户可能在别处装了或改了什么。
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(machine) = self.machine.clone() else {
            return;
        };
        self.refresh_accounts(cx);
        let here = machine.clone();
        let found = run(move || Tool::ALL.map(|tool| (tool, find(&here, tool))));
        cx.spawn(async move |this, cx| {
            let Ok(found) = found.await else { return };
            let updated = this.update(cx, |this, cx| {
                for (tool, installation) in found.clone() {
                    let row = this.row(tool);
                    if row.job.is_some() {
                        continue;
                    }
                    // 命令行工具的版本要另外查，先留着上次的。
                    let known = row.installed.take().and_then(|old| old.version);
                    row.installed = installation.map(|mut new| {
                        new.version = new.version.or(known);
                        new
                    });
                    if row.installed.is_some() {
                        this.ticked.remove(&tool);
                    }
                }
                this.checked = true;
                cx.notify();
            });
            if updated.is_err() {
                return;
            }
            // 运行命令行工具和上网查最新版比较慢，查到一个显示一个。
            let (sender, mut results) = mpsc::unbounded();
            thread::spawn(move || {
                for (tool, installation) in found {
                    let Some(installation) = installation else {
                        continue;
                    };
                    let version = version(&installation);
                    let latest =
                        latest(&machine, tool, &options(false, Cancel::default(), &|_| {}));
                    if sender.unbounded_send((tool, version, latest)).is_err() {
                        return;
                    }
                }
            });
            while let Some((tool, version, latest)) = results.next().await {
                let _ = this.update(cx, |this, cx| {
                    let row = this.row(tool);
                    if row.job.is_some() {
                        return;
                    }
                    if let Some(installed) = &mut row.installed {
                        installed.version = version.or(installed.version.take());
                    }
                    row.latest = latest.or(row.latest.take());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// 回到窗口时看一眼：安装程序可能刚在外面装好或卸载了工具。没有变化就什么也不做。
    pub fn look_again(&mut self, cx: &mut Context<Self>) {
        let Some(machine) = self.machine.clone().filter(|_| self.checked) else {
            return;
        };
        let found = run(move || Tool::ALL.map(|tool| (tool, find(&machine, tool).is_some())));
        cx.spawn(async move |this, cx| {
            let Ok(found) = found.await else { return };
            let _ = this.update(cx, |this, cx| {
                let changed = found.into_iter().any(|(tool, installed)| {
                    let row = this.row(tool);
                    row.job.is_none() && row.installed.is_some() != installed
                });
                if changed {
                    this.refresh(cx);
                }
            });
        })
        .detach();
    }

    fn refresh_accounts(&self, cx: &mut Context<Self>) {
        let Some(machine) = self.machine.clone() else {
            return;
        };
        let found = run(move || {
            [Settings::Codex, Settings::ClaudeCode].map(|settings| {
                let status = status(&machine, settings);
                (settings, status.map_err(|error| error.to_string().into()))
            })
        });
        cx.spawn(async move |this, cx| {
            let Ok(found) = found.await else { return };
            let _ = this.update(cx, |this, cx| {
                this.accounts = found.into();
                cx.notify();
            });
        })
        .detach();
    }

    fn start(&mut self, tool: Tool, retry: Retry, direct: bool, cx: &mut Context<Self>) {
        let Some(machine) = self.machine.clone() else {
            return;
        };
        self.ticked.remove(&tool);
        let row = self.row(tool);
        if row.job.is_some() {
            return;
        }
        let cancel = Cancel::default();
        row.problem = None;
        row.job = Some(Job {
            cancel: cancel.clone(),
            progress: None,
        });
        cx.notify();
        let (sender, mut steps) = mpsc::unbounded();
        thread::spawn(move || {
            let report = |progress| {
                let _ = sender.unbounded_send(Step::Progress(progress));
            };
            let options = options(direct, cancel, &report);
            let result = match retry {
                Retry::Update => update(&machine, tool, &options),
                Retry::Admin => install_as_admin(&machine, tool, &options),
                _ => install(&machine, tool, &options),
            };
            let result = result
                .map(|mut found| {
                    found.version = version(&found);
                    found
                })
                .map_err(|error| {
                    let offline = matches!(error, Error::Everywhere(_) | Error::Network(_));
                    let proxy = offline && !direct && behind_proxy(&options, tool);
                    (error, proxy)
                });
            let _ = sender.unbounded_send(Step::Done(result));
        });
        cx.spawn(async move |this, cx| {
            while let Some(step) = steps.next().await {
                let _ = this.update(cx, |this, cx| {
                    match step {
                        Step::Progress(progress) => {
                            if let Some(job) = &mut this.row(tool).job {
                                job.progress = Some(progress);
                            }
                        }
                        Step::Done(result) => this.finish(tool, retry, result, cx),
                    }
                    cx.notify();
                });
            }
            // 线程意外停了也要让按钮恢复。
            let _ = this.update(cx, |this, cx| {
                this.row(tool).job = None;
                cx.notify();
            });
        })
        .detach();
    }

    fn finish(
        &mut self,
        tool: Tool,
        retry: Retry,
        result: Result<Installation, (Error, bool)>,
        cx: &mut Context<Self>,
    ) {
        let row = self.row(tool);
        let cancelled = row.job.take().is_some_and(|job| job.cancel.is_cancelled());
        match result {
            Ok(found) => {
                row.installed = Some(found);
                self.refresh_accounts(cx);
            }
            Err((Error::Cancelled, _)) if cancelled => {}
            Err((error, proxy)) => {
                let text = match error {
                    // Nova 里没点取消，是用户在 Windows 的确认框里点了“否”。
                    Error::Cancelled => tr(
                        "你没有同意 Windows 的安装确认。文件已经下载好，点“重试”会再问一次。",
                        "You did not approve the Windows prompt. The download is kept; Retry asks again.",
                    )
                    .into(),
                    ref error => error.to_string().into(),
                };
                let admin = matches!(error, Error::NeedsAdmin);
                row.problem = Some(Problem {
                    text,
                    retry: if admin { Retry::Admin } else { retry },
                    proxy,
                });
            }
        }
    }

    fn cancel(&mut self, tool: Tool, cx: &mut Context<Self>) {
        if let Some(job) = &self.row(tool).job {
            job.cancel.cancel();
        }
        cx.notify();
    }

    fn launch(&mut self, tool: Tool, cx: &mut Context<Self>) {
        let Some(machine) = self.machine.clone() else {
            return;
        };
        self.row(tool).problem = None;
        cx.notify();
        let opened = run(move || match open(&machine, tool, &machine.home) {
            // 一打开就退出时要说原因，不能没反应。
            Ok(started) => started
                .exit_code(Duration::from_secs(5))
                .and_then(explain_exit),
            Err(error) => Some(error.to_string()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Some(text)) = opened.await else { return };
            let _ = this.update(cx, |this, cx| {
                this.row(tool).problem = Some(Problem {
                    text: text.into(),
                    retry: Retry::None,
                    proxy: false,
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn switch(&mut self, settings: Settings, choice: Choice, cx: &mut Context<Self>) {
        let Some(machine) = self.machine.clone() else {
            return;
        };
        if self.switching.is_some() {
            return;
        }
        self.switching = Some(settings);
        self.refused.remove(&settings);
        cx.notify();
        let locale = (language() == Language::Chinese).then_some("zh-CN");
        let done = run(move || apply(&machine, settings, &choice, locale).map(|_| ()));
        cx.spawn(async move |this, cx| {
            let result = done.await;
            let _ = this.update(cx, |this, cx| {
                this.switching = None;
                if let Ok(Err(error)) = result {
                    this.refused.insert(settings, error.to_string().into());
                }
                this.refresh_accounts(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// 还没装、也没在装的。
    fn missing(&self) -> Vec<Tool> {
        self.rows
            .iter()
            .filter(|(_, row)| row.installed.is_none() && row.job.is_none())
            .map(|(tool, _)| *tool)
            .collect()
    }

    fn install_many(&mut self, cx: &mut Context<Self>) {
        let tools = match self.ticked.is_empty() {
            true => self.missing(),
            false => self.ticked.iter().copied().collect(),
        };
        for tool in tools {
            self.start(tool, Retry::Install, false, cx);
        }
    }
}

fn megabytes(bytes: u64) -> String {
    format!("{:.0} MB", bytes as f64 / 1e6)
}

/// 进度条的百分比和旁边的字。
fn describe(progress: Option<Progress>) -> (Option<f32>, String) {
    let amount = |label: &str, done: u64, total: Option<u64>, speed: u64| {
        let percent = total.map(|total| (done as f64 / total.max(1) as f64 * 100.) as f32);
        let mut text = format!("{label} {}", megabytes(done));
        if let Some(total) = total {
            text += &format!(" / {}", megabytes(total));
        }
        if speed > 0 {
            text += &format!("，{:.1} MB/s", speed as f64 / 1e6);
        }
        (percent, text)
    };
    match progress {
        None => (None, tr("正在准备…", "Getting ready…").into()),
        Some(Progress::Connecting(source)) => (
            None,
            format!("{} {}…", tr("正在连接", "Connecting to"), source.name()),
        ),
        Some(Progress::Downloading { done, total, speed }) => {
            amount(tr("正在下载", "Downloading"), done, total, speed)
        }
        Some(Progress::Checking) => (Some(100.), tr("正在检查文件…", "Checking the file…").into()),
        Some(Progress::Waiting) => (
            Some(100.),
            tr(
                "下载好了，等前一个安装完",
                "Downloaded, waiting for another install",
            )
            .into(),
        ),
        Some(Progress::Installing) => (Some(100.), tr("正在安装…", "Installing…").into()),
        Some(Progress::Preparing { done, total, speed }) => amount(
            tr(
                "已经装好，正在准备工作区",
                "Installed, preparing the workspace:",
            ),
            done,
            total,
            speed,
        ),
    }
}

impl ToolsView {
    fn card(&self, cx: &App) -> Div {
        div()
            .border_1()
            .border_color(cx.theme().border)
            .rounded(cx.theme().radius_lg)
            .overflow_hidden()
    }

    fn vendor(&self, vendor: &Vendor, cx: &mut Context<Self>) -> Div {
        let settings = vendor.tools.iter().find_map(|tool| tool.settings());
        let used = vendor.tools.iter().any(|tool| {
            let row = &self.rows[tool];
            tool.settings().is_some() && row.installed.is_some()
        });
        let logo = match vendor.logo {
            Logo::Brand(brand) => brand.icon().size_5().into_any_element(),
            Logo::Letter(letter) => div()
                .size_5()
                .flex()
                .items_center()
                .justify_center()
                .rounded_sm()
                .bg(cx.theme().muted)
                .text_xs()
                .child(letter)
                .into_any_element(),
        };
        let account = settings.filter(|_| used);
        self.card(cx)
            .child(
                div()
                    .px_4()
                    .py_2()
                    .min_h(px(48.))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .bg(cx.theme().secondary.opacity(0.5))
                    .child(logo)
                    .child(div().flex_1().font_semibold().child(vendor.name))
                    .children(account.map(|settings| self.modes(settings, cx))),
            )
            .children(account.map(|settings| self.notes(settings, cx)))
            .children(vendor.tools.iter().map(|tool| self.tool(*tool, cx)))
    }

    fn modes(&self, settings: Settings, cx: &mut Context<Self>) -> Div {
        let current = match self.accounts.get(&settings) {
            Some(Ok(status)) => Some(status.mode),
            _ => None,
        };
        // Nova 账号上线后在这里加上 Nova。
        let options = [
            (
                Mode::Official,
                tr("官方账号", "Official account"),
                Choice::Official,
            ),
            (Mode::Keep, tr("保持原样", "Leave as is"), Choice::Keep),
        ];
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .mr_1()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr("使用", "Use")),
            )
            .children(options.map(|(mode, label, choice)| {
                let id = SharedString::from(format!("{settings:?}-{mode:?}"));
                Button::new(id)
                    .ghost()
                    .small()
                    .label(label)
                    .picked(current == Some(mode), cx)
                    .disabled(self.switching.is_some())
                    .on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.switch(settings, choice.clone(), cx)
                        }),
                    )
            }))
    }

    /// 账号下面的说明：现在用的是什么，以及要注意的事。
    fn notes(&self, settings: Settings, cx: &App) -> Div {
        let (mut plain, mut warnings) = (None, Vec::<SharedString>::new());
        match self.accounts.get(&settings) {
            None => {}
            Some(Err(error)) => warnings.push(error.clone()),
            Some(Ok(status)) => {
                plain = Some(describe_account(status));
                if status.exposed {
                    warnings.push(tr(
                        "你的官方登录和别家的地址放在一起，继续用会把登录发给那家。选“官方账号”可以改回来。",
                        "Your official login is paired with another company's address and would be sent there. Choose Official account to fix it.",
                    ).into());
                }
                if status.interrupted {
                    warnings.push(
                        tr(
                            "上次切换没有做完，重新选一次就好。",
                            "The last switch did not finish. Choose again.",
                        )
                        .into(),
                    );
                }
                if !status.changed.is_empty() {
                    warnings.push(tr(
                        "这些设置后来被别的软件改过，再选一次可以改回来。",
                        "Another app changed these settings since. Choose again to restore them.",
                    ).into());
                }
                if let Some(rival) = status.rivals.managing {
                    warnings.push(format!(
                        "{} {}",
                        rival.name(),
                        tr(
                            "正在管理这份设置，会改写它。要换账号，请先在那边停止管理。",
                            "manages these settings and will rewrite them. Stop managing them there first.",
                        )
                    ).into());
                }
            }
        }
        warnings.extend(self.refused.get(&settings).cloned());
        div()
            .px_4()
            .pb_2()
            .bg(cx.theme().secondary.opacity(0.5))
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .children(plain)
            .children(
                warnings
                    .into_iter()
                    .map(|text| div().text_color(cx.theme().danger).child(text)),
            )
    }

    fn tool(&self, tool: Tool, cx: &mut Context<Self>) -> Div {
        let row = &self.rows[&tool];
        let ready = row.installed.is_some();
        let can_install = self.checked && !ready && row.job.is_none();
        let id = |name: &str| SharedString::from(format!("{name}-{tool:?}"));
        let mark = div().w_5().flex_none().flex().justify_center();
        let mark = if can_install {
            mark.child(
                Checkbox::new(id("tick"))
                    .checked(self.ticked.contains(&tool))
                    .on_click(cx.listener(move |this, on: &bool, _, cx| {
                        match on {
                            true => this.ticked.insert(tool),
                            false => this.ticked.remove(&tool),
                        };
                        cx.notify();
                    })),
            )
        } else {
            mark.children(ready.then(|| {
                Icon::new(IconName::Check)
                    .small()
                    .text_color(cx.theme().success)
            }))
        };
        let version = match row.has_update() {
            true => Some(tr("有新版本", "Update available").into()),
            false => row.installed.as_ref().and_then(|i| i.version.clone()),
        };
        let busy = row.job.as_ref().map(|job| {
            let (percent, text) = describe(job.progress);
            div()
                .mt_2()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .text_sm()
                .children(percent.map(|percent| {
                    div()
                        .w(px(200.))
                        .child(Bar::new(id("progress")).value(percent))
                }))
                .child(div().min_w_0().child(text))
        });
        div()
            .px_4()
            .py_3()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(mark)
            .child(
                div()
                    .flex_1()
                    .min_w(px(220.))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_baseline()
                            .gap_2()
                            .child(div().font_semibold().child(title(tool)))
                            .children(version.map(|version: String| {
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(version)
                            })),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(about(tool)),
                    )
                    // 这一步由 Claude 自己做，Nova 看不到它成不成功，所以先说清楚。
                    .children((ready && tool == Tool::ClaudeDesktop).then(|| {
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr(
                                "登录后，Claude 会自己从国外官网再下载约 127 MB 的程序。如果 Claude 提示下载失败或打不开 Code，多半是连不上它的官网，请打开 VPN 再试。",
                                "After you sign in, Claude downloads about 127 MB more from its own site. If it reports a failed download, it probably cannot reach that site; turn on a VPN and try again.",
                            ))
                    }))
                    .children(busy)
                    .children(row.problem.as_ref().map(|problem| {
                        div()
                            .mt_1()
                            .text_sm()
                            .text_color(cx.theme().danger)
                            .child(problem.text.clone())
                            .children(problem.proxy.then(|| {
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tr(
                                        "不走代理时不经过 VPN，下载网站会看到你的真实网络地址。",
                                        "Retrying directly skips your VPN, so the download site sees your real network address.",
                                    ))
                            }))
                    })),
            )
            .child(self.buttons(tool, can_install, cx))
    }

    fn buttons(&self, tool: Tool, can_install: bool, cx: &mut Context<Self>) -> Div {
        let row = &self.rows[&tool];
        let ready = row.installed.is_some();
        let button = |name: &str, label: &'static str| {
            Button::new(SharedString::from(format!("{name}-{tool:?}"))).label(label)
        };
        let start = |name, label, retry: Retry, direct: bool, cx: &mut Context<Self>| {
            button(name, label)
                .on_click(cx.listener(move |this, _, _, cx| this.start(tool, retry, direct, cx)))
        };
        let mut buttons = Vec::new();
        if let Some(job) = &row.job {
            // 已经开始安装的停不下来，不给点了没反应的按钮。
            let fixed = matches!(job.progress, Some(Progress::Installing));
            if !fixed {
                buttons.push(
                    button("cancel", tr("取消", "Cancel"))
                        .disabled(job.cancel.is_cancelled())
                        .on_click(cx.listener(move |this, _, _, cx| this.cancel(tool, cx))),
                );
            }
        } else if let Some(problem) = row.problem.as_ref().filter(|p| p.retry != Retry::None) {
            buttons.push(
                button("website", tr("打开官网", "Official site"))
                    .on_click(move |_, _, cx| cx.open_url(website(tool))),
            );
            if problem.proxy {
                let label = tr("不走代理重试", "Retry directly");
                buttons.push(start("direct", label, problem.retry, true, cx));
            }
            let label = match problem.retry {
                Retry::Admin => tr("同意并继续", "Approve and continue"),
                _ => tr("重试", "Retry"),
            };
            buttons.push(start("retry", label, problem.retry, false, cx));
        } else if can_install {
            buttons.push(start(
                "install",
                tr("安装", "Install"),
                Retry::Install,
                false,
                cx,
            ));
        } else if row.has_update() {
            buttons.push(start(
                "update",
                tr("更新", "Update"),
                Retry::Update,
                false,
                cx,
            ));
        }
        // 准备工作区时也已经能打开了；正在更新时不行。
        let preparing = row
            .job
            .as_ref()
            .is_some_and(|job| matches!(job.progress, Some(Progress::Preparing { .. })));
        if preparing || (ready && row.job.is_none()) {
            buttons.push(
                button("open", tr("打开", "Open"))
                    .on_click(cx.listener(move |this, _, _, cx| this.launch(tool, cx))),
            );
        }
        div().flex().flex_wrap().gap_2().children(buttons)
    }

    /// Nova 自己要用的组件，只显示情况。
    fn connectors(&self, cx: &App) -> Div {
        let working = Downloads::get(cx).and_then(|downloads| downloads.read(cx).percent());
        self.card(cx).child(
            div()
                .px_4()
                .py_3()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(220.))
                        .child(
                            div()
                                .font_semibold()
                                .child(tr("Nova 的连接组件", "Nova's connectors")),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr(
                                    "在 Nova 里直接用 Claude Code 和 Codex 时需要。Nova 会自动准备，不用单独安装。",
                                    "Needed to use Claude Code and Codex inside Nova. Nova prepares them for you.",
                                )),
                        ),
                )
                .children(working.map(|percent| {
                    div()
                        .text_sm()
                        .child(format!("{} {percent}%", tr("正在准备", "Preparing")))
                })),
        )
    }
}

fn describe_account(status: &Status) -> SharedString {
    let kept = match status.login {
        LoginState::KeptByNova => tr(
            "官方登录由 Nova 收着，切回去不用重新登录。",
            " Nova keeps your official login, so switching back needs no new sign-in.",
        ),
        LoginState::KeptByCcSwitch => tr(
            "官方登录由 CC Switch 收着，在它那里切回官方就会还回来。",
            " CC Switch keeps your official login and returns it when you switch back there.",
        ),
        _ => "",
    };
    let now = match &status.service {
        Service::Official => tr(
            "现在用的是你自己的官方账号和订阅。",
            "Using your own official account and subscription.",
        )
        .into(),
        Service::Nova => tr("现在用的是 Nova 的余额。", "Using your Nova balance.").to_string(),
        Service::Local(address) | Service::Other(address) => match language() {
            Language::Chinese => format!("现在连的是 {address}。"),
            Language::English => format!("Connected to {address}."),
        },
    };
    let untouched = match status.mode {
        Mode::Keep => tr("Nova 不改它的设置。", " Nova leaves its settings alone."),
        _ => "",
    };
    format!("{now}{untouched}{kept}").into()
}

impl Render for ToolsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let missing = self.missing().len();
        let bulk = (self.checked && missing > 0).then(|| {
            let label = match self.ticked.len() {
                0 => tr("全部安装", "Install all").to_string(),
                count => match language() {
                    Language::Chinese => format!("安装选中的 {count} 个"),
                    Language::English => format!("Install selected ({count})"),
                },
            };
            Button::new("install-many")
                .primary()
                .label(label)
                .on_click(cx.listener(|this, _, _, cx| this.install_many(cx)))
        });
        div()
            .p_8()
            .max_w(px(820.))
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_end()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(260.))
                            .child(div().text_xl().child(tr("AI 工具", "AI tools")))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tr(
                                        "装到这台电脑上，不用自己配置，装好就能打开。下载时可以继续用别的工具，也可以离开这一页。",
                                        "Install them on this computer and open them from here. Downloads continue while you do other things.",
                                    )),
                            ),
                    )
                    .children(bulk),
            )
            .children(vendors().iter().map(|vendor| self.vendor(vendor, cx)))
            .child(self.connectors(cx))
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use gpui_kit::{AppContext as _, TestAppContext, base::Root};
    use nova_tools::{Cancel, Error, Installation, Machine, Method, Progress, Tool};

    use super::{Job, Retry, ToolsView, describe};

    fn installed(tool: Tool, version: &str) -> Installation {
        Installation {
            tool,
            method: Method::Official,
            path: "tool".into(),
            version: Some(version.into()),
            healthy: true,
        }
    }

    /// 下载一个的时候，别的照样能装、能用，刷新页面也不打断它。
    #[gpui_kit::test]
    fn tools_do_not_wait_for_each_other(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let home = std::env::temp_dir().join(format!("nova-tools-view-{}", std::process::id()));
        let mut view = None;
        cx.add_window(|window, cx| {
            let tools = cx.new(|cx| ToolsView::new(home.join("store"), cx));
            view = Some(tools.clone());
            Root::new(tools, window, cx)
        });
        let view = view.unwrap();
        let cancel = Cancel::default();
        view.update(cx, |view, cx| {
            view.machine = Some(Machine {
                home: home.clone(),
                local: home.join("local"),
                store: home.join("store"),
                // 装不上也连不上网，只看各自的状态。
                env: [("HTTPS_PROXY".into(), "http://127.0.0.1:1".into())].into(),
                running: Arc::new(|_| Vec::new()),
            });
            assert!(!view.is_busy());
            view.row(Tool::ChatGpt).job = Some(Job {
                cancel: cancel.clone(),
                progress: Some(Progress::Checking),
            });
            view.refresh(cx);
        });
        for _ in 0..200 {
            cx.run_until_parked();
            if view.read_with(cx, |view, _| view.checked) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        view.update(cx, |view, cx| {
            assert!(view.checked && view.is_busy());
            assert!(!view.missing().contains(&Tool::ChatGpt));
            view.row(Tool::Agy).job = Some(Job {
                cancel: Cancel::default(),
                progress: None,
            });
            view.finish(
                Tool::Agy,
                Retry::Install,
                Ok(installed(Tool::Agy, "1.0")),
                cx,
            );
            assert!(view.rows[&Tool::Agy].installed.is_some());
            assert!(view.rows[&Tool::ChatGpt].job.is_some(), "不受别的影响");

            view.cancel(Tool::ChatGpt, cx);
            assert!(cancel.is_cancelled());
            view.finish(
                Tool::ChatGpt,
                Retry::Install,
                Err((Error::Cancelled, false)),
                cx,
            );
            assert!(!view.is_busy());
            assert!(
                view.rows[&Tool::ChatGpt].problem.is_none(),
                "自己取消的不算出错"
            );
        });
    }

    /// 失败后按原来的办法重试，需要管理员时换成请用户同意。
    #[gpui_kit::test]
    fn failures_say_what_to_do_next(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let view = cx.new(|cx| ToolsView::new("store".into(), cx));
        view.update(cx, |view, cx| {
            view.machine = None;
            let offline = Error::Network("offline".into());
            view.finish(Tool::DeepSeek, Retry::Update, Err((offline, true)), cx);
            let problem = view.rows[&Tool::DeepSeek].problem.as_ref().unwrap();
            assert!(problem.proxy && problem.retry == Retry::Update);
            view.finish(
                Tool::ChatGpt,
                Retry::Install,
                Err((Error::NeedsAdmin, false)),
                cx,
            );
            let problem = view.rows[&Tool::ChatGpt].problem.as_ref().unwrap();
            assert!(problem.retry == Retry::Admin);
            // 没点取消却说取消了，是在 Windows 的确认框里点了“否”。
            view.finish(
                Tool::ClaudeDesktop,
                Retry::Install,
                Err((Error::Cancelled, false)),
                cx,
            );
            assert!(view.rows[&Tool::ClaudeDesktop].problem.is_some());
        });
    }

    #[test]
    fn describes_progress() {
        let (percent, text) = describe(Some(Progress::Downloading {
            done: 50_000_000,
            total: Some(200_000_000),
            speed: 5_200_000,
        }));
        assert_eq!(percent, Some(25.));
        assert!(
            text.contains("50 MB / 200 MB") && text.contains("5.2 MB/s"),
            "{text}"
        );
        assert_eq!(describe(None).0, None);
    }
}
