//! 输入框右下角：快速模式的闪电，和合在一起的模型与思考强度。

use gpui_kit::{
    component::{
        ActiveTheme as _, Icon, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        popover::Popover,
        slider::{Slider, SliderEvent, SliderState},
    },
    prelude::*,
    *,
};
use nova_agents::{AgentKind, ConfigOption};
use nova_core::tr;

use super::labels::{choice_label, effort_hint, model_hint, speed_hint};

/// 选了新的值。`category` 是选项的类别。
pub struct Chosen {
    pub category: &'static str,
    pub value: String,
}

pub struct ModelPicker {
    kind: AgentKind,
    model: Option<ConfigOption>,
    effort: Option<ConfigOption>,
    speed: Option<ConfigOption>,
    slider: Entity<SliderState>,
    /// 正在看模型列表，否则是思考强度。
    listing: bool,
    _subscription: Subscription,
}

impl EventEmitter<Chosen> for ModelPicker {}

/// 实心的闪电，开着快速模式时用。
fn bolt() -> Icon {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><path d="M15.914 4a1.5 1.5 0 00-2.474-1.561l-9 9A1.5 1.5 0 005.5 14h4.002a.5.5 0 01.471.666L8.086 20a1.5 1.5 0 002.475 1.56l9-9A1.5 1.5 0 0018.5 10h-3.997a.5.5 0 01-.472-.667z"/></svg>"#;
    Icon::default().data(SVG)
}

/// 说明里只写了模型名，不是一句话。
fn is_name(text: &str) -> bool {
    (1..=24).contains(&text.len()) && !text.contains('·') && !text.ends_with('.')
}

fn position(option: &ConfigOption) -> usize {
    let at = option
        .choices
        .iter()
        .position(|c| c.value == option.current);
    at.unwrap_or(0)
}

/// 最高一档特别费额度，换个颜色提醒。
fn effort_color(value: &str, cx: &App) -> Hsla {
    match value {
        "ultra" => cx.theme().magenta,
        _ => cx.theme().muted_foreground,
    }
}

impl ModelPicker {
    pub fn new(kind: AgentKind, cx: &mut Context<Self>) -> Self {
        let slider = cx.new(|_| SliderState::new().min(0.).max(1.).step(1.));
        let subscription = cx.subscribe(&slider, |this, _, event, cx| {
            let value = match event {
                // 拖动时先显示，松手才算选定，免得一路上的每一档都发给它。
                SliderEvent::Change(_) => return cx.notify(),
                SliderEvent::Release(value) => value.end(),
            };
            let Some(option) = &this.effort else { return };
            if let Some(choice) = option.choices.get(value.round() as usize) {
                this.choose("thought_level", choice.value.clone(), cx);
            }
        });
        Self {
            kind,
            model: None,
            effort: None,
            speed: None,
            slider,
            listing: false,
            _subscription: subscription,
        }
    }

    /// 换成最新的选项。
    pub fn sync(
        &mut self,
        kind: AgentKind,
        options: &[ConfigOption],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let find = |category: &str| {
            let option = options.iter().find(|o| o.category == category);
            option.filter(|option| !option.choices.is_empty()).cloned()
        };
        let (model, effort, speed) = (find("model"), find("thought_level"), find("speed"));
        if self.kind == kind && self.model == model && self.effort == effort && self.speed == speed
        {
            return;
        }
        if let Some(option) = effort.as_ref().filter(|_| self.effort != effort) {
            let (last, at) = (option.choices.len() - 1, position(option));
            self.slider.update(cx, |slider, cx| {
                slider.set_max(last as f32, window, cx);
                slider.set_value(at as f32, window, cx);
            });
        }
        (self.kind, self.model, self.effort, self.speed) = (kind, model, effort, speed);
        cx.notify();
    }

    fn choose(&mut self, category: &'static str, value: String, cx: &mut Context<Self>) {
        cx.emit(Chosen { category, value });
    }

    fn label(&self, option: &ConfigOption) -> String {
        let chosen = option.choices.iter().find(|c| c.value == option.current);
        chosen.map_or_else(
            || option.current.clone(),
            |choice| choice_label(self.kind, option, choice),
        )
    }

