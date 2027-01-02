//! 自动更新的界面：设置页的“更新”一节，和侧栏的“重启更新”按钮。

use crate::choice::Choice as _;
use std::time::Duration;

use crate::links::SafeLinks as _;
use futures_util::StreamExt as _;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _,
        button::{Button, ButtonVariants as _},
        text::TextView,
    },
    prelude::*,
    *,
};
use nova_core::tr;
use nova_store::Store;
use nova_update::{
    Channel, Download, Event, Found, Instances, Pending, Update, Updater, idle_time,
};

use crate::theme::quiet;

const CHANNEL: &str = "update_channel";
const MODE: &str = "update_mode";
const CHECK_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);

const IDLE_POLL: Duration = Duration::from_secs(60);
/// 电脑多久没人操作，才自动重启更新。
const IDLE: Duration = Duration::from_secs(10 * 60);
/// 自动重启后窗口保持最小化，不挡住别的程序。
pub const MINIMIZED: &str = "--minimized";

pub enum UpdatesEvent {
    /// 用户点了“重启更新”。由主界面确认没有任务在跑，再调用 [`Updates::restart`]。
    RestartRequested,
    /// 用户点了更新，但是没有成功。原因显示在设置页。
    Failed,
    /// 电脑闲着，可以顺便更新。主界面里有没做完的事就不要重启。
    Idle,
}

/// 怎么更新。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// 后台下载，闲时或下次打开时装上。
    Auto,
    /// 有新版本时提示，用户决定要不要下载。
    Notify,
    /// 只在用户点“检查更新”时告诉他。
    Manual,
}

impl Mode {
    const ALL: [Self; 3] = [Self::Auto, Self::Notify, Self::Manual];

