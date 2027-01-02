//! 可编辑的矢量图：点选、看注释、改字、改颜色、拖动、让 AI 只改一处、导出。
//! 不管图存在哪里，由用它的一方监听 [`FigureEvent`] 保存。

use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState},
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
        menu::{DropdownMenu as _, PopupMenuItem},
    },
    prelude::*,
    *,
};
use nova_core::{Backend, tr};
use nova_figure::{Area, AskError, Color, Figure, Fonts, Key, Reply, Scene, edit_part, revise};

/// 还不知道显示多大时，先按这个宽度画。
const DRAW_WIDTH: f32 = 1200.;
/// 放得再大也不画得更宽，免得占太多内存。
const MAX_DRAW_WIDTH: f32 = 4800.;
/// 论文双栏宽 180 毫米、每英寸 300 点约为 2126 像素，留一些余量。
const EXPORT_WIDTH: f32 = 3000.;
const MARGIN: f32 = 24.;
const WIDE: Pixels = px(720.);
const MAX_ZOOM: f32 = 8.;

#[derive(Clone, Copy)]
enum Format {
    Svg,
    Png,
    Pdf,
}

impl Format {
    fn name(self) -> &'static str {
        match self {
            Self::Svg => "SVG",
            Self::Png => "PNG",
            Self::Pdf => "PDF",
        }
    }
}

/// 图在窗口里的位置和放大倍数。
#[derive(Clone, Copy, Default)]
struct Placement {
    origin: Point<Pixels>,
    /// 图的中心。
    center: Point<Pixels>,
    scale: f32,
}

/// 画面放大了多少、移到了哪里。
#[derive(Clone, Copy, PartialEq)]
struct View {
    zoom: f32,
    offset: Point<Pixels>,
}

impl Default for View {
    fn default() -> Self {
        Self {
            zoom: 1.,
            offset: Point::default(),
        }
    }
}

/// 按住鼠标之后正在做的事。
#[derive(Clone, Copy)]
struct Press {
    start: Point<Pixels>,
    now: Point<Pixels>,
    /// 按住的是已经选中的部分时移动它，否则移动画面。
    part: Option<Key>,
    /// 按下时画面在哪里。
    offset: Point<Pixels>,
}

impl Press {
    /// 手抖一下不算拖动。
    fn is_drag(self) -> bool {
        let moved = self.now - self.start;
        f32::from(moved.x).abs().max(f32::from(moved.y).abs()) > 4.
    }
}

struct Drawn {
    scene: Arc<Scene>,
    image: Arc<RenderImage>,
}

/// 右侧栏里的输入框，换选中的部分时重新建。
struct Fields {
    title: Entity<InputState>,
    note: Entity<TextareaState>,
    texts: Vec<Entity<InputState>>,
    colors: Vec<Entity<ColorPickerState>>,
    _subscriptions: Vec<Subscription>,
}

pub enum FigureEvent {
    /// 图改过了，要保存。
    Changed,
}

impl EventEmitter<FigureEvent> for FigureView {}

