//! 放大看一个作品：保存、复制、圈出一块来改、做成视频、往后接。

use gpui_kit::component::{
    Disableable as _, IconName, WindowExt as _, button::ButtonVariant, notification::Notification,
};

use super::*;

/// 点一下就填进输入框的改法。
fn ideas() -> [&'static str; 4] {
    [
        tr(
            "把背景换成海边，其他保持不变",
            "Change the background to a beach, keep the rest",
        ),
        tr(
            "换成晚上，开着暖色的灯",
            "Make it night time with warm lights",
        ),
        tr(
            "换成水彩画，内容不变",
            "Turn it into a watercolor, same content",
        ),
        tr(
            "去掉多余的东西，画面更干净",
            "Remove the clutter for a cleaner picture",
        ),
    ]
}

/// 图片按比例放进 `stage` 后占的地方。
fn fitted(stage: Bounds<Pixels>, size: (u32, u32)) -> Bounds<Pixels> {
    let (width, height) = (size.0.max(1) as f32, size.1.max(1) as f32);
    let scale = (stage.size.width / px(width)).min(stage.size.height / px(height));
    let shown = gpui_kit::size(px(width * scale), px(height * scale));
    Bounds::centered_at(stage.center(), shown)
}

/// 鼠标在图片里的位置，0 到 1。
fn place(position: Point<Pixels>, shown: Bounds<Pixels>) -> (f32, f32) {
    let x = (position.x - shown.origin.x) / shown.size.width;
    let y = (position.y - shown.origin.y) / shown.size.height;
    (x.clamp(0., 1.), y.clamp(0., 1.))
}

fn area_between(a: (f32, f32), b: (f32, f32)) -> Area {
    Area {
        left: a.0.min(b.0),
        top: a.1.min(b.1),
        width: (a.0 - b.0).abs(),
        height: (a.1 - b.1).abs(),
    }
}

impl Studio {
    /// 可以把视频往后接的模型。
    fn extender(&self) -> Option<(Provider, String)> {
        let mut choices = self.choices().into_iter();
        choices.find(|(_, model)| FilmOptions::of(model).extend)
    }

    fn extend(&mut self, work: &Work, window: &mut Window, cx: &mut Context<Self>) {
        let Some((provider, model)) = self.extender() else {
            return;
        };
        let order = Order {
            title: work.title.clone(),
            prompt: work.prompt.clone(),
            detail: format!(
                "{} {}",
                tr("往后接", "Extended by"),
                seconds_label(MORE_SECONDS)
            ),
            from: None,
            root: Some(work.root.clone()),
            provider,
            model,
        };
        self.works.update(cx, |works, cx| {
            works.extend(&work.id, order, MORE_SECONDS, cx)
        });
        self.close(window, cx);
    }

