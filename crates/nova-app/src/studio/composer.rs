//! 页面底部的输入框，以及模型和设置的面板。

use gpui_kit::component::{
    Disableable as _, IconName,
    input::{Input, Textarea},
    popover::Popover,
};

use super::{
    settings::{Group, Panel, uses},
    vendors::{Vendor, note},
    *,
};
use crate::composer::{composer, send_button};

/// 空格要多宽才放得下里面的字。
fn blank_width(text: &str) -> Pixels {
    let wide: f32 = text
        .chars()
        .map(|c| if c.is_ascii() { 8. } else { 14.5 })
        .sum();
    px((wide + 20.).clamp(36., 420.))
}

/// 按比例画的小方框。自动时是虚线。
fn shape_icon(ratio: Ratio, size: f32, cx: &App) -> Div {
    let (width, height) = match ratio {
        Ratio::Auto => (1., 1.),
        Ratio::Sides(width, height) => (width as f32, height as f32),
    };
    let scale = size / width.max(height);
    let shape = div()
        .w(px(width * scale))
        .h(px(height * scale))
        .rounded(px(2.))
        .border_1()
        .border_color(cx.theme().foreground.opacity(0.6))
        .when(ratio == Ratio::Auto, |this| this.border_dashed());
    div()
        .size(px(size))
        .flex()
        .items_center()
        .justify_center()
        .child(shape)
}