pub struct FigureView {
    figure: Figure,
    undo: Vec<Figure>,
    redo: Vec<Figure>,
    /// 正在连续输入的那一栏，中间的每个字不单独算一步撤销。
    typing: Option<(Key, &'static str)>,
    drawn: Option<Drawn>,
    drawing: Option<Task<()>>,
    placement: Rc<Cell<Placement>>,
    /// 图片画多宽，和显示的大小一样才清楚。
    draw_width: f32,
    view: View,
    /// 够宽时，选中部分的内容放在图的右边，否则放在下面。
    wide: bool,
    press: Option<Press>,
    selected: Option<Key>,
    hovered: Option<(Key, Point<Pixels>)>,
    fields: Option<Fields>,
    backend: Rc<dyn Backend>,
    request: Entity<TextareaState>,
    /// 丢弃即取消。
    asking: Option<Task<()>>,
    status: SharedString,
    _subscription: Subscription,
}

impl FigureView {
    pub fn new(
        figure: Figure,
        backend: Rc<dyn Backend>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let request = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 4)
                .submit_on_enter(true)
                .placeholder(placeholder())
        });
        let subscription = cx.subscribe_in(&request, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                this.ask(window, cx);
            }
        });
        let mut this = Self {
            figure,
            undo: Vec::new(),
            redo: Vec::new(),
            typing: None,
            drawn: None,
            drawing: None,
            placement: Rc::default(),
            draw_width: DRAW_WIDTH,
            view: View::default(),
            wide: false,
            press: None,
            selected: None,
            hovered: None,
            fields: None,
            backend,
            request,
            asking: None,
            status: "".into(),
            _subscription: subscription,
        };
        this.draw(cx);
        this
    }

    pub fn figure(&self) -> &Figure {
        &self.figure
    }

    pub fn is_asking(&self) -> bool {
        self.asking.is_some()
    }

    pub fn language_changed(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.request.update(cx, |input, cx| {
            input.set_placeholder(placeholder(), window, cx)
        });
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(FigureEvent::Changed);
        self.draw(cx);
    }

    /// 在后台重新排版和画图。新的开始后，没画完的旧的就不要了。
    fn draw(&mut self, cx: &mut Context<Self>) {
        let figure = self.figure.clone();
        let width = self.draw_width;
        self.drawing = Some(cx.spawn(async move |this, cx| {
            let drawn = cx
                .background_spawn(async move {
                    let scene = Scene::new(&figure, &Fonts::system())?;
                    let image = scene.draw(width).map(to_image);
                    Ok::<_, nova_figure::RenderError>((scene, image))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match drawn {
                    Ok((scene, Some(image))) => {
                        let scene = Arc::new(scene);
                        if let Some(old) = this.drawn.replace(Drawn { scene, image }) {
                            cx.drop_image(old.image, None);
                        }
                    }
                    Ok(_) => {}
                    Err(error) => this.status = error.to_string().into(),
                }
                cx.notify();
            });
        }));
    }

    /// 修改之前调用，留一份给撤销用。
    fn remember(&mut self, typing: Option<(Key, &'static str)>) {
        if typing.is_none() || self.typing != typing {
            self.undo.push(self.figure.clone());
            self.redo.clear();
        }
        self.typing = typing;
    }

    fn step(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (from, to) = if back {
            (&mut self.undo, &mut self.redo)
        } else {
            (&mut self.redo, &mut self.undo)
        };
        let Some(figure) = from.pop() else { return };
        to.push(std::mem::replace(&mut self.figure, figure));
        self.select(self.selected, window, cx);
        self.changed(cx);
    }

    pub(crate) fn select(&mut self, key: Option<Key>, window: &mut Window, cx: &mut Context<Self>) {
        self.typing = None;
        let part = key.and_then(|key| self.figure.part(key));
        self.selected = part.as_ref().map(|part| part.key);
        self.fields = part.map(|part| {
            let key = part.key;
            let title = cx.new(|cx| InputState::new(window, cx).default_value(part.title));
            let note = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(2, 6)
                    .default_value(part.note)
            });
            let mut subscriptions = vec![
                cx.subscribe(&title, move |this: &mut Self, input, event, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.remember(Some((key, "title")));
                        this.figure.set_title(key, &input.read(cx).value());
                        cx.emit(FigureEvent::Changed);
                        cx.notify();
                    }
                }),
                cx.subscribe(&note, move |this: &mut Self, input, event, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.remember(Some((key, "note")));
                        this.figure.set_note(key, &input.read(cx).value());
                        cx.emit(FigureEvent::Changed);
                        cx.notify();
                    }
                }),
            ];
            let mut texts = Vec::new();
            for run in self.figure.texts(key) {
                let input = cx.new(|cx| InputState::new(window, cx).default_value(run.text));
                subscriptions.push(cx.subscribe(
                    &input,
                    move |this: &mut Self, input, event, cx| {
                        if matches!(event, InputEvent::Change) {
                            this.remember(Some((run.key, "text")));
                            this.figure.set_text(run.key, &input.read(cx).value());
                            this.changed(cx);
                        }
                    },
                ));
                texts.push(input);
            }
            let mut colors = Vec::new();
            for color in self.figure.colors(key) {
                let picker =
                    cx.new(|cx| ColorPickerState::new(window, cx).default_value(to_hsla(color)));
                subscriptions.push(cx.subscribe_in(
                    &picker,
                    window,
                    move |this, _, event: &ColorPickerEvent, window, cx| {
                        let ColorPickerEvent::Change(Some(new)) = event else {
                            return;
                        };
                        this.remember(None);
                        this.figure.recolor(key, color, from_hsla(*new));
                        // 每个选色器对应换之前的颜色，换完要重新列一遍。
                        this.select(Some(key), window, cx);
                        this.changed(cx);
                    },
                ));
                colors.push(picker);
            }
            Fields {
                title,
                note,
                texts,
                colors,
                _subscriptions: subscriptions,
            }
        });
        cx.notify();
    }

    pub(crate) fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.selected else { return };
        self.remember(None);
        self.figure.remove(key);
        self.select(None, window, cx);
        self.changed(cx);
    }

    fn ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let request = self.request.read(cx).value().trim().to_string();
        if request.is_empty() || self.asking.is_some() {
            return;
        }
        let backend = self.backend.clone();
        if self.selected.is_none() && self.figure.has_data() {
            self.status = tr(
                "数据图想换样子，请在对话里说；这里可以改文字和颜色",
                "To redraw a data chart, ask in the conversation. Text and colors can be changed here",
            )
            .into();
            cx.notify();
            return;
        }
        let part = self.selected;
        let figure = self.figure.clone();
        self.status = match part {
            Some(_) => tr(
                "AI 正在改选中的部分…",
                "The AI is changing the selected part…",
            ),
            None => tr(
                "AI 正在改整张图，可能要一两分钟…",
                "The AI is changing the figure; this can take a minute or two…",
            ),
        }
        .into();
        self.asking = Some(cx.spawn_in(window, async move |this, cx| {
            let fonts = cx.background_spawn(async { Fonts::system() }).await;
            let result =
                match part {
                    Some(part) => edit_part(&*backend, &figure, part, &request)
                        .await
                        .map(|figure| (Some(figure), None)),
                    None => revise(&*backend, &figure, &request, &fonts)
                        .await
                        .map(|reply| match reply {
                            Reply::Figure(figure, issues) => {
                                let issue = issues.first();
                                let notice = issue.map(|issue| {
                                    format!("{}: {issue}", tr("请检查", "Please check"))
                                });
                                (Some(*figure), notice)
                            }
                            Reply::NeedsData => (None, None),
                        }),
                };
            let _ = this.update_in(cx, |this, window, cx| {
                this.asking = None;
                this.finish(result, part, window, cx);
            });
        }));
        cx.notify();
    }

    fn finish(
        &mut self,
        result: Result<(Option<Figure>, Option<String>), AskError>,
        part: Option<Key>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok((Some(figure), notice)) => {
                self.remember(None);
                self.figure = figure;
                self.request
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.status = match notice {
                    Some(notice) => notice.into(),
                    None => tr(
                        "完成。注释由 AI 写，用之前请核对",
                        "Done. The notes were written by AI; check them before use",
                    )
                    .into(),
                };
                self.select(part, window, cx);
                self.changed(cx);
            }
            Ok((None, _)) => {
                self.status = needs_data().into();
            }
            Err(error) => self.status = error.to_string().into(),
        }
        cx.notify();
    }

    fn export(&mut self, format: Format, cx: &mut Context<Self>) {
        let figure = self.figure.clone();
        let name = match figure.title() {
            title if title.is_empty() => tr("矢量图", "figure").to_string(),
            title => title.replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], " "),
        };
        let extension = format.name().to_lowercase();
        let folder = dirs::document_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_default();
        let picked = cx.prompt_for_new_path(&folder, Some(&format!("{name}.{extension}")));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = picked.await else {
                return;
            };
            let path = crate::save_path::with_extension(path, &extension);
            let target = path.clone();
            let saved = cx
                .background_spawn(async move {
                    let data = match format {
                        Format::Svg => figure.to_svg().into_bytes(),
                        // 重新排一次版，保证导出的是最新的内容。
                        _ => {
                            let scene = Scene::new(&figure, &Fonts::system())
                                .map_err(|error| error.to_string())?;
                            match format {
                                Format::Png => scene.to_png(EXPORT_WIDTH),
                                _ => scene.to_pdf(),
                            }
                            .map_err(|error| error.to_string())?
                        }
                    };
                    std::fs::write(target, data).map_err(|error| error.to_string())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.status = match saved {
                    Ok(()) => format!("{} {}", tr("已导出到", "Saved to"), path.display()),
                    Err(error) => {
                        format!("{}: {error}", tr("没有导出成功", "Could not export"))
                    }
                }
                .into();
                cx.notify();
            });
        })
        .detach();
    }

    /// 放进剪贴板，可以直接粘贴到 Word 或 PPT。
    fn copy(&mut self, cx: &mut Context<Self>) {
        let figure = self.figure.clone();
        cx.spawn(async move |this, cx| {
            let png = cx.background_spawn(async move {
                let scene = Scene::new(&figure, &Fonts::system())?;
                scene.to_png(EXPORT_WIDTH)
            });
            let png = png.await;
            let _ = this.update(cx, |this, cx| {
                this.status = match png {
                    Ok(png) => {
                        let image = Image::from_bytes(ImageFormat::Png, png);
                        cx.write_to_clipboard(ClipboardItem::new_image(&image));
                        tr("已复制", "Copied").into()
                    }
                    Err(error) => error.to_string().into(),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn hit(&self, position: Point<Pixels>) -> Option<nova_figure::Hit> {
        let placement = self.placement.get();
        if placement.scale <= 0. {
            return None;
        }
        let point = position - placement.origin;
        let x = f32::from(point.x) / placement.scale;
        let y = f32::from(point.y) / placement.scale;
        self.drawn.as_ref()?.scene.hit(x, y, 5. / placement.scale)
    }

    fn click(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        // 先选中整个部分，在同一处再点一次选中里面的那个图形。
        let key = self.hit(position).map(|hit| {
            if self.selected == Some(hit.part) {
                hit.shape
            } else {
                hit.part
            }
        });
        self.select(key, window, cx);
    }

    fn press(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let hit = self.hit(position);
        let part = self.selected.filter(|key| {
            let on_it = hit.is_some_and(|hit| hit.part == *key || hit.shape == *key);
            on_it && self.asking.is_none()
        });
        self.press = Some(Press {
            start: position,
            now: position,
            part,
            offset: self.view.offset,
        });
        self.hovered = None;
        cx.notify();
    }

    fn drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(press) = &mut self.press else { return };
        press.now = position;
        if press.part.is_none() && press.is_drag() {
            self.view.offset = press.offset + (position - press.start);
        }
        cx.notify();
    }

    fn release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(press) = self.press.take() else {
            return;
        };
        cx.notify();
        if !press.is_drag() {
            if self.asking.is_none() {
                self.click(press.start, window, cx);
            }
            return;
        }
        let Some((key, drawn)) = press.part.zip(self.drawn.as_ref()) else {
            return;
        };
        let Some(area) = drawn.scene.area(&self.figure, key) else {
            return;
        };
        let moved = press.now - press.start;
        let scale = self.placement.get().scale;
        let (x, y) = (f32::from(moved.x) / scale, f32::from(moved.y) / scale);
        let mut figure = self.figure.clone();
        if figure.shift(key, area, x.into(), y.into()) {
            self.remember(None);
            self.figure = figure;
            self.changed(cx);
        } else {
            self.status = tr(
                "这一处是按数据画的，位置不能动",
                "This part is drawn from data and cannot be moved",
            )
            .into();
        }
    }

    /// 以鼠标所在的地方为中心放大或缩小。
    fn zoom(&mut self, position: Point<Pixels>, by: f32, cx: &mut Context<Self>) {
        let old = self.view;
        let zoom = (old.zoom * by).clamp(1., MAX_ZOOM);
        if zoom == 1. {
            self.view = View::default();
        } else {
            let placement = self.placement.get();
            // 画面中心不动时，鼠标下的点会移开这么多，用偏移补回来。
            let center = placement.center - old.offset;
            let from = position - center - old.offset;
            let ratio = zoom / old.zoom;
            self.view = View {
                zoom,
                offset: position - center - from * ratio,
            };
        }
        cx.notify();
    }

    fn hover(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let hovered = self.hit(position).map(|hit| (hit.part, position));
        if hovered != self.hovered {
            self.hovered = hovered;
            cx.notify();
        }
    }

    fn render_figure(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let placement = self.placement.clone();
        let shown = self.drawn.as_ref().map(|drawn| {
            let area = |key| drawn.scene.area(&self.figure, key);
            (
                drawn.image.clone(),
                drawn.scene.width(),
                drawn.scene.height(),
                self.selected.and_then(area),
                self.hovered.and_then(|(key, _)| area(key)),
            )
        });
        let accent = cx.theme().blue;
        let view = self.view;
        let (this, draw_width) = (cx.weak_entity(), self.draw_width);
        let dragged = self
            .press
            .filter(|press| press.part.is_some() && press.is_drag())
            .map_or(Point::default(), |press| press.now - press.start);
        let picture = canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                let Some((image, width, height, selected, hovered)) = shown else {
                    return;
                };
                let room = bounds.size - size(px(MARGIN * 2.), px(MARGIN * 2.));
                let scale = (f32::from(room.width) / width)
                    .min(f32::from(room.height) / height)
                    .max(0.01)
                    * view.zoom;
                let size = size(px(width * scale), px(height * scale));
                let center = bounds.center() + view.offset;
                let frame = Bounds::centered_at(center, size);
                placement.set(Placement {
                    origin: frame.origin,
                    center,
                    scale,
                });
                let wanted = (width * scale * window.scale_factor())
                    .round()
                    .min(MAX_DRAW_WIDTH);
                if wanted != draw_width {
                    let _ = this.update(cx, |this, cx| {
                        this.draw_width = wanted;
                        this.draw(cx);
                    });
                }
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    let _ = window.paint_image(frame, frame, Corners::default(), image, 0, false);
                    let mut outline =
                        |area: Option<Area>, by: Point<Pixels>, color: Hsla, width: f32| {
                            let Some(area) = area else { return };
                            let pad = 3.;
                            let corner = by
                                + point(
                                    px(area.x * scale - pad) + frame.origin.x,
                                    px(area.y * scale - pad) + frame.origin.y,
                                );
                            let size = gpui_kit::size(
                                px(area.width * scale + pad * 2.),
                                px(area.height * scale + pad * 2.),
                            );
                            window.paint_quad(quad(
                                Bounds::new(corner, size),
                                px(4.),
                                transparent_black(),
                                px(width),
                                color,
                                BorderStyle::Solid,
                            ));
                        };
                    outline(hovered, Point::default(), accent.opacity(0.5), 1.);
                    outline(selected, dragged, accent, 2.);
                });
            },
        )
        .size_full();
        div()
            .id("figure")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(cx.theme().muted)
            .child(picture)
            .on_mouse_move(
                cx.listener(|this, event: &MouseMoveEvent, _, cx| match this.press {
                    Some(_) => this.drag(event.position, cx),
                    None => this.hover(event.position, cx),
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| this.press(event.position, cx)),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.release(window, cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.release(window, cx)),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let lines = f32::from(event.delta.pixel_delta(px(20.)).y) / 20.;
                this.zoom(event.position, 1.08f32.powf(lines.clamp(-4., 4.)), cx);
            }))
            .on_hover(cx.listener(|this, inside: &bool, _, cx| {
                if !inside && this.hovered.take().is_some() {
                    cx.notify();
                }
            }))
    }

    /// 鼠标旁边的注释。
    fn render_note(&self, cx: &App) -> Option<AnyElement> {
        // 选中的部分，注释已经在右边了。
        let (key, position) = self
            .hovered
            .filter(|(key, _)| Some(*key) != self.selected)?;
        let part = self.figure.part(key)?;
        if part.title.is_empty() && part.note.is_empty() {
            return None;
        }
        let card = div()
            .max_w(px(300.))
            .p_2()
            .flex()
            .flex_col()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .shadow_md()
            .text_sm()
            .child(div().font_weight(FontWeight::SEMIBOLD).child(part.title))
            .when(!part.note.is_empty(), |card| {
                card.child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child(part.note),
                )
            });
        let place = anchored()
            .position(position + point(px(14.), px(18.)))
            .snap_to_window_with_margin(px(8.));
        Some(deferred(place.child(card)).into_any_element())
    }

    fn render_fields(&self, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.asking.is_some();
        let wide = self.wide;
        let panel = div()
            .id("fields")
            .flex_none()
            .overflow_y_scroll()
            .map(|panel| match wide {
                true => panel.w(px(280.)).h_full().border_l_1(),
                false => panel.w_full().max_h(relative(0.5)).border_t_1(),
            })
            .p_3()
            .flex()
            .flex_col()
            .gap_3()
            .text_sm()
            .border_color(cx.theme().border);
        let muted = cx.theme().muted_foreground;
        let label = |text| div().text_color(muted).child(text);
        let Some(fields) = &self.fields else {
            return panel
                .child(label(tr(
                    "点图里的任何一个部分，就能看注释、改文字和颜色。再点一次，选中里面的单个图形。选中后可以拖动，滚轮放大。",
                    "Click any part to see its note and change its text and colors. Click again to select a single shape inside it. Drag a selected part to move it; scroll to zoom.",
                )))
                .into_any_element();
        };
        let group = || div().flex().flex_col().gap_1();
        panel
            .child(
                group()
                    .child(label(tr("名字", "Name")))
                    .child(Input::new(&fields.title).disabled(busy)),
            )
            .child(
                group()
                    .child(label(tr("注释", "Note")))
                    .child(Textarea::new(&fields.note).disabled(busy)),
            )
            .when(!fields.texts.is_empty(), |panel| {
                let inputs = fields.texts.iter();
                panel.child(
                    group()
                        .child(label(tr("图里的文字", "Text in the figure")))
                        .children(inputs.map(|input| Input::new(input).disabled(busy))),
                )
            })
            .when(!fields.colors.is_empty() && !busy, |panel| {
                let pickers = fields.colors.iter().map(ColorPicker::new);
                panel.child(
                    group()
                        .child(label(tr("颜色", "Colors")))
                        .child(div().flex().flex_wrap().gap_2().children(pickers)),
                )
            })
            .child(
                Button::new("remove")
                    .outline()
                    .small()
                    .disabled(busy)
                    .label(tr("删除这个部分", "Delete this part"))
                    .on_click(cx.listener(|this, _, window, cx| this.remove(window, cx))),
            )
            .into_any_element()
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.asking.is_some();
        let button = |id: &'static str, label: &'static str| {
            Button::new(id).ghost().small().label(label).disabled(busy)
        };
        let this = cx.weak_entity();
        let export = button("export", tr("导出", "Export"))
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, _, _| {
                [Format::Svg, Format::Png, Format::Pdf]
                    .into_iter()
                    .fold(menu, |menu, format| {
                        let this = this.clone();
                        menu.item(PopupMenuItem::new(format.name()).on_click(move |_, _, cx| {
                            let _ = this.update(cx, |this, cx| this.export(format, cx));
                        }))
                    })
            });
        div()
            .flex()
            .items_center()
            .gap_1()
            .p_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                button("undo", tr("撤销", "Undo"))
                    .disabled(busy || self.undo.is_empty())
                    .on_click(cx.listener(|this, _, window, cx| this.step(true, window, cx))),
            )
            .child(
                button("redo", tr("重做", "Redo"))
                    .disabled(busy || self.redo.is_empty())
                    .on_click(cx.listener(|this, _, window, cx| this.step(false, window, cx))),
            )
            .child(
                button("fit", tr("适合窗口", "Fit"))
                    .disabled(self.view == View::default())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.view = View::default();
                        cx.notify();
                    })),
            )
            .child(div().flex_1())
            .child(
                button("copy", tr("复制图片", "Copy image"))
                    .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
            )
            .child(export)
    }

    fn render_request(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let target = self
            .selected
            .and_then(|key| self.figure.part(key))
            .map(|part| {
                let name = match part.title.is_empty() {
                    true => tr("选中的图形", "the selected shape").to_string(),
                    false => part.title,
                };
                format!("{}{name}", tr("只改：", "Change only: "))
            });
        let send = match self.asking {
            Some(_) => Button::new("stop")
                .label(tr("停止", "Stop"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.asking = None;
                    this.status = tr("已停止，图没有变", "Stopped; the figure is unchanged").into();
                    cx.notify();
                })),
            None => Button::new("ask")
                .primary()
                .label(match target {
                    Some(_) => tr("改这一处", "Change this part"),
                    None => tr("改整张图", "Change the figure"),
                })
                .on_click(cx.listener(|this, _, window, cx| this.ask(window, cx))),
        };
        div()
            .p_3()
            .flex()
            .flex_col()
            .gap_1()
            .border_t_1()
            .border_color(cx.theme().border)
            .text_sm()
            .children(target.map(|text| div().text_color(cx.theme().blue).child(text)))
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap_2()
                    .child(div().flex_1().child(Textarea::new(&self.request)))
                    .child(send),
            )
            .when(!self.status.is_empty(), |panel| {
                panel.child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child(self.status.clone()),
                )
            })
    }
}

