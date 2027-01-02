//! 模型属于哪家厂商，以及一句话说明。

use gpui_kit::{assets::IconName as Lucide, component::Icon};
use nova_core::tr;

use crate::{brand::Brand, model::Provider};

/// 一个中转接口会提供多家的模型，所以按模型名称认厂商，认不出的归到接口名下。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vendor {
    OpenAi,
    Xai,
    Google,
    ByteDance,
    Alibaba,
    Kuaishou,
    MiniMax,
    Shengshu,
    BlackForest,
    Other(Provider),
}

impl Vendor {
    pub fn of(provider: Provider, model: &str) -> Self {
        let model = model.to_lowercase();
        let has = |words: &[&str]| words.iter().any(|word| model.contains(word));
        if has(&["gpt", "dall-e", "sora"]) {
            Self::OpenAi
        } else if has(&["grok"]) {
            Self::Xai
        } else if has(&["gemini", "imagen", "veo", "nano-banana"]) {
            Self::Google
        } else if has(&["doubao", "jimeng", "seedream", "seedance"]) {
            Self::ByteDance
        } else if has(&["qwen", "wan2", "wanx"]) {
            Self::Alibaba
        } else if has(&["kling"]) {
            Self::Kuaishou
        } else if has(&["hailuo", "minimax"]) {
            Self::MiniMax
        } else if has(&["vidu"]) {
            Self::Shengshu
        } else if has(&["flux"]) {
            Self::BlackForest
        } else {
            Self::Other(provider)
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::OpenAi => "OpenAI",
            Self::Xai => "xAI",
            Self::Google => "Google",
            Self::ByteDance => tr("字节跳动", "ByteDance"),
            Self::Alibaba => tr("通义", "Alibaba"),
            Self::Kuaishou => tr("可灵", "Kling"),
            Self::MiniMax => "MiniMax",
            Self::Shengshu => "Vidu",
            Self::BlackForest => "FLUX",
            Self::Other(provider) => provider.label(),
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Self::OpenAi => Brand::OpenAi.icon(),
            Self::Xai => Brand::Grok.icon(),
            Self::Other(provider) => provider.icon(),
            _ => Icon::new(Lucide::Sparkles),
        }
    }
}

/// 帮不熟悉型号的人挑模型。不认识的不说。
pub fn note(model: &str) -> Option<&'static str> {
    let model = model.to_lowercase();
    if model.contains("gpt-image") {
        return Some(if model.contains("sunburst") {
            tr("最精细，改图最准", "Finest detail and edits")
        } else if model.contains("flare") {
            tr("快，日常够用", "Fast, good for everyday use")
        } else {
            tr("可选的设置较少", "Fewer settings")
        });
    }
    if model.contains("minimax-h3") {
        return Some(if model.contains("fast") {
            tr("出片快，能指定首帧", "Faster, can start from a picture")
        } else {
            tr("能指定首帧", "Can start from a picture")
        });
    }
    if model.contains("nano-banana") || (model.contains("gemini") && model.contains("image")) {
        return Some(if model.contains("2.5") || model == "nano-banana" {
            tr("上一代", "Older")
        } else if model.contains("lite") {
            tr("能参考多张图", "Takes many pictures")
        } else if model.contains("pro") {
            tr("适合带文字、细节多的图", "Good at text and detail")
        } else {
            tr("能参考多张图，最大 4K", "Takes many pictures, up to 4K")
        });
    }
    if model.contains("grok-imagine") && !model.contains("video") {
        return Some(tr(
            "比例由模型决定，不能改图",
            "Picks the ratio itself, cannot edit",
        ));
    }
    if model.contains("jimeng") {
        return Some(tr("不能改图", "Cannot edit"));
    }
    if model.contains("grok-imagine-video") {
        return Some(if model.contains("lite") {
            tr("能指定首帧", "Can start from a picture")
        } else if model.contains("1.5") {
            tr(
                "画面和声音最好，能指定首尾帧",
                "Best picture and sound, first and last frames",
            )
        } else {
            tr("能把做好的视频往后接", "Can extend finished videos")
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_models_by_company() {
        let vendor = |model| Vendor::of(Provider::Custom, model);
        assert_eq!(vendor("gpt-image-2.6-flare"), Vendor::OpenAi);
        assert_eq!(vendor("grok-imagine-video"), Vendor::Xai);
        assert_eq!(vendor("gemini-3-pro-image"), Vendor::Google);
        assert_eq!(vendor("nano-banana-3"), Vendor::Google);
        assert_eq!(vendor("jimeng_high_aes_general_v21_L"), Vendor::ByteDance);
        assert_eq!(vendor("minimax-h3-fast"), Vendor::MiniMax);
        assert_eq!(vendor("my-draw"), Vendor::Other(Provider::Custom));
    }
}