    fn key(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Notify => "notify",
            Self::Manual => "manual",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Status {
    Idle,
    Checking,
    Downloading(u8),
    UpToDate,
    Failed(String),
}

pub struct Updates {
    store: Store,
    updater: Updater,
    instances: Instances,
    mode: Mode,
    channel: Channel,
    status: Status,
    /// 找到了、但还没下载的新版本。
    available: Option<Pending>,
    /// 现在的版本低于最低可用版本。
    required: bool,
    /// 已经下载好的版本。继续检查时它仍然可以安装。
    ready: Option<Pending>,
    /// 用户点了“更新”，正在下载，下载好就重启。
    install_when_ready: bool,
    /// 重启更新没有成功的原因。
    problem: Option<SharedString>,
}

impl EventEmitter<UpdatesEvent> for Updates {}

struct Shared(Entity<Updates>);

impl Global for Shared {}

/// 只在用安装包装的程序里调用，其他情况没有更新功能，[`get`] 返回 `None`。
pub fn init(updater: Updater, instances: Instances, store: Store, cx: &mut App) {
    let problem = updater.last_update_failed().then(|| {
        tr(
            "上次更新没有装上，现在用的还是原来的版本。可以再试一次。",
            "The last update did not install, so you are still on the previous version. You can try again.",
        )
        .into()
    });
    let updates = cx.new(|cx| {
        let this = Updates {
            mode: Mode::Auto,
            available: None,
            install_when_ready: false,
            required: false,
            channel: updater.default_channel(),
            ready: updater.pending(),
            status: Status::Idle,
            store,
            updater,
            instances,
            problem,
        };
        this.start(cx);
        this
    });
    cx.set_global(Shared(updates));
}

pub fn get(cx: &App) -> Option<Entity<Updates>> {
    cx.try_global::<Shared>().map(|shared| shared.0.clone())
}

/// 这个版本太旧，不能再发消息。只在新版本已经下载好时才限制，
/// 断网或下载失败时照常使用。
pub fn blocked(cx: &App) -> bool {
    get(cx).is_some_and(|updates| {
        let updates = updates.read(cx);
        updates.required && updates.ready.is_some()
    })
}

/// 侧栏底部的图标按钮，有新版本才有。点一下就更新：没下载的先下载，下载好了再重启。
pub fn sidebar_button(cx: &App) -> Option<Button> {
    let updates = get(cx)?;
    let this = updates.read(cx);
    // 只用颜色提醒。
    let button = Button::new("sidebar-update").custom(quiet(cx.theme().info, cx));
    if this.install_when_ready {
        let text = tr("正在下载新版本…", "Downloading the update…");
        return Some(button.icon(IconName::Download).loading(true).tooltip(text));
    }
    let (icon, text, pending) = match (&this.ready, &this.available) {
        (Some(ready), _) => (
            IconName::RefreshCw,
            tr("重启更新到", "Restart to update to"),
            ready,
        ),
        (None, Some(available)) => (IconName::Download, tr("更新到", "Update to"), available),
        (None, None) => return None,
    };
    Some(
        button
            .icon(icon)
            .tooltip(format!("{text} {}", pending.version()))
            .on_click(move |_, _, cx| updates.update(cx, |this, cx| this.update_now(cx))),
    )
}

impl Updates {
    fn start(&self, cx: &mut Context<Self>) {
        let (channel, mode) = (self.store.setting(CHANNEL), self.store.setting(MODE));
        cx.spawn(async move |this, cx| {
            let channel = channel.await.ok().and_then(Result::ok).flatten();
            let mode = mode.await.ok().and_then(Result::ok).flatten();
            let _ = this.update(cx, |this, _| {
                if let Some(channel) = channel.and_then(|key| Channel::from_key(&key)) {
                    this.channel = channel;
                }
                if let Some(mode) = Mode::ALL
                    .into_iter()
                    .find(|m| Some(m.key()) == mode.as_deref())
                {
                    this.mode = mode;
                }
            });
            while this.update(cx, |this, cx| this.check_quietly(cx)).is_ok() {
                cx.background_executor().timer(CHECK_INTERVAL).await;
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(IDLE_POLL).await;
                let alive = this.update(cx, |this, cx| {
                    let wanted = this.mode == Mode::Auto && this.problem.is_none();
                    if wanted && this.ready.is_some() && idle_time() >= IDLE {
                        cx.emit(UpdatesEvent::Idle);
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn is_checking(&self) -> bool {
        matches!(self.status, Status::Checking | Status::Downloading(_))
    }

    /// 定时检查。手动更新时也查，但只处理必须更新的情况。
    fn check_quietly(&mut self, cx: &mut Context<Self>) {
        let download = match self.mode {
            Mode::Auto => Download::Always,
            Mode::Notify | Mode::Manual => Download::OnlyRequired,
        };
        self.check(download, self.mode == Mode::Manual, cx);
    }

    /// 用户点了“检查更新”。
    fn check_now(&mut self, cx: &mut Context<Self>) {
        let download = match self.mode {
            Mode::Auto => Download::Always,
            Mode::Notify | Mode::Manual => Download::OnlyRequired,
        };
        self.check(download, false, cx);
    }

    fn update_now(&mut self, cx: &mut Context<Self>) {
        if self.ready.is_some() {
            cx.emit(UpdatesEvent::RestartRequested);
        } else if !self.is_checking() {
            self.install_when_ready = true;
            self.check(Download::Always, false, cx);
        }
    }

    /// `quiet` 表示不告诉用户有新版本，除非必须更新。
    fn check(&mut self, download: Download, quiet: bool, cx: &mut Context<Self>) {
        if self.is_checking() {
            return;
        }
        self.status = Status::Checking;
        cx.notify();
        let channel = self.channel;
        let mut events = self.updater.check(channel, download);
        cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                let _ = this.update(cx, |this, cx| this.apply(channel, quiet, event, cx));
            }
        })
        .detach();
    }

    fn apply(&mut self, channel: Channel, quiet: bool, event: Event, cx: &mut Context<Self>) {
        let install =
            matches!(event, Event::Finished(_)) && std::mem::take(&mut self.install_when_ready);
        match event {
            Event::Downloading(percent) => self.status = Status::Downloading(percent),
            Event::Finished(Ok(Found { update, required })) => {
                self.status = Status::UpToDate;
                self.required = required;
                self.available = None;
                match update {
                    Some(Update::Downloaded(pending)) => {
                        self.ready = Some(pending);
                        self.problem = None;
                    }
                    Some(Update::Available(_)) if quiet => self.status = Status::Idle,
                    Some(Update::Available(pending)) => self.available = Some(pending),
                    None => {}
                }
                // 检查期间用户换了通道，按新通道再查一次。
                if channel != self.channel {
                    self.drop_unwanted();
                    self.check_quietly(cx);
                } else if install && self.ready.is_some() {
                    cx.emit(UpdatesEvent::RestartRequested);
                }
            }
            Event::Finished(Err(_)) if quiet => self.status = Status::Idle,
            Event::Finished(Err(error)) => {
                if install {
                    cx.emit(UpdatesEvent::Failed);
                }
                self.status = Status::Failed(error);
            }
        }
        cx.notify();
    }

    fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        self.mode = mode;
        drop(self.store.set_setting(MODE, mode.key().into()));
        if mode != Mode::Manual {
            self.check_quietly(cx);
        }
        cx.notify();
    }

    fn set_channel(&mut self, channel: Channel, cx: &mut Context<Self>) {
        self.channel = channel;
        drop(self.store.set_setting(CHANNEL, channel.key().into()));
        self.available = None;
        self.drop_unwanted();
        self.check_quietly(cx);
        cx.notify();
    }

    /// 换回正式版后，不再安装已经下载好的测试版。
    fn drop_unwanted(&mut self) {
        if self.channel == Channel::Stable
            && let Some(pending) = self.ready.take_if(|pending| pending.is_beta())
        {
            self.updater.discard(&pending);
        }
    }

    /// `minimized` 表示新版打开后不弹出窗口。
    pub fn restart(&mut self, minimized: bool, cx: &mut Context<Self>) {
        let Some(pending) = self.ready.clone() else {
            return;
        };
        // 更新程序会结束所有正在运行的 Nova AI，别的窗口里可能有任务。
        if !self.instances.alone() {
            cx.emit(UpdatesEvent::Failed);
            self.problem = Some(
                tr(
                    "另一个 Nova AI 窗口还开着，关掉它再更新。",
                    "Another Nova AI window is open. Close it before updating.",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        let saved = self.store.flush();
        cx.spawn(async move |this, cx| {
            let _ = saved.await;
            let _ = this.update(cx, |this, cx| {
                let args: &[&str] = if minimized { &[MINIMIZED] } else { &[] };
                match this.updater.install_after_exit(&pending, args) {
                    Ok(()) => cx.quit(),
                    Err(error) => {
                        this.problem = Some(error.into());
                        cx.emit(UpdatesEvent::Failed);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn status_text(&self) -> String {
        if let Status::Downloading(percent) = self.status {
            return format!("{} {percent}%", tr("正在下载新版本…", "Downloading…"));
        }
        if let Some(pending) = &self.ready {
            return format!(
                "{}{}",
                tr(
                    "新版本已下载好，重启后生效：",
                    "Ready to install after a restart: "
                ),
                pending.version()
            );
        }
        match (&self.status, &self.available) {
            (Status::Checking, _) => tr("正在检查更新…", "Checking for updates…").into(),
            (Status::Failed(error), _) => {
                format!("{}: {error}", tr("检查更新失败", "Update check failed"))
            }
            (_, Some(pending)) => {
                format!(
                    "{}{}",
                    tr("有新版本：", "Update available: "),
                    pending.version()
                )
            }
            (Status::UpToDate, None) => tr("已是最新版本。", "You are up to date.").into(),
            _ => String::new(),
        }
    }
}

impl Render for Updates {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let busy = self.is_checking();
        let heading = |text: &'static str| div().text_xl().child(text);
        let hint = |text: String| div().text_sm().text_color(muted).child(text);
        // 渲染时自己正被借用，不能用 sidebar_button。
        let restart = self.ready.is_some().then(|| {
            Button::new("settings-restart")
                .primary()
                .label(tr("重启更新", "Restart to update"))
                .on_click(cx.listener(|_, _, _, cx| cx.emit(UpdatesEvent::RestartRequested)))
        });
        let update = (self.ready.is_none() && self.available.is_some()).then(|| {
            Button::new("settings-update")
                .primary()
                .label(tr("更新", "Update"))
                .disabled(busy)
                .on_click(cx.listener(|this, _, _, cx| this.update_now(cx)))
        });
        let notes = self
            .ready
            .as_ref()
            .or(self.available.as_ref())
            .map(|pending| pending.notes().trim().to_string())
            .filter(|notes| !notes.is_empty());
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(heading(tr("更新", "Updates")))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(Mode::ALL.into_iter().map(|mode| {
                        Button::new(mode.key())
                            .label(match mode {
                                Mode::Auto => tr("自动", "Automatic"),
                                Mode::Notify => tr("只提醒", "Notify me"),
                                Mode::Manual => tr("手动", "Manual"),
                            })
                            .picked(mode == self.mode, cx)
                            .on_click(cx.listener(move |this, _, _, cx| this.set_mode(mode, cx)))
                    })),
            )
            .child(hint(
                match self.mode {
                    Mode::Auto => tr(
                        "在后台下载。电脑 10 分钟没人操作、也没有任务在跑时自动重启更新，否则下次打开时装上。",
                        "Downloads in the background. Installs when the computer has been idle for 10 minutes and nothing is running, or the next time you open Nova AI.",
                    ),
                    Mode::Notify => tr(
                        "有新版本时在左下角显示更新按钮，你点了才下载。",
                        "Shows an update button at the bottom left. Nothing downloads until you click it.",
                    ),
                    Mode::Manual => tr(
                        "只在你点“检查更新”时查看。必须更新的重要版本仍会下载。",
                        "Only when you check. Required updates still download.",
                    ),
                }
                .into(),
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(Channel::ALL.into_iter().map(|channel| {
                        Button::new(channel.key())
                            .label(match channel {
                                Channel::Stable => tr("正式版", "Stable"),
                                Channel::Beta => tr("测试版", "Beta"),
                            })
                            .picked(channel == self.channel, cx)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_channel(channel, cx)
                            }))
                    })),
            )
            .child(hint(match self.channel {
                Channel::Stable => tr(
                    "只接收测试过的版本。如果现在用的是更新的测试版，会保留它，等正式版追上再更新。",
                    "Only tested releases. If you are on a newer beta, you keep it until a stable release catches up.",
                ),
                Channel::Beta => tr(
                    "最早收到新功能，可能有问题。",
                    "Get new features first. They may have problems.",
                ),
            }.into()))
            .child(div().text_sm().child(format!(
                "{} {}",
                tr("当前版本", "Current version"),
                self.updater.version()
            )))
            .child(hint(self.status_text()))
            .children(notes.map(|notes| {
                div().text_sm().child(TextView::markdown("update-notes", notes).safe_links())
            }))
            .children(
                self.problem
                    .clone()
                    .map(|problem| div().text_sm().text_color(cx.theme().danger).child(problem)),
            )
            .child(
                div().flex().gap_2().children(restart).children(update).child(
                    Button::new("check-updates")
                        .label(tr("检查更新", "Check for updates"))
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| this.check_now(cx))),
                ),
            )
    }
}

#[cfg(test)]
pub mod tests {
    use gpui_kit::{App, AppContext as _, TestAppContext};
    use nova_store::Store;
    use nova_update::{Channel, Event, Found, Instances, Pending, Update, Updater};

    use super::{Mode, Shared, Status, Updates, blocked, get};

    /// 下载好了一个测试版，不联网。
    pub fn init_ready(store: Store, cx: &mut App) {
        let lock = std::env::temp_dir().join(format!("nova-ui-test-{}", uuid::Uuid::new_v4()));
        let updates = cx.new(|_| Updates {
            store,
            updater: Updater::fake("0.2.0"),
            instances: Instances::join(&lock).unwrap(),
            mode: Mode::Auto,
            channel: Channel::Beta,
            available: None,
            install_when_ready: false,
            required: false,
            status: Status::UpToDate,
            ready: Some(Pending::fake("0.3.0-beta.1")),
            problem: None,
        });
        cx.set_global(Shared(updates));
    }

    pub fn problem(cx: &App) -> Option<String> {
        let problem = get(cx)?.read(cx).problem.clone();
        problem.map(Into::into)
    }

    fn finished(update: Option<Update>, required: bool) -> Event {
        Event::Finished(Ok(Found { update, required }))
    }

    #[gpui_kit::test]
    fn required_updates_block_only_once_downloaded(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| init_ready(Store::in_memory().unwrap(), cx));
        let updates = cx.update(|cx| get(cx).unwrap());
        updates.update(cx, |this, cx| {
            this.ready = None;
            this.mode = Mode::Manual;
            let found = || Pending::fake("0.3.0-beta.1");
            // 手动模式的定时检查不打扰用户，自己点检查才显示。
            this.apply(
                Channel::Beta,
                true,
                finished(Some(Update::Available(found())), false),
                cx,
            );
            assert!(this.available.is_none());
            this.apply(
                Channel::Beta,
                false,
                finished(Some(Update::Available(found())), false),
                cx,
            );
            assert!(this.available.is_some());
            this.apply(Channel::Beta, true, Event::Finished(Err("断网".into())), cx);
            assert_eq!(this.status, Status::Idle);
            this.required = true;
            // 点更新按钮：先下载，期间不会锁住。
            this.update_now(cx);
            assert!(this.install_when_ready);
        });
        cx.update(|cx| assert!(!blocked(cx), "还没下载好，不能锁住"));
        updates.update(cx, |this, cx| {
            let found = Update::Downloaded(Pending::fake("0.3.0-beta.1"));
            this.apply(Channel::Beta, true, finished(Some(found), true), cx);
        });
        cx.update(|cx| assert!(blocked(cx)));
    }

    #[gpui_kit::test]
    fn leaving_beta_drops_the_downloaded_beta(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let store = Store::in_memory().unwrap();
        cx.update(|cx| init_ready(store.clone(), cx));
        let updates = cx.update(|cx| get(cx).unwrap());
        updates.update(cx, |this, cx| {
            this.apply(Channel::Beta, false, Event::Downloading(40), cx);
            assert_eq!(this.status, Status::Downloading(40));
            // 下载途中换通道，等下载结束再处理。
            this.set_channel(Channel::Stable, cx);
            assert!(this.ready.is_none());
            let beta = Update::Downloaded(Pending::fake("0.3.0-beta.2"));
            this.apply(Channel::Beta, false, finished(Some(beta), false), cx);
            assert!(this.ready.is_none());
            assert_eq!(this.status, Status::Checking, "按新通道重新检查");
        });
        let saved = futures_executor::block_on(store.setting(super::CHANNEL));
        assert_eq!(saved.unwrap().unwrap().as_deref(), Some("stable"));
    }
}