impl Render for FigureView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        // 右侧栏可以拖宽，也可以占满窗口。
        let measure = canvas(
            move |bounds, _, cx| {
                let wide = bounds.size.width > WIDE;
                let _ = this.update(cx, |this, cx| {
                    if this.wide != wide {
                        this.wide = wide;
                        cx.notify();
                    }
                });
            },
            |_, _, _, _| {},
        );
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(measure.absolute().size_full())
            .child(self.render_toolbar(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .when(!self.wide, |body| body.flex_col())
                    .child(self.render_figure(cx))
                    .child(self.render_fields(cx)),
            )
            .child(self.render_request(cx))
            .children(self.render_note(cx))
    }
}

fn placeholder() -> &'static str {
    tr(
        "说说想怎么改；选中一个部分时，只改那一处",
        "Say what to change. With a part selected, only that part changes",
    )
}

/// 要的是数据图，却没有数据。
pub fn needs_data() -> &'static str {
    tr(
        "这种图要用真实数据画，AI 不会编数字。请先添加一张表格",
        "This kind of chart needs real data; the AI will not make up numbers. Add a table first",
    )
}

pub fn to_image(picture: nova_figure::Picture) -> Arc<RenderImage> {
    let mut pixels = picture.rgba;
    // 界面框架要的顺序是蓝、绿、红。
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let buffer = image::RgbaImage::from_raw(picture.width, picture.height, pixels)
        .expect("像素数和尺寸一致");
    Arc::new(RenderImage::new([image::Frame::new(buffer)]))
}

fn to_hsla(color: Color) -> Hsla {
    let hex = u32::from_be_bytes([0, color.red, color.green, color.blue]);
    rgb(hex).into()
}

fn from_hsla(color: Hsla) -> Color {
    let color = Rgba::from(color);
    let byte = |part: f32| (part * 255.).round() as u8;
    Color {
        red: byte(color.r),
        green: byte(color.g),
        blue: byte(color.b),
    }
}
