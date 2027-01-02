//! 各家公司的官方标志。来源和使用范围见 `assets/brands/README.md`。

use gpui_kit::{Styled as _, component::Icon, rgb};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Brand {
    DeepSeek,
    OpenAi,
    Anthropic,
    /// Claude 产品的标志，用于 Claude Code。Codex 用 `OpenAi`。
    Claude,
    /// 用于 Grok Build。
    Grok,
    /// 用于 WorkBuddy，取自它的命令行程序 CodeBuddy Code。
    WorkBuddy,
}

impl Brand {
    /// 黑白标志跟随文字颜色，彩色标志用品牌色，在明暗主题下都看得清。
    pub fn icon(self) -> Icon {
        let (svg, color): (&[u8], _) = match self {
            Self::DeepSeek => (
                include_bytes!("../assets/brands/deepseek.svg"),
                Some(0x4D6BFE),
            ),
            Self::OpenAi => (include_bytes!("../assets/brands/openai.svg"), None),
            Self::Anthropic => (include_bytes!("../assets/brands/anthropic.svg"), None),
            Self::Grok => (include_bytes!("../assets/brands/grok.svg"), None),
            Self::WorkBuddy => (
                include_bytes!("../assets/brands/codebuddy.svg"),
                Some(0x00BC90),
            ),
            Self::Claude => (
                include_bytes!("../assets/brands/claude.svg"),
                Some(0xD97757),
            ),
        };
        let icon = Icon::default().data(svg);
        match color {
            Some(color) => icon.text_color(rgb(color)),
            None => icon,
        }
    }
}
