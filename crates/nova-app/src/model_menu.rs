//! 输入框旁的模型选择。

use std::rc::Rc;

use gpui_kit::{
    component::{
        Sizable as _,
        button::{Button, ButtonVariants as _},
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    },
    prelude::*,
    *,
};
use nova_core::tr;

use crate::model::{Provider, SharedModels};

type Choose = Rc<dyn Fn(Provider, &str, &mut Window, &mut App)>;
type OpenSettings = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone)]
pub struct ModelMenu {
    pub models: SharedModels,
    pub choose: Choose,
    pub choose_drawing: Choose,
    pub open_settings: OpenSettings,
}

impl ModelMenu {
    /// 当前模型，点开可以换成其他已配置的提供商和它们的模型。
    pub fn button(&self) -> AnyElement {
        let models = self.models.borrow();
        let active = models.active;
        let current = models.ready.get(&active);
        let label = match current {
            Some(config) => config.model().to_string(),
            None => tr("设置模型", "Set up a model").to_string(),
        };
        let choices: Vec<_> = models
            .ready
            .iter()
            .map(|(provider, config)| {
                let mut names = models
                    .available
                    .get(provider)
                    .map(|list| list.chat.clone())
                    .unwrap_or_default();
                let chosen = config.model().to_string();
                if !names.contains(&chosen) {
                    names.insert(0, chosen.clone());
                }
                (*provider, chosen, Rc::new(names))
            })
            .collect();
        let (choose, open_settings) = (self.choose.clone(), self.open_settings.clone());
        Button::new("model")
            .ghost()
            .small()
            .when(current.is_some(), |button| button.icon(active.icon()))
            .label(label)
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, window, cx| {
                let mut menu = menu;
                for (provider, chosen, names) in &choices {
                    let (provider, names) = (*provider, names.clone());
                    let checked = (provider == active).then(|| chosen.clone());
                    let choose = choose.clone();
                    let list = move |menu: PopupMenu| {
                        names.iter().fold(menu, |menu, name| {
                            let (choose, model) = (choose.clone(), name.clone());
                            menu.item(
                                PopupMenuItem::new(name.clone())
                                    .checked(checked.as_ref() == Some(name))
                                    .on_click(move |_, window, cx| {
                                        choose(provider, &model, window, cx)
                                    }),
                            )
                        })
                    };
                    menu = menu.submenu_with_icon(
                        Some(provider.icon()),
                        provider.label(),
                        window,
                        cx,
                        move |menu, _, _| list(menu.scrollable(true).max_h(px(360.))),
                    );
                }
                let open_settings = open_settings.clone();
                menu.item(
                    PopupMenuItem::new(tr("设置模型…", "Model settings…"))
                        .on_click(move |_, window, cx| open_settings(window, cx)),
                )
            })
            .into_any_element()
    }

    /// 画图用的模型。不影响聊天用的模型。
    pub fn drawing_button(&self) -> Option<AnyElement> {
        let models = self.models.borrow();
        let (active, current) = models.drawing()?;
        let choices = Rc::new(models.drawing_models());
        let choose = self.choose_drawing.clone();
        let button = Button::new("drawing-model")
            .ghost()
            .small()
            .icon(active.icon())
            .label(current.clone())
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, _, _| {
                let mut menu = menu.scrollable(true).max_h(px(360.));
                for (provider, names) in choices.iter() {
                    menu = menu.label(provider.label());
                    for name in names {
                        let (choose, provider, model) = (choose.clone(), *provider, name.clone());
                        menu = menu.item(
                            PopupMenuItem::new(name.clone())
                                .checked(provider == active && *name == current)
                                .on_click(move |_, window, cx| {
                                    choose(provider, &model, window, cx)
                                }),
                        );
                    }
                }
                menu
            });
        Some(button.into_any_element())
    }
}