    fn save_as(&mut self, work: &Work, cx: &mut Context<Self>) {
        let Some(file) = self.works.read(cx).file(work) else {
            return;
        };
        let folder = match work.kind {
            WorkKind::Image => dirs::picture_dir(),
            WorkKind::Video => dirs::video_dir(),
        };
        let folder = folder.or_else(dirs::home_dir).unwrap_or_default();
        let extension = file.extension().unwrap_or_default();
        let extension = extension.to_string_lossy().into_owned();
        // 标题里可能有不能当文件名的字符。
        let title: String = work
            .title
            .chars()
            .map(|c| {
                if c.is_control() || "\\/:*?\"<>|".contains(c) {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        let name = format!("{}.{extension}", title.trim_end_matches(['.', ' ']));
        let picked = cx.prompt_for_new_path(&folder, Some(&name));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = picked.await else {
                return;
            };
            let path = crate::save_path::with_extension(path, &extension);
            let copy = cx.background_spawn(async move { std::fs::copy(file, path) });
            if let Err(error) = copy.await {
                let _ = this.update(cx, |this, cx| {
                    let title = tr("没有存上", "Could not save");
                    this.notice = Some(format!("{title}: {error}").into());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn copy(&mut self, work: &Work, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.works.read(cx).file(work) else {
            return;
        };
        // 别的软件大多只认剪贴板里的 PNG。
        let read = cx.background_spawn(async move {
            let data = std::fs::read(file).ok()?;
            if ImageKind::detect(&data) == Some(ImageKind::Png) {
                return Some(data);
            }
            let mut png = std::io::Cursor::new(Vec::new());
            let image = image::load_from_memory(&data).ok()?;
            image.write_to(&mut png, image::ImageFormat::Png).ok()?;
            Some(png.into_inner())
        });
        cx.spawn_in(window, async move |this, cx| {
            let png = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match png {
                    Some(png) => {
                        let image = Image::from_bytes(ImageFormat::Png, png);
                        cx.write_to_clipboard(ClipboardItem::new_image(&image));
                        let copied = Notification::success(tr("复制好了", "Copied"));
                        window.push_notification(copied, cx);
                    }
                    None => {
                        this.notice = Some(tr("没有复制成功", "Could not copy").into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn ask_delete(&self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (this, id) = (this.clone(), id.clone());
            alert
                .title(tr("删除这个作品？", "Delete this?"))
                .description(tr(
                    "文件会从这台电脑上删掉，无法恢复。另外保存过的不受影响。",
                    "The file is removed from this computer for good. Copies you saved are not affected.",
                ))
                .show_cancel(true)
                .cancel_text(tr("取消", "Cancel"))
                .ok_text(tr("删除", "Delete"))
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.close(window, cx);
                        this.works.update(cx, |works, cx| works.delete(&id, cx));
                    });
                    true
                })
        });
    }

    pub(super) fn render_detail(&mut self, cx: &mut Context<Self>) -> Div {
        let found = self.detail.as_ref().and_then(|detail| {
            let works = self.works.read(cx);
            let work = works.get(&detail.id)?.clone();
            let file = works.file(&work)?;
            Some((work, file))
        });
        let back = Button::new("studio-back")
            .ghost()
            .small()
            .icon(IconName::ArrowLeft)
            .label(tr("我的作品", "My work"))
            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx)));
        let page = div().flex_1().min_h_0().flex().flex_col();
        let (Some((work, file)), Some(detail)) = (found, &self.detail) else {
            return page.child(div().p_3().child(back));
        };
        let video = work.kind == WorkKind::Video;
        let muted = cx.theme().muted_foreground;
        let button = |id: &'static str, icon: Lucide, label: &'static str| {
            Button::new(id)
                .ghost()
                .small()
                .icon(Icon::new(icon))
                .label(label)
        };
        let (save, copy, delete) = (work.clone(), work.clone(), work.id.clone());
        let (to_video, outside, longer) = (file.clone(), file.clone(), work.clone());
        let picking = detail.picking;
        let (can_edit, can_mark) = match self.options() {
            Options::Image(model) => (model.pictures > 0, model.area),
            Options::Video { .. } => (false, false),
        };
        let actions = div()
            .flex()
            .flex_wrap()
            .justify_end()
            .gap_1()
            .child(
                button("studio-save", Lucide::Download, tr("保存", "Save"))
                    .on_click(cx.listener(move |this, _, _, cx| this.save_as(&save, cx))),
            )
            .when(!video, |this| {
                this.child(
                    button("studio-copy", Lucide::Copy, tr("复制", "Copy")).on_click(
                        cx.listener(move |this, _, window, cx| this.copy(&copy, window, cx)),
                    ),
                )
                .child(
                    button(
                        "studio-area",
                        Lucide::SquareDashedMousePointer,
                        match picking {
                            true => tr("取消圈选", "Cancel marking"),
                            false => tr("圈出一块来改", "Mark an area"),
                        },
                    )
                    .selected(picking)
                    .disabled(!can_mark)
                    .when(!can_mark, |this| {
                        this.tooltip(tr(
                            "这个模型不能只改一块，换成 GPT Image 就可以",
                            "This model cannot edit just a part. GPT Image can",
                        ))
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(detail) = &mut this.detail {
                            (detail.picking, detail.area) = (!detail.picking, None);
                        }
                        cx.notify();
                    })),
                )
                .child(
                    button(
                        "studio-to-video",
                        Lucide::Video,
                        tr("做成视频", "Make a video"),
                    )
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(StudioEvent::MakeVideo(to_video.clone()))
                    })),
                )
            })
            .when(video, |this| {
                this.child(
                    button(
                        "studio-play",
                        Lucide::ExternalLink,
                        tr("用播放器打开", "Open in player"),
                    )
                    .on_click(move |_, _, cx| cx.open_with_system(&outside)),
                )
                .children(self.extender().map(|_| {
                    let label = tr("往后接 6 秒", "Extend by 6 s");
                    button("studio-extend", Lucide::FastForward, label).on_click(
                        cx.listener(move |this, _, window, cx| this.extend(&longer, window, cx)),
                    )
                }))
            })
            .child(
                button("studio-delete", Lucide::Trash, tr("删除", "Delete")).on_click(cx.listener(
                    move |this, _, window, cx| this.ask_delete(delete.clone(), window, cx),
                )),
            );
        let header =
            div()
                .px_3()
                .pt_3()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(back)
                        .child(div().truncate().text_sm().text_color(muted).child(
                            SharedString::from(format!("{} · {}", work.model, work.detail)),
                        )),
                )
                .child(actions);
        let stage = match &detail.player {
            Some(player) => div().size_full().child(player.clone()).into_any_element(),
            None => self.render_stage(file, detail, cx),
        };
        let busy = detail.next.as_ref().is_some_and(|next| {
            let works = self.works.read(cx);
            works
                .get(next)
                .is_some_and(|work| work.state == WorkState::Running)
        });
        let next = detail.next.as_ref();
        let next = next.and_then(|next| self.works.read(cx).get(next).cloned());
        let failed = next.and_then(|work| match &work.state {
            WorkState::Failed(reason) => Some((reason.clone(), work)),
            _ => None,
        });
        let status = if busy {
            let text = tr(
                "正在改，可以先去做别的",
                "Editing. Feel free to do something else",
            );
            Some(
                div()
                    .flex()
                    .justify_center()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child(Spinner::new().small())
                    .child(text),
            )
        } else if let Some((reason, work)) = failed {
            let text = div().text_color(cx.theme().danger);
            Some(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_center()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child(text.child(SharedString::from(reason)))
                    .children(self.render_remedy(&work, cx)),
            )
        } else {
            picking.then(|| {
                let text = match detail.area {
                    Some(_) => tr(
                        "只改圈出的地方，在下面说怎么改",
                        "Only the marked area will change. Say what to do below",
                    ),
                    None => tr(
                        "在图上按住鼠标，拖出要改的地方",
                        "Drag on the picture to mark what to change",
                    ),
                };
                div().text_center().text_sm().text_color(muted).child(text)
            })
        };
        let ideas = (!video && can_edit && !busy && !picking).then(|| {
            div().flex().flex_wrap().justify_center().gap_2().children(
                ideas().into_iter().enumerate().map(|(index, idea)| {
                    Button::new(("studio-idea", index))
                        .xsmall()
                        .outline()
                        .label(idea)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.set_text(idea.into(), window, cx)
                        }))
                }),
            )
        });
        let prompt = div()
            .max_w(px(860.))
            .mx_auto()
            .text_center()
            .text_sm()
            .text_color(muted)
            .line_clamp(2)
            .child(SharedString::from(work.prompt.clone()));
        page.gap_2()
            .child(header)
            .child(
                // 图片的原始尺寸不能把这里撑大，所以里面的都用绝对位置。
                div()
                    .flex_1()
                    .min_h_0()
                    .mx_4()
                    .relative()
                    .child(div().absolute().inset_0().child(stage)),
            )
            .children(self.render_versions(&work, cx))
            .children(status)
            .child(prompt)
            .children(ideas)
            .when(video, |this| this.pb_4())
    }

    /// 同一张图改出来的各个版本。
    fn render_versions(&self, work: &Work, cx: &mut Context<Self>) -> Option<Div> {
        let works = self.works.read(cx);
        let versions: Vec<_> = works
            .versions(&work.root)
            .into_iter()
            .map(|version| (version.id.clone(), works.thumb(version)))
            .collect();
        if versions.len() < 2 {
            return None;
        }
        let tiles = versions.into_iter().enumerate();
        let tiles = tiles.map(|(index, (id, thumb))| {
            let on = id == work.id;
            div()
                .id(("studio-version", index))
                .size(px(52.))
                .rounded_md()
                .border_2()
                .border_color(if on {
                    cx.theme().foreground
                } else {
                    cx.theme().border
                })
                .overflow_hidden()
                .cursor_pointer()
                .bg(cx.theme().muted)
                .children(thumb.map(|thumb| img(thumb).size_full().object_fit(ObjectFit::Cover)))
                .on_click(cx.listener(move |this, _, window, cx| this.open(&id, window, cx)))
        });
        let tiles: Vec<_> = tiles.collect();
        Some(
            div()
                .flex()
                .flex_wrap()
                .justify_center()
                .gap_2()
                .children(tiles),
        )
    }

    fn render_stage(&self, file: PathBuf, detail: &Detail, cx: &mut Context<Self>) -> AnyElement {
        let (stage, size, area) = (detail.stage.clone(), detail.size, detail.area);
        let (line, shade) = (white(), black().opacity(0.45));
        let overlay = canvas(
            move |bounds, _, _| stage.set(bounds),
            move |bounds, (), window, _| {
                let (Some(size), Some(area)) = (size, area) else {
                    return;
                };
                let shown = fitted(bounds, size);
                let at = |x: f32, y: f32| {
                    point(
                        shown.origin.x + shown.size.width * x,
                        shown.origin.y + shown.size.height * y,
                    )
                };
                let marked = Bounds::from_corners(
                    at(area.left, area.top),
                    at(area.left + area.width, area.top + area.height),
                );
                // 其余部分变暗，看得出只改中间。
                let (bottom, right) = (area.top + area.height, area.left + area.width);
                for (from, to) in [
                    (at(0., 0.), at(1., area.top)),
                    (at(0., bottom), at(1., 1.)),
                    (at(0., area.top), at(area.left, bottom)),
                    (at(right, area.top), at(1., bottom)),
                ] {
                    window.paint_quad(fill(Bounds::from_corners(from, to), shade));
                }
                window.paint_quad(outline(marked, line, BorderStyle::Solid));
            },
        )
        .absolute()
        .inset_0();
        div()
            .id("studio-stage")
            .relative()
            .size_full()
            .when(detail.picking, |this| this.cursor_crosshair())
            .child(
                img(file)
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            )
            .child(overlay)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    if let Some(detail) = this.detail.as_mut().filter(|detail| detail.picking)
                        && let Some(size) = detail.size
                    {
                        let at = place(event.position, fitted(detail.stage.get(), size));
                        (detail.from, detail.area) = (Some(at), None);
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if let Some(detail) = &mut this.detail
                    && let (Some(from), Some(size)) = (detail.from, detail.size)
                {
                    // 在窗口外面松开鼠标时收不到通知，回来时按钮已经没有按着。
                    if event.pressed_button != Some(MouseButton::Left) {
                        detail.from = None;
                        return;
                    }
                    let to = place(event.position, fitted(detail.stage.get(), size));
                    detail.area = Some(area_between(from, to));
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if let Some(detail) = &mut this.detail {
                        detail.from = None;
                        // 只点了一下，没有圈出东西。
                        detail.area = detail
                            .area
                            .filter(|area| area.width > 0.01 && area.height > 0.01);
                        cx.notify();
                    }
                }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Bounds, point, px, size};

    use super::{area_between, fitted, place};

    #[test]
    fn marks_the_same_place_on_the_picture() {
        // 横着的地方放一张方图，两边各空出 100。
        let stage = Bounds::new(point(px(50.), px(20.)), size(px(400.), px(200.)));
        let shown = fitted(stage, (1000, 1000));
        assert_eq!(shown.origin, point(px(150.), px(20.)));
        assert_eq!(shown.size, size(px(200.), px(200.)));
        assert_eq!(place(point(px(250.), px(70.)), shown), (0.5, 0.25));
        assert_eq!(place(point(px(0.), px(900.)), shown), (0., 1.));
        let area = area_between((0.5, 1.), (0.25, 0.5));
        assert_eq!((area.left, area.top), (0.25, 0.5));
        assert_eq!((area.width, area.height), (0.25, 0.5));
    }
}