    /// 标准和快速之间切换。有没有更快的一档，都可以在面板里选。
    fn toggle_speed(&mut self, cx: &mut Context<Self>) {
        let Some(option) = &self.speed else { return };
        let value = if option.current == "off" {
            "fast"
        } else {
            "off"
        };
        if option.choices.iter().any(|choice| choice.value == value) {
            self.choose("speed", value.into(), cx);
        }
    }

    fn render_speed(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let option = self.speed.as_ref()?;
        let on = option.current != "off";
        let icon = if on {
            bolt()
        } else {
            Icon::new(gpui_kit::assets::IconName::Zap).text_color(cx.theme().muted_foreground)
        };
        let hint = if on {
            format!("{}: {}", self.label(option), speed_hint(&option.current))
        } else {
            let hint = tr("打开快速模式", "Turn on fast mode");
            format!("{hint} · {}", speed_hint("fast"))
        };
        Some(
            Button::new("speed")
                .ghost()
                .small()
                .icon(icon)
                .tooltip(hint)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_speed(cx)))
                .into_any_element(),
        )
    }

    fn render_models(&self, option: &ConfigOption, cx: &mut Context<Self>) -> AnyElement {
        let rows = option.choices.iter().enumerate().map(|(index, choice)| {
            let value = choice.value.clone();
            let hint = model_hint(&choice.description);
            div()
                .id(("model", index))
                .px_2()
                .py_1()
                .flex()
                .items_center()
                .gap_2()
                .rounded_md()
                .cursor_pointer()
                .hover(|style| style.bg(cx.theme().accent))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.listing = this.effort.is_none();
                    this.choose("model", value.clone(), cx);
                    cx.notify();
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(SharedString::from(choice_label(self.kind, option, choice)))
                        .when(!hint.is_empty(), |row| {
                            row.child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(SharedString::from(hint)),
                            )
                        }),
                )
                .children(
                    (choice.value == option.current).then(|| Icon::new(IconName::Check).small()),
                )
        });
        div()
            .id("models")
            .max_h(px(340.))
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }

    fn render_effort(&self, option: &ConfigOption, cx: &mut Context<Self>) -> AnyElement {
        // 拖动时跟着滑块走。
        let at = self.slider.read(cx).value().end().round() as usize;
        let choice = option.choices.get(at).unwrap_or(&option.choices[0]);
        let color = match choice.value.as_str() {
            "ultra" => cx.theme().magenta,
            _ => cx.theme().foreground,
        };
        let muted = cx.theme().muted_foreground;
        div()
            .px_2()
            .pb_2()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_center()
                    .child(
                        div()
                            .text_color(color)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(choice_label(self.kind, option, choice))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(effort_hint(&choice.value)),
                    ),
            )
            .child(
                Slider::new(&self.slider)
                    .accessibility_label(tr("思考强度", "Effort"))
                    .when(choice.value == "ultra", |slider| slider.bg(color)),
            )
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_xs()
                    .text_color(muted)
                    .child(tr("更快", "Faster"))
                    .child(tr("想得更深", "Deeper")),
            )
            .into_any_element()
    }

    fn render_speeds(&self, option: &ConfigOption, cx: &mut Context<Self>) -> AnyElement {
        let buttons = option.choices.iter().enumerate().map(|(index, choice)| {
            let value = choice.value.clone();
            Button::new(("speed-choice", index))
                .small()
                .ghost()
                .flex_1()
                .when(choice.value != "off", |button| button.icon(bolt()))
                .label(choice_label(self.kind, option, choice))
                .tooltip(speed_hint(&choice.value))
                .when(choice.value == option.current, |button| button.secondary())
                .on_click(
                    cx.listener(move |this, _, _, cx| this.choose("speed", value.clone(), cx)),
                )
        });
        div()
            .pt_1()
            .flex()
            .gap_1()
            .border_t_1()
            .border_color(cx.theme().border)
            .children(buttons)
            .into_any_element()
    }

    /// 点开之后的面板。
    fn render_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let listing = self.listing || self.effort.is_none();
        let header = self.model.as_ref().filter(|_| self.effort.is_some());
        let header = header.map(|option| {
            Button::new("switch-model")
                .ghost()
                .small()
                .w_full()
                .when(listing, |button| button.icon(IconName::ChevronLeft))
                .child(SharedString::from(self.label(option)))
                .when(!listing, |button| {
                    button.child(Icon::new(IconName::ChevronRight).small())
                })
                .tooltip(tr("换一个模型", "Choose another model"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.listing = !this.listing;
                    cx.notify();
                }))
        });
        let body = match (&self.model, &self.effort) {
            (Some(model), _) if listing => Some(self.render_models(model, cx)),
            (_, Some(effort)) => Some(self.render_effort(effort, cx)),
            _ => None,
        };
        let speeds = self.speed.as_ref().filter(|_| !listing);
        let speeds = speeds.map(|option| self.render_speeds(option, cx));
        div()
            .w(px(280.))
            .flex()
            .flex_col()
            .gap_1()
            .text_sm()
            .children(header)
            .children(body)
            .children(speeds)
            .into_any_element()
    }
}

