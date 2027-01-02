use std::{fmt, io, path::PathBuf};

use nova_core::tr;

use crate::Source;

#[derive(Debug)]
pub enum Error {
    /// 这些程序还开着，它们会在内存里保留旧的登录和设置。让用户退出后再试。
    Running(Vec<String>),
    /// 设置文件不是合法的格式。没有动它。
    Unreadable {
        path: PathBuf,
        reason: String,
    },
    /// Nova 的地址或密钥不能用。
    Endpoint,
    Io(io::Error),
    Network(String),
    /// 照现在的速度要下很久。
    Slow,
    /// 每个能下载的地方都试过了，后面是各自的原因。
    Everywhere(Vec<(Source, Error)>),
    Cancelled,
    /// 下载的文件和官方公布的不一致，或签名不对。已经删掉。
    Untrusted(String),
    /// 需要管理员同意，用 `install_as_admin` 再试。
    NeedsAdmin,
    /// 安装程序没有成功，里面是给用户看的说明。
    Install(String),
    NotInstalled,
    /// 这个系统不支持。
    Unsupported,
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl std::error::Error for Error {}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::Running(names) => {
                return write!(
                    f,
                    "{}: {}",
                    tr(
                        "请先完全退出这些程序再切换",
                        "Quit these apps completely before switching"
                    ),
                    names.join(", ")
                );
            }
            Self::Unreadable { path, reason } => {
                return write!(
                    f,
                    "{} ({}): {reason}",
                    tr(
                        "设置文件的格式有错，没有改动它",
                        "The settings file is malformed and was left unchanged"
                    ),
                    path.display()
                );
            }
            Self::Io(error) => {
                return write!(
                    f,
                    "{}: {error}",
                    tr("读写文件失败", "Cannot read or write a file")
                );
            }
            Self::Network(reason) => {
                return write!(f, "{}: {reason}", tr("下载失败", "Download failed"));
            }
            Self::Untrusted(reason) => {
                return write!(
                    f,
                    "{}: {reason}",
                    tr(
                        "下载的文件没有通过安全检查，已经删除",
                        "The download failed a security check and was deleted"
                    )
                );
            }
            Self::Install(reason) => return f.write_str(reason),
            Self::Everywhere(reasons) => {
                let reasons = reasons.iter().map(|(source, reason)| {
                    // 前面已经说了是下载失败，这里只留原因。
                    match reason {
                        Self::Network(reason) => format!("{}: {reason}", source.name()),
                        reason => format!("{}: {reason}", source.name()),
                    }
                });
                let reasons: Vec<_> = reasons.collect();
                return write!(
                    f,
                    "{} ({})",
                    tr("几个下载地址都没有成功", "Every download address failed"),
                    reasons.join("; ")
                );
            }
            Self::Slow => tr("下载太慢", "The download is too slow"),
            Self::Endpoint => tr(
                "服务地址或密钥不正确",
                "The service address or key is invalid",
            ),
            Self::Cancelled => tr("已取消", "Cancelled"),
            Self::NeedsAdmin => tr(
                "安装需要管理员同意",
                "Administrator approval is needed to install",
            ),
            Self::NotInstalled => tr("还没有安装", "Not installed"),
            Self::Unsupported => tr("这个系统不支持", "Not supported on this system"),
        };
        f.write_str(text)
    }
}
