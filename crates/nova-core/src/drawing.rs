use std::sync::Arc;

use crate::{ImageKind, tr};

/// 想要的画面形状。具体尺寸由各个模型决定。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Shape {
    /// 由模型决定。
    #[default]
    Auto,
    Square,
    Landscape,
    Portrait,
}

impl Shape {
    pub const ALL: [Self; 4] = [Self::Auto, Self::Square, Self::Landscape, Self::Portrait];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => tr("自动", "Auto"),
            Self::Square => tr("方形", "Square"),
            Self::Landscape => tr("横图", "Landscape"),
            Self::Portrait => tr("竖图", "Portrait"),
        }
    }
}

/// 画面的宽高比。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Ratio {
    /// 由模型决定。
    #[default]
    Auto,
    /// 宽和高的比例，例如 16 比 9。
    Sides(u32, u32),
}

impl Ratio {
    pub const ALL: [Self; 9] = [
        Self::Auto,
        Self::Sides(1, 1),
        Self::Sides(3, 4),
        Self::Sides(2, 3),
        Self::Sides(9, 16),
        Self::Sides(4, 3),
        Self::Sides(3, 2),
        Self::Sides(16, 9),
        Self::Sides(21, 9),
    ];

    pub fn label(self) -> String {
        match self {
            Self::Auto => tr("自动", "Auto").into(),
            Self::Sides(width, height) => format!("{width}:{height}"),
        }
    }
}

/// 图片有多大。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Scale {
    #[default]
    Standard,
    Double,
    Quad,
}

impl Scale {
    pub const ALL: [Self; 3] = [Self::Standard, Self::Double, Self::Quad];

    pub fn label(self) -> &'static str {
        match self {
            Self::Standard => tr("标准", "Standard"),
            Self::Double => "2K",
            Self::Quad => "4K",
        }
    }

    /// 这个比例对应的宽和高。接口要求边长是 16 的倍数，最长 3840，总共不超过约 830 万像素。
    pub fn pixels(self, ratio: Ratio) -> Option<(u32, u32)> {
        let Ratio::Sides(width, height) = ratio else {
            return None;
        };
        let sizes = match (width.max(height), width.min(height)) {
            (1, 1) => [(1024, 1024), (2048, 2048), (2880, 2880)],
            (4, 3) => [(1408, 1056), (2048, 1536), (3264, 2448)],
            (3, 2) => [(1536, 1024), (2496, 1664), (3456, 2304)],
            (16, 9) => [(1792, 1008), (2048, 1152), (3840, 2160)],
            (21, 9) => [(1904, 816), (2352, 1008), (3808, 1632)],
            _ => return None,
        };
        let (long, short) = sizes[self as usize];
        Some(if width >= height {
            (long, short)
        } else {
            (short, long)
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Quality {
    #[default]
    Auto,
    Low,
    Medium,
    High,
    Higher,
    Highest,
}

impl Quality {
    pub const ALL: [Self; 6] = [
        Self::Auto,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Higher,
        Self::Highest,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => tr("自动", "Auto"),
            Self::Low => tr("低", "Low"),
            Self::Medium => tr("中", "Medium"),
            Self::High => tr("高", "High"),
            Self::Higher => tr("很高", "Higher"),
            Self::Highest => tr("最高", "Highest"),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Backdrop {
    #[default]
    Auto,
    Opaque,
    Transparent,
}

impl Backdrop {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Opaque, Self::Transparent];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => tr("自动", "Auto"),
            Self::Opaque => tr("不透明", "Opaque"),
            Self::Transparent => tr("透明", "Transparent"),
        }
    }
}

/// 图片里的一块，用占整张图的比例表示，都在 0 和 1 之间。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

/// 发给模型的一张图。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub kind: ImageKind,
    pub data: Arc<[u8]>,
}

/// 一次画图的全部要求。模型做不到的设置会被忽略。
#[derive(Debug, Clone, PartialEq)]
pub struct Drawing {
    pub prompt: String,
    pub ratio: Ratio,
    pub scale: Scale,
    pub count: u32,
    pub quality: Quality,
    pub backdrop: Backdrop,
    /// 文件格式。没有指定时由模型决定，通常是 PNG。
    pub format: Option<ImageKind>,
    /// JPEG 和 WebP 压缩后的质量，0 到 100。
    pub compression: Option<u8>,
    /// 参考图。有图时就是改图。
    pub pictures: Vec<Picture>,
    /// 只改第一张参考图里的这一块。
    pub area: Option<Area>,
}

impl Drawing {
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            ratio: Ratio::default(),
            scale: Scale::default(),
            count: 1,
            quality: Quality::default(),
            backdrop: Backdrop::default(),
            format: None,
            compression: None,
            pictures: Vec::new(),
            area: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_follow_the_rules_of_the_service() {
        for ratio in Ratio::ALL {
            let Ratio::Sides(w, h) = ratio else {
                assert_eq!(Scale::Quad.pixels(ratio), None);
                continue;
            };
            for scale in Scale::ALL {
                let (width, height) = scale.pixels(ratio).unwrap();
                assert!(width % 16 == 0 && height % 16 == 0, "{width}x{height}");
                assert!(width.max(height) <= 3840 && width * height <= 3840 * 2160);
                let (wanted, got) = (w as f32 / h as f32, width as f32 / height as f32);
                assert!((wanted / got - 1.).abs() < 0.01, "{width}x{height}");
            }
        }
    }
}
