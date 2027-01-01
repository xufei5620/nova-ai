use crate::tr;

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
