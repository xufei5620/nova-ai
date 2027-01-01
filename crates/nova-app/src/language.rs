use gpui_kit::App;
use nova_core::{Language, set_language, tr};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LanguageChoice {
    #[default]
    System,
    Chinese,
    English,
}

impl LanguageChoice {
    pub const ALL: [Self; 3] = [Self::System, Self::Chinese, Self::English];

    pub fn label(self) -> &'static str {
        match self {
            Self::System => tr("跟随系统", "System"),
            Self::Chinese => "中文",
            Self::English => "English",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Chinese => "zh",
            Self::English => "en",
        }
    }

    pub fn from_key(key: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|c| c.key() == key)
            .unwrap_or_default()
    }

    /// 切换应用和组件库的文字，并重画所有窗口。
    pub fn apply(self, cx: &mut App) {
        let chinese = match self {
            Self::System => sys_locale::get_locale().is_none_or(|l| l.starts_with("zh")),
            Self::Chinese => true,
            Self::English => false,
        };
        let (language, locale) = if chinese {
            (Language::Chinese, "zh-CN")
        } else {
            (Language::English, "en")
        };
        set_language(language);
        gpui_kit::component::set_locale(locale);
        cx.refresh_windows();
    }
}