impl Studio {
    pub(super) fn render_composer(
        &mut self,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let extending = self.detail.is_some() && self.kind == WorkKind::Video;
        if extending {
            return None;
        }
        let input = match &self.filling {
            Some(filling) => self.render_blanks(filling, cx),
            None => {
                let view = cx.entity();
                Textarea::new(&self.input)
                    .appearance(false)
                    .aria_label(placeholder(self.kind, self.detail.is_some()))
                    .on_paste(move |item, _, cx| view.update(cx, |this, cx| this.paste(item, cx)))
                    .into_any_element()
            }
        };
        let attach = Button::new("studio-attach")
            .ghost()
            .small()
            .icon(IconName::Plus)
            .tooltip(tr(
                "放入图片，也可以粘贴或拖进来",
                "Add pictures. You can also paste or drop them",
            ))
            .on_click(cx.listener(|this, _, _, cx| this.pick_pictures(None, cx)));
        let mut left = vec![attach.into_any_element()];
        if self.model().is_some() {
            left.push(self.render_model(cx));
            left.push(self.render_panel_button(Panel::Shape, cx));
            left.push(self.render_panel_button(Panel::Amount, cx));
            left.push(self.render_panel_button(Panel::More, cx));
        }
        let send = send_button("studio-send")
            .disabled(!self.can_send(cx))
            .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)));
        let input = composer(
            None,
            self.render_slots(cx),
            input,
            left,
            vec![send.into_any_element()],
            cx,
        );
        let notice = self
            .notice
            .clone()
            .or_else(|| self.works.read(cx).notice.clone());
        let notice = notice.map(|notice| {
            div()
                .pb_2()
                .text_sm()
                .text_color(cx.theme().danger)
                .child(notice)
        });
        Some(
            div()
                .w_full()
                .max_w(px(860.))
                .mx_auto()
                .px_4()
                .pb_4()
                .pt_2()
                .children(self.model().is_none().then(|| self.render_no_model(cx)))
                .children(notice)
                .child(input),
        )
    }

    fn render_no_model(&self, cx: &mut Context<Self>) -> Div {
        div()
            .mb_2()
            .px_3()
            .py_2()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .rounded_lg()
            .bg(cx.theme().muted)
            .text_sm()
            .child(match self.kind {
                _ if self.models.borrow().ready.is_empty() => tr(
                    "还没有设置模型。先填好 API 密钥就能开始，也可以先看看模板。",
                    "No model is set up yet. Add an API key to start, or browse the templates first.",
                ),
                WorkKind::Image => tr(
                    "已设置的接口里没有能画图的模型，可以先看看模板。",
                    "None of your services has a model that can draw. You can still browse the templates.",
                ),
                WorkKind::Video => tr(
                    "已设置的接口里没有能做视频的模型，可以先看看模板。",
                    "None of your services has a model that makes videos. You can still browse the templates.",
                ),
            })
            .child(
                Button::new("studio-settings")
                    .small()
                    .label(tr("设置模型", "Set up a model"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(StudioEvent::OpenSettings))),
            )
    }

    /// 模板的句子，可以改的词是小输入框。
    fn render_blanks(&self, filling: &Filling, cx: &mut Context<Self>) -> AnyElement {
        let mut row = div()
            .px_2()
            .py_1()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_y_1()
            .line_height(px(28.));
        for (index, part) in filling.parts.iter().enumerate() {
            row = match part {
                // 一个字或一个词一格，句子才能像普通文字一样换行。
                Part::Text(text) => {
                    let mut pieces: Vec<String> = Vec::new();
                    for c in text.chars() {
                        match pieces.last_mut() {
                            Some(last)
                                if c.is_ascii()
                                    && last.chars().all(|c| c.is_ascii() && c != ' ') =>
                            {
                                last.push(c)
                            }
                            _ => pieces.push(c.into()),
                        }
                    }
                    row.children(pieces.into_iter().map(|piece| {
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .child(SharedString::from(piece.replace(' ', "\u{a0}")))
                    }))
                }
                Part::Blank { input, .. } => {
                    let width = blank_width(&input.read(cx).value());
                    row.child(
                        div()
                            .mx(px(2.))
                            .w(width)
                            .max_w_full()
                            .rounded_md()
                            .bg(cx.theme().info.opacity(0.12))
                            .text_color(cx.theme().info)
                            .child(
                                Input::new(input)
                                    .id(("blank", index))
                                    .small()
                                    .px_2()
                                    .appearance(false)
                                    .aria_label(tr("可以改的词", "Words you can change")),
                            ),
                    )
                }
            };
        }
        let row = row.child(
            Button::new("write-freely")
                .ghost()
                .xsmall()
                .ml_2()
                .icon(Icon::new(Lucide::Pencil))
                .label(tr("改整段话", "Edit as text"))
                .on_click(cx.listener(|this, _, window, cx| this.write_freely(window, cx))),
        );
        row.child(
            Button::new("drop-template")
                .ghost()
                .xsmall()
                .icon(IconName::Close)
                .tooltip(tr("不用模板", "Remove the template"))
                .on_click(
                    cx.listener(|this, _, window, cx| this.set_text(String::new(), window, cx)),
                ),
        )
        .into_any_element()
    }

    /// 已经放进来的图，和还能放的位置。
    fn render_slots(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.detail.is_some() {
            return None;
        }
        let muted = cx.theme().muted_foreground;
        let slots = self.slots.iter().enumerate().map(|(index, slot)| {
            let label: AnyElement = match slot.role {
                Role::Use(used) => Button::new(("slot-use", index))
                    .ghost()
                    .xsmall()
                    .label(uses()[used])
                    .tooltip(tr("点一下换一种用法", "Click to use it differently"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.slots[index].role = Role::Use((used + 1) % uses().len());
                        cx.notify();
                    }))
                    .into_any_element(),
                role => div()
                    .text_xs()
                    .text_color(muted)
                    .child(match role {
                        Role::First => tr("首帧", "First frame"),
                        Role::Last => tr("尾帧", "Last frame"),
                        _ => tr("参考图", "Reference"),
                    })
                    .into_any_element(),
            };
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .relative()
                        .size(px(64.))
                        .rounded_md()
                        .border_1()
                        .border_color(cx.theme().border)
                        .overflow_hidden()
                        .child(
                            img(slot.preview.clone())
                                .size_full()
                                .rounded_md()
                                .object_fit(ObjectFit::Cover),
                        )
                        .child(
                            div().absolute().top_0().right_0().child(
                                Button::new(("drop-slot", index))
                                    .xsmall()
                                    .icon(IconName::Close)
                                    .tooltip(tr("移除", "Remove"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.slots.remove(index);
                                        this.notice = None;
                                        cx.notify();
                                    })),
                            ),
                        ),
                )
                .child(label)
                .into_any_element()
        });
        let mut slots: Vec<_> = slots.collect();
        let missing = self.missing();
        let has = |role| self.slots.iter().any(|slot| slot.role == role);
        let mut adds: Vec<(&'static str, String, Role)> = Vec::new();
        match self.options() {
            Options::Image(_) if missing > 0 => adds.push((
                "add-picture",
                match missing {
                    1 => tr("放入你的图片", "Add your picture").into(),
                    _ => format!("{} ({missing})", tr("放入你的图片", "Add your pictures")),
                },
                Role::Use(0),
            )),
            Options::Image(_) => {}
            Options::Video { model, .. } => {
                let (first, last, many) = (has(Role::First), has(Role::Last), has(Role::Reference));
                if !first && !many {
                    adds.push(("add-first", tr("首帧", "First frame").into(), Role::First));
                }
                if model.last && !last && !many {
                    adds.push(("add-last", tr("尾帧", "Last frame").into(), Role::Last));
                }
                let count = self.slots.len();
                if model.references > 0
                    && !first
                    && !last
                    && missing == 0
                    && count < model.references
                {
                    let label =
                        format!("{} {count}/{}", tr("参考图", "Reference"), model.references);
                    adds.push(("add-reference", label, Role::Reference));
                }
            }
        }
        slots.extend(adds.into_iter().map(|(id, label, role)| {
            div()
                .id(id)
                .h(px(64.))
                .px_3()
                .flex()
                .items_center()
                .gap_1()
                .rounded_md()
                .border_1()
                .border_dashed()
                .border_color(if missing > 0 {
                    cx.theme().foreground
                } else {
                    cx.theme().border
                })
                .text_sm()
                .cursor_pointer()
                .hover(|style| style.bg(cx.theme().muted))
                .child(Icon::new(Lucide::ImagePlus).small())
                .child(SharedString::from(label))
                .on_click(cx.listener(move |this, _, _, cx| this.pick_pictures(Some(role), cx)))
                .into_any_element()
        }));
        (!slots.is_empty()).then(|| {
            div()
                .p_1()
                .flex()
                .flex_wrap()
                .items_start()
                .gap_2()
                .children(slots)
                .into_any_element()
        })
    }

    /// 先选厂商，再选模型。
    fn render_model(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some((provider, model)) = self.model() else {
            return div().into_any_element();
        };
        let trigger = Button::new("studio-model")
            .ghost()
            .small()
            .icon(Vendor::of(provider, &model).icon())
            .label(model)
            .tooltip(tr("选择模型", "Choose a model"))
            .dropdown_caret(true);
        let (this, reset) = (cx.entity(), cx.weak_entity());
        Popover::new("studio-model-panel")
            .anchor(Anchor::BottomLeft)
            .p_2()
            .trigger(trigger)
            .on_open_change(move |open, _, cx| {
                if *open {
                    let _ = reset.update(cx, |this, _| this.vendor = None);
                }
            })
            .content(move |_, _, cx| {
                let popover = cx.entity();
                this.update(cx, |this, cx| this.render_models(popover, cx))
            })
            .into_any_element()
    }

    fn render_models(
        &self,
        popover: Entity<gpui_kit::component::popover::PopoverState>,
        cx: &mut Context<Self>,
    ) -> Div {
        let choices = self.choices();
        let current = self.model();
        let mut vendors: Vec<Vendor> = Vec::new();
        for (provider, model) in &choices {
            let vendor = Vendor::of(*provider, model);
            if !vendors.contains(&vendor) {
                vendors.push(vendor);
            }
        }
        let shown = self.vendor.or_else(|| {
            let (provider, model) = current.as_ref()?;
            Some(Vendor::of(*provider, model))
        });
        let muted = cx.theme().muted_foreground;
        let column = vendors.iter().enumerate().map(|(index, vendor)| {
            let vendor = *vendor;
            Button::new(("studio-vendor", index))
                .ghost()
                .small()
                .w_full()
                .justify_start()
                .selected(shown == Some(vendor))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(vendor.icon().small())
                        .child(vendor.label()),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.vendor = Some(vendor);
                    cx.notify();
                }))
        });
        let column: Vec<_> = column.collect();
        // 同一个模型有两个接口提供时，写明是哪个接口。
        let providers = |name: &str| choices.iter().filter(|(_, known)| known == name).count();
        let models = choices
            .iter()
            .enumerate()
            .filter(|(_, (provider, model))| Some(Vendor::of(*provider, model)) == shown)
            .map(|(index, (provider, model))| {
                let (provider, name, popover) = (*provider, model.clone(), popover.clone());
                let about = match providers(model) {
                    0 | 1 => note(model),
                    _ => Some(provider.label()),
                };
                let on = current.as_ref() == Some(&(provider, model.clone()));
                div()
                    .id(("studio-choice", index))
                    .px_2()
                    .py_1()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .rounded_md()
                    .cursor_pointer()
                    .when(on, |this| this.bg(cx.theme().accent))
                    .hover(|style| style.bg(cx.theme().accent))
                    .child(
                        div()
                            .min_w_0()
                            .child(div().text_sm().child(SharedString::from(model.clone())))
                            .children(
                                about.map(|about| div().text_xs().text_color(muted).child(about)),
                            ),
                    )
                    .children(on.then(|| Icon::new(IconName::Check).small()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose_model(provider, &name, window, cx);
                        popover.update(cx, |popover, cx| popover.dismiss(window, cx));
                    }))
            });
        let models: Vec<_> = models.collect();
        div()
            .w(px(420.))
            .flex()
            .gap_2()
            .child(
                div()
                    .w(px(120.))
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(column),
            )
            .child(
                div()
                    .id("studio-models")
                    .flex_1()
                    .min_w_0()
                    .max_h(px(360.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(models),
            )
    }

    fn render_panel_button(&self, panel: Panel, cx: &mut Context<Self>) -> AnyElement {
        let (options, settings) = (self.options(), self.settings());
        let (id, name) = match panel {
            Panel::Shape => ("studio-shape", "studio-shape-panel"),
            Panel::Amount => ("studio-amount", "studio-amount-panel"),
            Panel::More => ("studio-more-settings", "studio-more-panel"),
        };
        let button = Button::new(id).ghost().small();
        let trigger = match panel {
            Panel::Shape => button
                .child(shape_icon(settings.ratio(options), 14., cx))
                .child(SharedString::from(settings.shape_label(options))),
            Panel::Amount => button.label(settings.amount_label(options)),
            Panel::More => {
                let changed = settings.changed(options);
                let label = tr("更多设置", "More settings");
                button
                    .icon(Icon::new(Lucide::SlidersHorizontal))
                    .label(match changed {
                        0 => label.to_string(),
                        _ => format!("{label} · {changed}"),
                    })
            }
        };
        let this = cx.entity();
        Popover::new(name)
            .anchor(Anchor::BottomLeft)
            .trigger(trigger)
            .content(move |_, _, cx| this.update(cx, |this, cx| this.render_panel(panel, cx)))
            .into_any_element()
    }

    fn render_panel(&self, panel: Panel, cx: &mut Context<Self>) -> Stateful<Div> {
        let (options, settings) = (self.options(), self.settings());
        let muted = cx.theme().muted_foreground;
        let foot = settings.foot(panel, options);
        let groups: Vec<_> = settings
            .groups(panel, options)
            .into_iter()
            .map(|group| self.render_group(group, cx))
            .collect();
        div()
            .id("studio-panel")
            .w(px(400.))
            .max_h(px(440.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .children(groups)
            .children(foot.map(|foot| {
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(SharedString::from(foot))
            }))
    }

    fn render_group(&self, group: Group, cx: &mut Context<Self>) -> Div {
        let shapes = group.shapes.clone();
        let options = group.options.into_iter().enumerate().map(|(index, label)| {
            let set = group.set.clone();
            let on = index == group.selected;
            let theme = cx.theme();
            div()
                .id((group.id, index))
                .px_2()
                .py_1()
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .rounded_md()
                .border_1()
                .border_color(if on { theme.foreground } else { theme.border })
                .when(on, |this| this.bg(theme.accent))
                .text_sm()
                .cursor_pointer()
                .hover(|style| style.bg(theme.accent))
                .children(shapes.get(index).map(|ratio| {
                    div()
                        .w(px(40.))
                        .flex()
                        .justify_center()
                        .child(shape_icon(*ratio, 24., cx))
                }))
                .child(SharedString::from(label))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let set = set.clone();
                    this.change_settings(|settings| set(settings, index), cx)
                }))
        });
        let options: Vec<_> = options.collect();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap_2()
                    .child(div().text_sm().font_medium().child(group.title))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(group.note),
                    ),
            )
            .child(div().flex().flex_wrap().gap_2().children(options))
    }
}