impl Render for ModelPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let speed = self.render_speed(cx);
        let model = self.model.as_ref().map(|option| {
            let chosen = option.choices.iter().find(|c| c.value == option.current);
            // 选的是“默认”时，直接说现在是哪个模型。
            let actual = chosen.filter(|c| c.value == "default" && is_name(&c.description));
            actual.map_or_else(|| self.label(option), |c| c.description.clone())
        });
        let effort = self.effort.as_ref().filter(|o| o.current != "default");
        let effort = effort.map(|option| {
            div()
                .text_color(effort_color(&option.current, cx))
                .child(SharedString::from(self.label(option)))
        });
        let picker = (model.is_some() || effort.is_some()).then(|| {
            let trigger = Button::new("model-effort")
                .ghost()
                .small()
                .children(model.map(SharedString::from))
                .children(effort)
                .tooltip(tr("模型和思考强度", "Model and effort"))
                .dropdown_caret(true);
            let (this, reset) = (cx.entity(), cx.weak_entity());
            Popover::new("model-effort-panel")
                .anchor(Anchor::BottomRight)
                .p_2()
                .trigger(trigger)
                .on_open_change(move |open, _, cx| {
                    if *open {
                        let _ = reset.update(cx, |this, _| this.listing = false);
                    }
                })
                .content(move |_, _, cx| this.update(cx, |this, cx| this.render_panel(cx)))
        });
        div().flex().items_center().children(speed).children(picker)
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use gpui_kit::{AppContext as _, TestAppContext, base::Root};
    use nova_agents::{AgentKind, ConfigChoice, ConfigOption};

    use super::{Chosen, ModelPicker, is_name};

    #[gpui_kit::test]
    fn the_bolt_turns_fast_mode_on_and_off(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let option = |current: &str| ConfigOption {
            id: "fast-mode".into(),
            category: "speed".into(),
            name: "Speed".into(),
            current: current.into(),
            choices: ["off", "fast"]
                .map(|value| ConfigChoice {
                    value: value.into(),
                    name: value.into(),
                    description: String::new(),
                })
                .into(),
        };
        let picker = cx.new(|cx| ModelPicker::new(AgentKind::Codex, cx));
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = seen.clone();
        cx.update(|cx| {
            cx.subscribe(&picker, move |_, event: &Chosen, _| {
                sink.borrow_mut()
                    .push((event.category, event.value.clone()))
            })
            .detach()
        });
        let view = picker.clone();
        let window = cx.add_window(|window, cx| Root::new(view, window, cx));
        for now in ["off", "fast"] {
            cx.update_window(window.into(), |_, window, cx| {
                picker.update(cx, |picker, cx| {
                    picker.sync(AgentKind::Codex, &[option(now)], window, cx);
                    picker.toggle_speed(cx);
                })
            })
            .unwrap();
        }
        let expected = ["fast", "off"].map(|value| ("speed", value.to_string()));
        assert_eq!(*seen.borrow(), expected);
    }

    #[test]
    fn tells_a_model_name_from_a_sentence() {
        assert!(is_name("Opus 5.6"));
        assert!(!is_name("") && !is_name("Our best model.") && !is_name("Opus 5.6 · $4"));
    }
}
