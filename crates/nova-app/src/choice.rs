//! 几个按钮里选一个。控件自带的选中样子只深一点点，看不出选了哪个，这里加一圈明显的边框。

use gpui_kit::component::{ActiveTheme as _, Selectable as _, button::Button};
use gpui_kit::{App, Styled as _, prelude::FluentBuilder as _};

pub trait Choice {
    fn picked(self, picked: bool, cx: &App) -> Self;
}

impl Choice for Button {
    fn picked(self, picked: bool, cx: &App) -> Self {
        self.selected(picked)
            .aria_selected(picked)
            .when(picked, |this| {
                this.border_1().border_color(cx.theme().primary)
            })
    }
}
