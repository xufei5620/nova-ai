//! 自动更新。安装包和替换文件交给 Velopack，这里负责下载源、通道和旧安装包的清理。

mod idle;
mod instances;
#[cfg(any(windows, test))]
mod legacy;
mod source;

use std::{path::Path, sync::mpsc, thread};

use futures_channel::mpsc::{UnboundedReceiver, unbounded};
use velopack::{
    Error, UpdateCheck, UpdateManager, UpdateOptions, VelopackApp, VelopackAsset,
    locator::{LocationContext, auto_locate_app_manifest},
    sources::UpdateSource,
};

pub use idle::idle_time;
pub use instances::Instances;
use source::ReleaseSource;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Stable,
    Beta,
}

impl Channel {
    pub const ALL: [Self; 2] = [Self::Stable, Self::Beta];

    /// 同时是打包时的通道名和设置里存的值。
    pub fn key(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.key() == key)
    }
}

/// 已经下载好、等待重启安装的新版本。
#[derive(Debug, Clone)]
pub struct Pending(Box<VelopackAsset>);

impl Pending {
    pub fn version(&self) -> &str {
        &self.0.Version
    }

    /// Markdown 格式的更新说明，可能是空的。
    pub fn notes(&self) -> &str {
        &self.0.NotesMarkdown
    }

    pub fn is_beta(&self) -> bool {
        self.version().contains('-')
    }

    /// 界面测试用，不能真的安装。
    pub fn fake(version: &str) -> Self {
        Self(Box::new(VelopackAsset {
            Version: version.into(),
            ..Default::default()
        }))
    }
}

/// 一次检查的结果。
#[derive(Debug, Default)]
pub struct Found {
    /// 比现在新的版本。
    pub update: Option<Update>,
    /// 现在的版本低于发布者设的最低可用版本。
    pub required: bool,
}

#[derive(Debug)]
pub enum Update {
    /// 还没下载。
    Available(Pending),
    Downloaded(Pending),
}

#[derive(Debug)]
pub enum Event {
    /// 有新版本，正在下载，数值是百分比。
    Downloading(u8),
    /// 检查结束，要下载的也下载好了。
    Finished(Result<Found, String>),
}

/// 什么时候下载。低于最低可用版本时总是下载。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Download {
    Always,
    OnlyRequired,
}

/// 处理安装程序的调用，并装上已经下载好的更新。要放在 `main` 最前面：
/// 安装、更新和卸载时进程会在这里直接退出。
///
/// 替换文件时 Velopack 会结束所有正在运行的实例，所以只有没有别的实例时才自动安装。
pub fn startup(alone: bool) -> Option<Updater> {
    let mut restarted = false;
    {
        let mut app = VelopackApp::build()
            .set_auto_apply_on_startup(alone)
            .on_restarted(|_| restarted = true);
        #[cfg(windows)]
        {
            app = app.on_after_install_fast_callback(|_| legacy::remove());
        }
        app.run();
    }
    let updater = Updater::new(restarted)?;
    // 安装时旧版可能还开着，那时删不掉，之后每次启动再试。
    #[cfg(windows)]
    legacy::remove();
    Some(updater)
}

#[derive(Clone)]
pub struct Updater {
    version: String,
    restarted: bool,
}

fn manager(source: impl UpdateSource + 'static, channel: &str) -> Result<UpdateManager, Error> {
    let options = UpdateOptions {
        ExplicitChannel: Some(channel.into()),
        ..Default::default()
    };
    UpdateManager::new(source, Some(options), None)
}

impl Updater {
    /// 不是用安装包装的（比如 `cargo run`）就没有自动更新。
    fn new(restarted: bool) -> Option<Self> {
        let manager = manager(ReleaseSource::new().ok()?, Channel::Stable.key()).ok()?;
        Some(Self {
            version: manager.get_current_version_as_string(),
            restarted,
        })
    }

