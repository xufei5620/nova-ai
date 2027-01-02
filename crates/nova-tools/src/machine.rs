use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{Settings, process};

type Running = Arc<dyn Fn(Settings) -> Vec<String> + Send + Sync>;

/// 当前用户的文件夹和环境变量。集中在这里，测试可以换成临时文件夹。
#[derive(Clone)]
pub struct Machine {
    /// 用户文件夹。
    pub home: PathBuf,
    /// Windows 的 `%LOCALAPPDATA%`。
    pub local: PathBuf,
    /// Nova 放备份、切换记录和收好的登录的地方。
    pub store: PathBuf,
    pub env: BTreeMap<String, String>,
    /// 正在使用某份设置的程序。
    pub running: Running,
}

impl Machine {
    pub fn current(store: PathBuf) -> io::Result<Self> {
        let env: BTreeMap<_, _> = std::env::vars_os()
            .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
            .collect();
        let home = std::env::home_dir()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home directory"))?;
        let local = match env.get("LOCALAPPDATA") {
            Some(path) => path.into(),
            None => home.join("AppData/Local"),
        };
        Ok(Self {
            home,
            local,
            store,
            env,
            running: Arc::new(process::running),
        })
    }

    pub(crate) fn env(&self, name: &str) -> Option<&str> {
        self.env
            .get(name)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
    }

    fn dir(&self, variable: &str, default: &str) -> PathBuf {
        match self.env(variable) {
            Some(path) => path.into(),
            None => self.home.join(default),
        }
    }

    pub(crate) fn codex_home(&self) -> PathBuf {
        self.dir("CODEX_HOME", ".codex")
    }

    pub(crate) fn settings_file(&self, settings: Settings) -> PathBuf {
        match settings {
            Settings::Codex => self.codex_home().join("config.toml"),
            Settings::ClaudeCode => self
                .dir("CLAUDE_CONFIG_DIR", ".claude")
                .join("settings.json"),
        }
    }

    pub(crate) fn store(&self, name: impl AsRef<Path>) -> PathBuf {
        self.store.join(name)
    }
}
