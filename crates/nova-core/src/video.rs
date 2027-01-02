use crate::{Picture, Ratio};

/// 视频的清晰度，数字是短边的像素。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Resolution {
    #[default]
    P480,
    P720,
    P768,
    P1080,
}

impl Resolution {
    pub fn label(self) -> &'static str {
        match self {
            Self::P480 => "480p",
            Self::P720 => "720p",
            Self::P768 => "768p",
            Self::P1080 => "1080p",
        }
    }

    /// 这个比例对应的宽和高。没有指定比例时按横屏。
    pub fn pixels(self, ratio: Ratio) -> (u32, u32) {
        let short = match self {
            Self::P480 => 480,
            Self::P720 => 720,
            Self::P768 => 768,
            Self::P1080 => 1080,
        };
        let (width, height) = match ratio {
            Ratio::Auto => (16, 9),
            Ratio::Sides(width, height) => (width, height),
        };
        // 视频的边长要是偶数。
        let long = |a: u32, b: u32| (short * a).div_ceil(b).next_multiple_of(2);
        if width >= height {
            (long(width, height), short)
        } else {
            (short, long(height, width))
        }
    }
}

/// 一次做视频的全部要求。模型做不到的设置会被忽略。
#[derive(Debug, Clone, PartialEq)]
pub struct Film {
    pub prompt: String,
    pub ratio: Ratio,
    pub resolution: Resolution,
    pub seconds: u32,
    pub sound: bool,
    /// 视频从这张图开始。这时画面比例跟着图走。
    pub first: Option<Picture>,
    /// 视频到这张图结束。
    pub last: Option<Picture>,
    /// 只参考里面的人和物，不当作某一帧。不能和首帧、尾帧一起用。
    pub references: Vec<Picture>,
}

impl Film {
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            ratio: Ratio::default(),
            resolution: Resolution::default(),
            seconds: 8,
            sound: true,
            first: None,
            last: None,
            references: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_keep_the_short_side() {
        let size = |w, h, r: Resolution| r.pixels(Ratio::Sides(w, h));
        assert_eq!(size(16, 9, Resolution::P480), (854, 480));
        assert_eq!(size(9, 16, Resolution::P720), (720, 1280));
        assert_eq!(size(1, 1, Resolution::P1080), (1080, 1080));
        assert_eq!(Resolution::P1080.pixels(Ratio::Auto), (1920, 1080));
    }
}