    /// 界面测试用，检查和安装都会报错。
    pub fn fake(version: &str) -> Self {
        Self {
            version: version.into(),
            restarted: false,
        }
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    /// 用户没选过通道时，跟着安装的版本走。
    pub fn default_channel(&self) -> Channel {
        if self.version.contains('-') {
            Channel::Beta
        } else {
            Channel::Stable
        }
    }

    /// 之前下载好、还没装上的版本。
    pub fn pending(&self) -> Option<Pending> {
        manager(ReleaseSource::new().ok()?, Channel::Stable.key())
            .ok()?
            .get_update_pending_restart()
            .map(|asset| Pending(Box::new(asset)))
    }

    /// 刚刚尝试过更新，但启动的还是旧版。
    pub fn last_update_failed(&self) -> bool {
        self.restarted && self.pending().is_some()
    }

    /// 在单独的线程上检查，需要时下载。
    pub fn check(&self, channel: Channel, download: Download) -> UnboundedReceiver<Event> {
        let (sender, receiver) = unbounded();
        thread::spawn(move || {
            let result = check(channel, download, |percent| {
                let _ = sender.unbounded_send(Event::Downloading(percent));
            });
            let _ = sender.unbounded_send(Event::Finished(result.map_err(|e| e.to_string())));
        });
        receiver
    }

    /// 启动更新程序。它等本进程退出后替换文件，再打开新版，所以调用后要尽快退出。
    ///
    /// `args` 是打开新版时带的参数。
    pub fn install_after_exit(&self, pending: &Pending, args: &[&str]) -> Result<(), String> {
        manager(
            ReleaseSource::new().map_err(|e| e.to_string())?,
            Channel::Stable.key(),
        )
        .and_then(|m| m.wait_exit_then_apply_updates(&*pending.0, false, true, args))
        .map_err(|e| e.to_string())
    }

    /// 删掉下载好的版本，下次启动就不会装上它。
    pub fn discard(&self, pending: &Pending) {
        if let Ok(locator) = auto_locate_app_manifest(LocationContext::FromCurrentExe)
            && let Some(name) = Path::new(&pending.0.FileName).file_name()
        {
            let _ = std::fs::remove_file(locator.get_packages_dir().join(name));
        }
    }
}

fn check(
    channel: Channel,
    download: Download,
    progress: impl Fn(u8) + Sync,
) -> Result<Found, Error> {
    let source = ReleaseSource::new().map_err(|e| Error::Other(e.to_string()))?;
    let min_version = source.min_version();
    let manager = manager(source, channel.key())?;
    let UpdateCheck::UpdateAvailable(update) = manager.check_for_updates()? else {
        return Ok(Found::default());
    };
    let required = min_version
        .get()
        .is_some_and(|min| manager.get_current_version() < *min);
    if download == Download::OnlyRequired && !required {
        return Ok(Found {
            update: Some(Update::Available(Pending(Box::new(
                update.TargetFullRelease,
            )))),
            required,
        });
    }
    progress(0);
    thread::scope(|scope| {
        let (sender, receiver) = mpsc::channel::<i16>();
        let progress = &progress;
        scope.spawn(move || {
            for percent in receiver {
                progress(percent.clamp(0, 100) as u8);
            }
        });
        manager.download_updates(&update, Some(sender))
    })?;
    Ok(Found {
        update: Some(Update::Downloaded(Pending(Box::new(
            update.TargetFullRelease,
        )))),
        required,
    })
}

#[cfg(test)]
mod tests {
    use super::{Channel, Updater};

    #[test]
    fn channel_follows_the_installed_version() {
        for (version, channel) in [
            ("0.2.0", Channel::Stable),
            ("0.2.0-beta.3", Channel::Beta),
            ("0.2.0-alpha.12", Channel::Beta),
        ] {
            assert_eq!(Updater::fake(version).default_channel(), channel);
        }
        assert_eq!(Channel::from_key("beta"), Some(Channel::Beta));
        assert_eq!(Channel::from_key(""), None);
    }
}
