//! “图片”和“视频”页面：模板、输入框、作品，以及放大看和接着改。

mod composer;
mod detail;
mod settings;
mod templates;
mod vendors;
mod works;

use std::{cell::Cell, path::PathBuf, rc::Rc, sync::Arc};

use gpui_kit::{
    assets::IconName as Lucide,
    component::{
        ActiveTheme as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        input::{InputEvent, InputState, TextareaState},
        progress::Progress,
        spinner::Spinner,
    },
    prelude::*,
    *,
};
use nova_core::{Area, ImageKind, Picture, Ratio, tr};
use nova_providers::{DrawingOptions, FilmOptions};
use nova_store::{Store, Work, WorkKind, WorkState};

pub use self::works::{Works, WorksEvent};
use self::{
    settings::{Options, Settings, seconds_label},
    templates::Template,
    works::{Ask, Order, Remedy, Stage},
};
use crate::{
    attachments::{Source, from_clipboard, to_picture},
    model::{Provider, SharedModels},
    model_menu::ModelMenu,
    side_panel::WebPage,
};

/// 作品一次先显示这么多，缩略图不会一下子占很多内存。
const SHOWN: usize = 60;
/// 一次往后接几秒。
const MORE_SECONDS: u32 = 6;
const CARD: f32 = 172.;

/// 一张参考图的用处。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    /// 图片页：按 [`settings::uses`] 里的第几种来用。
    Use(usize),
    First,
    Last,
    Reference,
}

struct Slot {
    picture: Picture,
    preview: Arc<Image>,
    role: Role,
}

/// 正在填的模板。
struct Filling {
    template: &'static Template,
    parts: Vec<Part>,
}

enum Part {
    Text(String),
    Blank {
        input: Entity<InputState>,
        _changed: Subscription,
    },
}

/// 正在放大看的作品。
struct Detail {
    id: String,
    /// 只改这一块。
    area: Option<Area>,
    /// 正在圈。
    picking: bool,
    from: Option<(f32, f32)>,
    /// 图片的宽和高，还没读出来时是空的。
    size: Option<(u32, u32)>,
    /// 画图片的地方，用来换算鼠标位置。
    stage: Rc<Cell<Bounds<Pixels>>>,
    /// 播放视频的网页控件。
    player: Option<Entity<WebPage>>,
    /// 从这里发出去、还在改的作品。做好后自动换过去。
    next: Option<String>,
}

pub enum StudioEvent {
    /// 拿这张图去做视频。
    MakeVideo(PathBuf),
    OpenSettings,
}

impl EventEmitter<StudioEvent> for Studio {}

pub struct Studio {
    kind: WorkKind,
    works: Entity<Works>,
    models: SharedModels,
    menu: ModelMenu,
    store: Store,
    /// 正在看“我的作品”，否则看模板。
    mine: bool,
    full: bool,
    input: Entity<TextareaState>,
    filling: Option<Filling>,
    slots: Vec<Slot>,
    settings: Settings,
    /// 改图时另有一份设置，不影响下次新画的。
    editing: Settings,
    /// 做视频用的模型。画图的在 [`SharedModels`] 里，和聊天共用。
    film_model: Option<(Provider, String)>,
    /// 模型面板里正在看哪一家。
    vendor: Option<vendors::Vendor>,
    detail: Option<Detail>,
    notice: Option<SharedString>,
    /// 模板的样图，解码一次后一直用。
    samples: Vec<Arc<Image>>,
}

fn placeholder(kind: WorkKind, detail: bool) -> &'static str {
    match (kind, detail) {
        (WorkKind::Image, true) => tr("想怎么改这张图？", "How should this picture change?"),
        (WorkKind::Image, false) => tr("描述想要的图片", "Describe the picture you want"),
        (WorkKind::Video, _) => tr("描述想要的视频", "Describe the video you want"),
    }
}

/// 没有起名的作品，用描述的开头当名字。
pub fn title_of(prompt: &str) -> String {
    const CHARS: usize = 16;
    let line = prompt.trim().lines().next().unwrap_or_default();
    match line.char_indices().nth(CHARS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.into(),
    }
}

/// 打开一张图在界面里显示用。
fn preview(picture: &Picture) -> Arc<Image> {
    let format = match picture.kind {
        ImageKind::Png => ImageFormat::Png,
        ImageKind::Jpeg => ImageFormat::Jpeg,
        ImageKind::Gif => ImageFormat::Gif,
        ImageKind::Webp => ImageFormat::Webp,
    };
    Arc::new(Image::from_bytes(format, picture.data.to_vec()))
}

impl Studio {
    pub fn new(
        kind: WorkKind,
        works: Entity<Works>,
        menu: ModelMenu,
        store: Store,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .submit_on_enter(true)
                .placeholder(placeholder(kind, false))
        });
        cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::PressEnter { shift: false, .. } => this.send(window, cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        })
        .detach();
        cx.observe(&works, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(&works, window, |this, _, event, window, cx| {
            let WorksEvent::Done(id) = event;
            let next = this.detail.as_ref().and_then(|detail| detail.next.as_ref());
            if next == Some(id) {
                this.open(id, window, cx);
            }
        })
        .detach();
        let saved = store.setting(Self::key(kind));
        let model = store.setting("studio.video.model");
        cx.spawn(async move |this, cx| {
            let saved = saved.await.ok().and_then(Result::ok).flatten();
            let model = model.await.ok().and_then(Result::ok).flatten();
            let _ = this.update(cx, |this, cx| {
                if let Some(saved) = saved.and_then(|saved| serde_json::from_str(&saved).ok()) {
                    this.settings = saved;
                }
                this.film_model = model.and_then(|model| {
                    let (provider, model) = model.split_once('/')?;
                    Some((Provider::from_key(provider)?, model.to_string()))
                });
                cx.notify();
            });
        })
        .detach();
        let samples = templates::all(kind).iter().map(|template| {
            Arc::new(Image::from_bytes(
                ImageFormat::Jpeg,
                template.sample.to_vec(),
            ))
        });
        Self {
            kind,
            works,
            models: menu.models.clone(),
            menu,
            store,
            mine: false,
            full: false,
            input,
            filling: None,
            slots: Vec::new(),
            settings: Settings::default(),
            editing: Settings::default(),
            film_model: None,
            vendor: None,
            detail: None,
            notice: None,
            samples: samples.collect(),
        }
    }

    fn key(kind: WorkKind) -> &'static str {
        match kind {
            WorkKind::Image => "studio.image",
            WorkKind::Video => "studio.video",
        }
    }

    pub fn language_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 模板的文字已经填进去了，留着旧语言会很奇怪。
        self.filling = None;
        self.update_placeholder(window, cx);
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    pub fn has_draft(&self, cx: &App) -> bool {
        !self.slots.is_empty()
            || self.filling.is_some()
            || !self.input.read(cx).value().trim().is_empty()
    }

    fn update_placeholder(&self, window: &mut Window, cx: &mut Context<Self>) {
        let text = placeholder(self.kind, self.detail.is_some());
        self.input
            .update(cx, |input, cx| input.set_placeholder(text, window, cx));
        cx.notify();
    }

    /// 全部能用的模型，新的在前。
    fn choices(&self) -> Vec<(Provider, String)> {
        let models = self.models.borrow();
        let found = match self.kind {
            WorkKind::Image => models.drawing_models(),
            WorkKind::Video => models.film_models(),
        };
        let found = found.into_iter();
        found
            .flat_map(|(provider, names)| names.into_iter().map(move |name| (provider, name)))
            .collect()
    }

    fn model(&self) -> Option<(Provider, String)> {
        match self.kind {
            WorkKind::Image => self.models.borrow().drawing(),
            WorkKind::Video => {
                let choices = self.choices();
                let chosen = self.film_model.clone();
                chosen
                    .filter(|chosen| choices.contains(chosen))
                    .or_else(|| choices.into_iter().next())
            }
        }
    }

    fn choose_model(
        &mut self,
        provider: Provider,
        model: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.notice = None;
        match self.kind {
            WorkKind::Image => {
                let choose = self.menu.choose_drawing.clone();
                let model = model.to_string();
                // 选择要交给外面保存，这里正在更新，等更新完再说。
                window.defer(cx, move |window, cx| choose(provider, &model, window, cx));
            }
            WorkKind::Video => {
                self.film_model = Some((provider, model.into()));
                let value = format!("{}/{model}", provider.key());
                drop(self.store.set_setting("studio.video.model", value));
                // 新模型用不上的图不留着，免得以为会用到。
                let options = FilmOptions::of(model);
                let mut references = 0;
                self.slots.retain(|slot| match slot.role {
                    Role::Last => options.last,
                    Role::Reference => {
                        references += 1;
                        references <= options.references
                    }
                    Role::Use(_) | Role::First => true,
                });
            }
        }
        cx.notify();
    }

    fn options(&self) -> Options {
        let model = self.model().map(|(_, model)| model).unwrap_or_default();
        let has = |role| self.slots.iter().any(|slot| slot.role == role);
        match self.kind {
            WorkKind::Image => Options::Image(DrawingOptions::of(&model)),
            WorkKind::Video => Options::Video {
                model: FilmOptions::of(&model),
                first: has(Role::First),
                references: has(Role::Reference),
            },
        }
    }

    fn settings(&self) -> &Settings {
        match self.detail {
            Some(_) => &self.editing,
            None => &self.settings,
        }
    }

    fn change_settings(&mut self, change: impl FnOnce(&mut Settings), cx: &mut Context<Self>) {
        if self.detail.is_some() {
            change(&mut self.editing);
        } else {
            change(&mut self.settings);
            if let Ok(value) = serde_json::to_string(&self.settings) {
                drop(self.store.set_setting(Self::key(self.kind), value));
            }
        }
        cx.notify();
    }

    fn pick_template(
        &mut self,
        template: &'static Template,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prompt = tr(template.prompt.0, template.prompt.1);
        let parts = templates::parts(prompt).into_iter().map(|(text, blank)| {
            if !blank {
                return Part::Text(text);
            }
            let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
            let changed =
                cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.send(window, cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                });
            Part::Blank {
                input,
                _changed: changed,
            }
        });
        let parts = parts.collect();
        self.filling = Some(Filling { template, parts });
        self.slots.clear();
        self.notice = None;
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        // 样图是竖的，照着做就先选竖的；用自己的图时跟着图走。
        let ratio = match (template.pictures, self.kind) {
            (1.., _) => Ratio::Auto,
            (0, _) if template.id.ends_with("cat") => Ratio::Sides(3, 2),
            (0, WorkKind::Image) => Ratio::Sides(2, 3),
            (0, WorkKind::Video) => Ratio::Sides(9, 16),
        };
        self.change_settings(|settings| settings.set_ratio(ratio), cx);
    }

    /// 现在写好的描述。
    fn prompt(&self, cx: &App) -> String {
        let text: String = match &self.filling {
            Some(filling) => {
                let parts = filling.parts.iter().map(|part| match part {
                    Part::Text(text) => text.clone(),
                    Part::Blank { input, .. } => input.read(cx).value().to_string(),
                });
                parts.collect()
            }
            None => self.input.read(cx).value().to_string(),
        };
        text.trim().into()
    }

    /// 不用模板了，把整段话放进输入框随便改。
    fn write_freely(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.prompt(cx);
        self.filling = None;
        self.set_text(text, window, cx);
    }

    fn set_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.filling = None;
        self.input.update(cx, |input, cx| {
            let end = text.len();
            input.set_value(text, window, cx);
            input.set_selected_range(end..end, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// 模板还差几张图。
    fn missing(&self) -> usize {
        let needed = self.filling.as_ref().map_or(0, |f| f.template.pictures);
        needed.saturating_sub(self.slots.len())
    }

    fn can_send(&self, cx: &App) -> bool {
        self.model().is_some()
            && self.missing() == 0
            && !self.prompt(cx).is_empty()
            && !crate::update::blocked(cx)
            && !(self.detail.is_some() && self.kind == WorkKind::Video)
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_send(cx) {
            return;
        }
        let Some((provider, model)) = self.model() else {
            return;
        };
        let (prompt, options) = (self.prompt(cx), self.options());
        let title = match &self.filling {
            Some(filling) => tr(filling.template.name.0, filling.template.name.1).into(),
            None => title_of(&prompt),
        };
        let order = Order {
            title,
            detail: self.settings().summary(options),
            prompt: prompt.clone(),
            from: None,
            root: None,
            provider,
            model,
        };
        self.notice = self.cannot_take_pictures();
        if self.notice.is_some() {
            return cx.notify();
        }
        if self.detail.is_some() {
            return self.send_edit(order, window, cx);
        }
        let slots = std::mem::take(&mut self.slots);
        match self.kind {
            WorkKind::Image => {
                let uses = slots.iter().map(|slot| match slot.role {
                    Role::Use(used) => used,
                    _ => 0,
                });
                let uses: Vec<_> = uses.collect();
                let pictures = slots.into_iter().map(|slot| slot.picture).collect();
                let drawing = self.settings.drawing(&prompt, pictures, &uses, options);
                self.works
                    .update(cx, |works, cx| works.draw(order, drawing, cx));
            }
            WorkKind::Video => {
                let mut film = self.settings.film(&prompt, options);
                for slot in slots {
                    match slot.role {
                        Role::Last => film.last = Some(slot.picture),
                        Role::Reference => film.references.push(slot.picture),
                        Role::First | Role::Use(_) => film.first = Some(slot.picture),
                    }
                }
                self.works
                    .update(cx, |works, cx| works.film(order, film, cx));
            }
        }
        self.filling = None;
        self.mine = true;
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    /// 换成不能改图的模型以后，输入框里的图就用不上了。发出去之前说明，不白画一张。
    fn cannot_take_pictures(&self) -> Option<SharedString> {
        let Options::Image(model) = self.options() else {
            return None;
        };
        let detail = self.detail.as_ref();
        let count = detail.map_or(self.slots.len(), |_| 1);
        let area = detail.is_some_and(|detail| detail.area.is_some());
        let reason = if model.pictures == 0 && count > 0 {
            tr(
                "这个模型不能改图，也不能用参考图，请换一个模型",
                "This model cannot edit or use pictures. Choose another one",
            )
            .to_string()
        } else if count > model.pictures {
            tr(
                "这个模型最多放 {n} 张图",
                "This model takes at most {n} pictures",
            )
            .replace("{n}", &model.pictures.to_string())
        } else if area && !model.area {
            tr(
                "这个模型不能只改圈出的地方，请换一个模型",
                "This model cannot edit only the marked area. Choose another one",
            )
            .to_string()
        } else {
            return None;
        };
        Some(reason.into())
    }

    /// 按要求改正在看的这张图。
    fn send_edit(&mut self, mut order: Order, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail else { return };
        let (id, area) = (detail.id.clone(), detail.area);
        let works = self.works.read(cx);
        let Some(work) = works.get(&id) else { return };
        let Some(file) = works.file(work) else {
            return;
        };
        order.root = Some(work.root.clone());
        order.from = Some(id.clone());
        order.title = work.title.clone();
        order.detail = match area {
            Some(_) => tr("只改圈出的地方", "Only the marked area").into(),
            None => tr("整张修改", "Whole picture edited").into(),
        };
        let options = self.options();
        let settings = self.editing.clone();
        let read = cx.background_spawn(async move { to_picture(&file) });
        cx.spawn_in(window, async move |this, cx| {
            let picture = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let picture = match picture {
                    Ok(picture) => picture,
                    Err(error) => {
                        this.notice = Some(error.into());
                        return cx.notify();
                    }
                };
                let mut drawing = settings.drawing(&order.prompt, vec![picture], &[], options);
                drawing.area = area;
                let started = this
                    .works
                    .update(cx, |works, cx| works.draw(order, drawing, cx));
                if let Some(detail) = this.detail.as_mut().filter(|detail| detail.id == id) {
                    // 先画好的是最后一个。
                    detail.next = started.last().cloned();
                    (detail.area, detail.picking) = (None, false);
                }
                this.input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                cx.notify();
            });
        })
        .detach();
    }

    /// 再放一张图时，它是什么用处。放不下时说明原因。
    fn next_role(&self) -> Result<Role, &'static str> {
        let count = |role| self.slots.iter().filter(|slot| slot.role == role).count();
        match self.options() {
            _ if self.detail.is_some() => Err(tr(
                "这张图已经放进来了，直接说怎么改就行",
                "This picture is already included. Just say what to change",
            )),
            Options::Image(model) if model.pictures == 0 => Err(tr(
                "这个模型不能用参考图，换一个模型试试",
                "This model cannot use pictures. Try another one",
            )),
            Options::Image(model) if self.slots.len() >= model.pictures => {
                Err(tr("参考图放满了", "No room for more pictures"))
            }
            Options::Image(_) => Ok(Role::Use(0)),
            Options::Video { model, .. } => {
                let references = count(Role::Reference);
                if references > 0 && references < model.references {
                    Ok(Role::Reference)
                } else if references > 0 {
                    Err(tr("参考图放满了", "No room for more pictures"))
                } else if count(Role::First) == 0 {
                    Ok(Role::First)
                } else if model.last && count(Role::Last) == 0 {
                    Ok(Role::Last)
                } else if model.references == 0 {
                    Err(tr(
                        "这个模型放不下更多图了",
                        "This model cannot take more pictures",
                    ))
                } else {
                    Err(tr(
                        "首帧已经放好了。想用参考图，请先移除首帧",
                        "The first frame is set. Remove it to use reference pictures",
                    ))
                }
            }
        }
    }

    fn add_picture(&mut self, picture: Picture, role: Option<Role>, cx: &mut Context<Self>) {
        match role.map_or_else(|| self.next_role(), Ok) {
            Ok(role) => {
                self.notice = None;
                self.slots.push(Slot {
                    preview: preview(&picture),
                    picture,
                    role,
                });
            }
            Err(reason) => self.notice = Some(reason.into()),
        }
        cx.notify();
    }

    /// 在后台读图，读好后放进输入框。
    fn add_sources(&mut self, sources: Vec<Source>, role: Option<Role>, cx: &mut Context<Self>) {
        for source in sources {
            let read = cx.background_spawn(async move { source.into_picture() });
            cx.spawn(async move |this, cx| {
                let read = read.await;
                let _ = this.update(cx, |this, cx| match read {
                    Ok(picture) => this.add_picture(picture, role, cx),
                    Err(error) => {
                        this.notice = Some(error.into());
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    fn pick_pictures(&mut self, role: Option<Role>, cx: &mut Context<Self>) {
        if role.is_none()
            && let Err(reason) = self.next_role()
        {
            self.notice = Some(reason.into());
            return cx.notify();
        }
        let many = !matches!(role, Some(Role::First | Role::Last));
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: many,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let sources = paths.into_iter().map(Source::File).collect();
            let _ = this.update(cx, |this, cx| this.add_sources(sources, role, cx));
        })
        .detach();
    }

    fn paste(&mut self, item: &ClipboardItem, cx: &mut Context<Self>) -> bool {
        let Some(sources) = from_clipboard(item) else {
            return false;
        };
        self.add_sources(sources, None, cx);
        true
    }

    /// 从别的页面带一张图过来做视频。
    pub fn start_from(&mut self, file: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.close(window, cx);
        self.slots.clear();
        self.mine = false;
        self.add_sources(vec![Source::File(file)], Some(Role::First), cx);
        let text = tr(
            "画面里的主角慢慢动起来，镜头轻轻推近",
            "The subject slowly comes to life as the camera gently pushes in",
        );
        self.set_text(text.into(), window, cx);
    }

    /// 放大看一个作品。
    pub fn open(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let works = self.works.read(cx);
        let Some(file) = works.get(id).and_then(|work| works.file(work)) else {
            return;
        };
        self.forget_picture(cx);
        self.mine = true;
        self.filling = None;
        self.slots.clear();
        self.notice = None;
        self.editing = Settings::default();
        let player = (self.kind == WorkKind::Video)
            .then(|| url::Url::from_file_path(&file).ok())
            .flatten()
            .map(|url| cx.new(|cx| WebPage::player(url.into(), window, cx)));
        self.detail = Some(Detail {
            id: id.into(),
            area: None,
            picking: false,
            from: None,
            size: None,
            stage: Default::default(),
            player,
            next: None,
        });
        if self.kind == WorkKind::Image {
            let shown = id.to_string();
            let read = cx.background_spawn(async move { image::image_dimensions(file).ok() });
            cx.spawn(async move |this, cx| {
                let size = read.await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(detail) = this.detail.as_mut().filter(|d| d.id == shown) {
                        detail.size = size;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.update_placeholder(window, cx);
    }

    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.detail.is_none() {
            return;
        }
        self.forget_picture(cx);
        self.detail = None;
        self.notice = None;
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.update_placeholder(window, cx);
    }

    /// 原图很大，不看了就从内存里去掉。
    fn forget_picture(&self, cx: &mut Context<Self>) {
        let works = self.works.read(cx);
        let work = self.detail.as_ref().and_then(|d| works.get(&d.id));
        if let Some(file) = work.and_then(|work| works.file(work)) {
            ImageSource::from(file).remove_asset(cx);
        }
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = |id: &'static str, label: &'static str, mine: bool, now: bool| {
            Button::new(id)
                .ghost()
                .label(label)
                .selected(mine == now)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.mine = mine;
                    cx.notify();
                }))
        };
        div()
            .flex()
            .justify_center()
            .gap_1()
            .pt_3()
            .child(tab(
                "studio-templates",
                tr("模板", "Templates"),
                false,
                self.mine,
            ))
            .child(tab(
                "studio-mine",
                tr("我的作品", "My work"),
                true,
                self.mine,
            ))
    }

    fn render_templates(&self, cx: &mut Context<Self>) -> Div {
        let chosen = self.filling.as_ref().map(|filling| filling.template.id);
        let video = self.kind == WorkKind::Video;
        let cards = templates::all(self.kind).iter().zip(&self.samples);
        let cards: Vec<_> = cards
            .map(|(template, sample)| {
                let on = chosen == Some(template.id);
                let border = if on {
                    cx.theme().primary
                } else {
                    cx.theme().border
                };
                div()
                    .id(template.id)
                    .w(px(CARD))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.pick_template(template, window, cx)
                    }))
                    .child(
                        frame(border)
                            .when(on, |this| this.border_2())
                            .child(
                                img(sample.clone())
                                    .size_full()
                                    .rounded_lg()
                                    .object_fit(ObjectFit::Cover),
                            )
                            .children(video.then(play_mark)),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .child(tr(template.name.0, template.name.1)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr(template.about.0, template.about.1)),
                    )
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .text_center()
                    .text_color(cx.theme().muted_foreground)
                    .child(match self.kind {
                        WorkKind::Image => tr(
                            "选一个模板，改几个词就能画",
                            "Pick a template and change a few words",
                        ),
                        WorkKind::Video => tr(
                            "选一个模板，改几个词就能做视频",
                            "Pick a template and change a few words",
                        ),
                    }),
            )
            .child(
                // 补几个看不见的空位，最后一行就靠左对齐。
                grid()
                    .children(cards)
                    .children((0..6).map(|_| div().w(px(CARD)))),
            )
    }

    fn render_mine(&self, cx: &mut Context<Self>) -> Div {
        let works: Vec<Work> = self.works.read(cx).list(self.kind).cloned().collect();
        if works.is_empty() {
            return div()
                .py_16()
                .text_center()
                .text_color(cx.theme().muted_foreground)
                .child(match self.kind {
                    WorkKind::Image => tr(
                        "画好的图片都会放在这里，只存在这台电脑上",
                        "Your pictures will appear here. They stay on this computer",
                    ),
                    WorkKind::Video => tr(
                        "做好的视频都会放在这里，只存在这台电脑上",
                        "Your videos will appear here. They stay on this computer",
                    ),
                });
        }
        let limit = if self.full { works.len() } else { SHOWN };
        let more = (works.len() > limit).then(|| {
            div().flex().justify_center().child(
                Button::new("studio-more")
                    .ghost()
                    .label(format!("{} ({})", tr("显示全部", "Show all"), works.len()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.full = true;
                        cx.notify();
                    })),
            )
        });
        let tiles: Vec<_> = works
            .iter()
            .take(limit)
            .map(|work| self.render_work(work, cx))
            .collect();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(grid().justify_start().children(tiles))
            .children(more)
    }

    /// 没做成时最省事的补救办法。
    fn render_remedy(&self, work: &Work, cx: &mut Context<Self>) -> Option<Button> {
        let label = match self.works.read(cx).remedy(work)? {
            Remedy::Fetch => tr("重新下载", "Download again"),
            Remedy::Again => tr("再试一次", "Try again"),
        };
        let id = work.id.clone();
        let button = Button::new(SharedString::from(format!("remedy-{id}")));
        Some(
            button
                .xsmall()
                .label(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.works.update(cx, |works, cx| works.retry(&id, cx));
                })),
        )
    }

    /// 停止多半是想换个说法：输入框空着时，把描述和图放回去。
    fn stop(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let fresh = self.works.read(cx).get(id).is_some_and(|w| w.root == id);
        let empty = self.prompt(cx).is_empty() && self.slots.is_empty();
        if fresh && empty && self.detail.is_none() {
            self.rework(id, window, cx);
        }
        self.works.update(cx, |works, cx| works.stop(id, cx));
    }

    /// 改一改没做成的作品：当时的描述和图都放回来。
    fn rework(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let works = self.works.read(cx);
        let Some(work) = works.get(id) else { return };
        let (prompt, root) = (work.prompt.clone(), work.root.clone());
        let ask = works.ask(id).cloned();
        if root != id && self.kind == WorkKind::Image {
            // 改图没成功的，回到被改的那张。
            let from = ask.and_then(|(order, _)| order.from).unwrap_or(root);
            self.open(&from, window, cx);
        } else if let Some((_, ask)) = ask {
            self.slots.clear();
            let pictures: Vec<_> = match ask {
                Ask::Draw(drawing) => drawing.pictures.into_iter().map(|p| (p, None)).collect(),
                Ask::Film(film) => {
                    let first = film.first.map(|picture| (picture, Some(Role::First)));
                    let last = film.last.map(|picture| (picture, Some(Role::Last)));
                    let others = film.references.into_iter();
                    let others = others.map(|picture| (picture, Some(Role::Reference)));
                    first.into_iter().chain(last).chain(others).collect()
                }
            };
            for (picture, role) in pictures {
                self.add_picture(picture, role, cx);
            }
        }
        self.set_text(prompt, window, cx);
    }

    fn render_work(&self, work: &Work, cx: &mut Context<Self>) -> AnyElement {
        let works = self.works.read(cx);
        let (thumb, stage) = (works.thumb(work), works.stage(&work.id).cloned());
        let video = work.kind == WorkKind::Video;
        let muted = cx.theme().muted_foreground;
        let id = |name: &str| SharedString::from(format!("{name}-{}", work.id));
        let picture = thumb.map(|thumb| {
            img(thumb)
                .size_full()
                .rounded_lg()
                .object_fit(ObjectFit::Cover)
        });
        let tile = frame(cx.theme().border).bg(cx.theme().muted);
        let centre = || {
            div()
                .absolute()
                .inset_0()
                .p_3()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .text_center()
                .text_xs()
        };
        let small = |name: &str, label: &'static str| Button::new(id(name)).xsmall().label(label);
        let (about, key) = (work.detail.clone(), work.id.clone());
        let tile = match &work.state {
            WorkState::Done => tile
                // 只用文字做的视频没有封面，别留一块空白。
                .when(picture.is_none(), |tile| {
                    let icon = if video { Lucide::Video } else { Lucide::Image };
                    tile.child(centre().child(Icon::new(icon).size_8().text_color(muted)))
                })
                .children(picture)
                .when(video, |tile| tile.child(play_mark())),
            WorkState::Running => {
                let interrupted = match &stage {
                    Some(Stage::Interrupted(reason)) => Some(reason.clone()),
                    _ => None,
                };
                let progress = match &stage {
                    Some(Stage::Progress(done)) => Some(*done),
                    _ => None,
                };
                let label: SharedString = match (&interrupted, progress) {
                    (Some(_), _) => tr("暂时取不到", "Cannot reach it right now").into(),
                    (_, Some(done)) => format!("{} {done}%", tr("正在做", "Making it")).into(),
                    _ if stage == Some(Stage::Fetching) => tr("正在下载", "Downloading").into(),
                    _ if video => tr("排队中", "In line").into(),
                    _ => tr("正在画", "Drawing").into(),
                };
                let hint = match video {
                    true => tr(
                        "可以去做别的，做好会提醒你。提交后不能取消。",
                        "Feel free to do something else. Submitted videos cannot be cancelled.",
                    ),
                    false => tr(
                        "可以先去做别的，做好会提醒你。",
                        "Feel free to do something else meanwhile.",
                    ),
                };
                let retry = interrupted.is_some().then(|| {
                    let key = key.clone();
                    small("retry", tr("再取一次", "Try again")).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.works.update(cx, |works, cx| works.follow(&key, cx))
                        },
                    ))
                });
                let stop = (!video).then(|| {
                    small("stop", tr("停止", "Stop")).on_click(
                        cx.listener(move |this, _, window, cx| this.stop(&key, window, cx)),
                    )
                });
                let waiting = interrupted.is_none();
                let hint = interrupted.unwrap_or_else(|| hint.into());
                tile.child(
                    centre()
                        .children(waiting.then(Spinner::new))
                        .child(label)
                        .children(progress.map(|done| {
                            Progress::new(id("progress"))
                                .value(f32::from(done))
                                .w_full()
                        }))
                        .child(div().text_color(muted).child(hint))
                        .children(retry)
                        .children(stop),
                )
            }
            WorkState::Failed(reason) => {
                let change = key.clone();
                tile.child(
                    centre()
                        .child(Icon::new(Lucide::CircleAlert).text_color(cx.theme().danger))
                        .child(
                            div()
                                .line_clamp(6)
                                .child(SharedString::from(reason.clone())),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .justify_center()
                                .gap_1()
                                .children(self.render_remedy(work, cx))
                                .child(small("change", tr("改一改", "Edit")).on_click(cx.listener(
                                    move |this, _, window, cx| this.rework(&change, window, cx),
                                )))
                                .child(small("remove", tr("移除", "Remove")).on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        this.works.update(cx, |works, cx| works.delete(&key, cx))
                                    }),
                                )),
                        ),
                )
            }
        };
        let open = (work.state == WorkState::Done).then(|| work.id.clone());
        div()
            .id(id("work"))
            .w(px(CARD))
            .flex()
            .flex_col()
            .gap_1()
            .child(tile)
            .child(
                div()
                    .text_sm()
                    .truncate()
                    .child(SharedString::from(work.title.clone())),
            )
            .child(
                div()
                    .text_xs()
                    .truncate()
                    .text_color(muted)
                    .child(SharedString::from(about)),
            )
            .when_some(open, |this, id| {
                this.cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| this.open(&id, window, cx)))
            })
            .into_any_element()
    }
}

/// 卡片里放图的地方，大小固定，图读好前后不会跳动。
fn frame(border: Hsla) -> Div {
    div()
        .relative()
        .w(px(CARD))
        .h(px(CARD * 1.25))
        .rounded_lg()
        .border_1()
        .border_color(border)
        .overflow_hidden()
}

fn grid() -> Div {
    div().flex().flex_wrap().justify_center().gap_4()
}

/// 右下角的小三角，表示这是视频。
fn play_mark() -> Div {
    div()
        .absolute()
        .right_2()
        .bottom_2()
        .size_7()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(black().opacity(0.6))
        .text_color(white())
        .child(Icon::new(Lucide::Play).small())
}

impl Render for Studio {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = if self.detail.is_some() {
            self.render_detail(cx).into_any_element()
        } else {
            let content = match self.mine {
                true => self.render_mine(cx),
                false => self.render_templates(cx),
            };
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(self.render_tabs(cx))
                .child(
                    div()
                        .id(if self.mine {
                            "studio-works"
                        } else {
                            "studio-home"
                        })
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(content.max_w(px(1180.)).mx_auto().px_4().py_4()),
                )
                .into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .drag_over::<ExternalPaths>(|style, _, _, cx| style.bg(cx.theme().accent))
            .on_drop(cx.listener(|this, files: &ExternalPaths, _, cx| {
                let sources = files.paths().iter().cloned().map(Source::File);
                this.add_sources(sources.collect(), None, cx)
            }))
            .child(content)
            .children(self.render_composer(window, cx))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read as _, Write as _},
        net::TcpListener,
        sync::mpsc,
        time::Duration,
    };

    use gpui_kit::{
        AppContext as _, Entity, TestAppContext, WindowHandle, base::Root, test::TestWindowExt as _,
    };
    use nova_core::{ImageKind, Picture, Ratio};
    use nova_providers::{ModelList, Protocol, ProviderConfig};
    use nova_store::{Store, WorkKind, WorkState};

    use super::{Role, Studio, Works, title_of};
    use crate::{
        model::{Provider, SharedModels},
        model_menu::ModelMenu,
    };

    fn png() -> Vec<u8> {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(4, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        png.into_inner()
    }

    /// 每个请求都用下一个正文回答，并把收到的请求发出来。
    fn serve(replies: Vec<Vec<u8>>) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let (mut seen, mut buffer) = (Vec::new(), [0; 65536]);
                loop {
                    let count = stream.read(&mut buffer).unwrap();
                    seen.extend_from_slice(&buffer[..count]);
                    let text = String::from_utf8_lossy(&seen);
                    let Some((head, _)) = text.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let length = head.lines().find_map(|line| {
                        let (name, value) = line.split_once(": ")?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.parse::<usize>().unwrap())
                    });
                    let start = seen.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                    if seen.len() >= start + length.unwrap_or(0) {
                        break;
                    }
                }
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    reply.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(&reply).unwrap();
                let _ = tx.send(String::from_utf8_lossy(&seen).into_owned());
            }
        });
        (url, rx)
    }

    struct Fixture {
        window: WindowHandle<Root>,
        studio: Entity<Studio>,
        works: Entity<Works>,
        store: Store,
        folder: std::path::PathBuf,
        models: SharedModels,
    }

    fn open(kind: WorkKind, url: &str, cx: &mut TestAppContext) -> Fixture {
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let store = Store::in_memory().unwrap();
        let models = SharedModels::default();
        {
            let mut models = models.borrow_mut();
            models.active = Provider::Custom;
            let config = ProviderConfig::new(Protocol::OpenAi, url, "m", "test-key").unwrap();
            models.ready.insert(Provider::Custom, config);
            let list = ModelList {
                images: vec!["gpt-image-2.6-flare".into(), "dall-e-3".into()],
                videos: vec!["grok-imagine-video-1.5".into(), "grok-imagine-video".into()],
                ..Default::default()
            };
            models.available.insert(Provider::Custom, list);
        }
        let folder = std::env::temp_dir().join(format!("nova-works-{}", uuid::Uuid::new_v4()));
        let works = cx.new(|cx| Works::new(store.clone(), folder.clone(), models.clone(), cx));
        let menu = ModelMenu {
            models: models.clone(),
            choose: std::rc::Rc::new(|_, _, _, _| {}),
            choose_drawing: std::rc::Rc::new(|_, _, _, _| {}),
            open_settings: std::rc::Rc::new(|_, _| {}),
        };
        let mut view = None;
        let window = cx.add_window(|window, cx| {
            let studio =
                cx.new(|cx| Studio::new(kind, works.clone(), menu, store.clone(), window, cx));
            view = Some(studio.clone());
            Root::new(studio, window, cx)
        });
        cx.run_until_parked();
        Fixture {
            window,
            studio: view.unwrap(),
            works,
            store,
            folder,
            models,
        }
    }

    /// 网络和存储在真实线程上执行，等到条件成立为止。
    fn wait(cx: &mut TestAppContext, mut done: impl FnMut(&mut TestAppContext) -> bool) {
        for _ in 0..2000 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("等待超时");
    }

    fn encoded(data: &[u8]) -> String {
        // 测试里的图很小，借数据地址的写法省去一个依赖。
        const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let chunks = data.chunks(3).map(|chunk| {
            let bits = chunk
                .iter()
                .fold(0u32, |bits, byte| (bits << 8) | u32::from(*byte))
                << (8 * (3 - chunk.len()));
            (0..4)
                .map(|at| match at <= chunk.len() {
                    true => LETTERS[(bits >> (18 - 6 * at) & 63) as usize] as char,
                    false => '=',
                })
                .collect::<String>()
        });
        chunks.collect()
    }

    #[gpui_kit::test]
    fn fills_a_template_and_keeps_the_picture(cx: &mut TestAppContext) {
        let reply = format!(r#"{{"data":[{{"b64_json":"{}"}}]}}"#, encoded(&png()));
        let (url, requests) = serve(vec![reply.into_bytes()]);
        let open = open(WorkKind::Image, &url, cx);
        let (window, studio, works) = (open.window, open.studio.clone(), open.works.clone());
        cx.update_window(window.into(), |_, window, cx| {
            studio.update(cx, |studio, cx| {
                studio.pick_template(&super::templates::all(WorkKind::Image)[0], window, cx);
                assert_eq!(studio.settings.ratio(studio.options()), Ratio::Sides(2, 3));
                let filling = studio.filling.as_ref().unwrap();
                let blank = filling.parts.iter().find_map(|part| match part {
                    super::Part::Blank { input, .. } => Some(input.clone()),
                    _ => None,
                });
                blank
                    .unwrap()
                    .update(cx, |input, cx| input.set_value("赛博朋克", window, cx));
                studio.change_settings(|settings| settings.count = 2, cx);
            });
            window.render_frame(cx);
            window.click("studio-send", cx);
        })
        .unwrap();
        // 要了两张只来了一张：来的留下，没来的说明原因。
        wait(cx, |cx| {
            works.read_with(cx, |works, _| {
                let mut list = works.list(WorkKind::Image);
                list.next().is_some() && !works.is_running(WorkKind::Image)
            })
        });
        let request = requests.recv().unwrap();
        assert!(request.contains("赛博朋克"), "{request}");
        assert!(request.contains("1024x1536"), "{request}");
        let (done, file) = works.read_with(cx, |works, _| {
            let list: Vec<_> = works.list(WorkKind::Image).cloned().collect();
            assert!(matches!(list[1].state, WorkState::Failed(_)));
            assert_eq!(list[0].state, WorkState::Done);
            (list[0].clone(), works.file(&list[0]).unwrap())
        });
        assert_eq!(std::fs::read(&file).unwrap(), png());

        // 下次打开还在，也能放大看，改图时带上原图。
        let again = cx.new(|cx| {
            Works::new(
                open.store.clone(),
                open.folder.clone(),
                open.models.clone(),
                cx,
            )
        });
        wait(cx, |cx| {
            again.read_with(cx, |works, _| works.get(&done.id).is_some())
        });
        again.read_with(cx, |works, _| {
            let work = works.get(&done.id).unwrap();
            assert_eq!(*work, done);
            assert!(works.thumb(work).unwrap().exists());
        });
        cx.update_window(window.into(), |_, window, cx| {
            studio.update(cx, |studio, cx| studio.open(&done.id, window, cx));
            window.render_frame(cx);
            window.click("studio-area", cx);
            studio.update(cx, |studio, cx| {
                assert!(studio.detail.as_ref().unwrap().picking);
                studio.close(window, cx);
            });
        })
        .unwrap();

        // 换成不能改图的模型：说明原因，写的话留着，离开后提醒也不留。
        {
            let model = "jimeng_high_aes_general_v21_L".to_string();
            let mut models = open.models.borrow_mut();
            let list = models.available.get_mut(&Provider::Custom).unwrap();
            list.images.push(model.clone());
            models.drawing_choice = Some((Provider::Custom, model));
        }
        cx.update_window(window.into(), |_, window, cx| {
            studio.update(cx, |studio, cx| {
                studio.open(&done.id, window, cx);
                let input = studio.input.clone();
                input.update(cx, |input, cx| input.set_value("换成晚上", window, cx));
            });
            window.render_frame(cx);
            window.click("studio-send", cx);
            studio.update(cx, |studio, cx| {
                assert!(studio.notice.is_some());
                assert_eq!(studio.prompt(cx), "换成晚上");
                studio.close(window, cx);
                assert!(studio.notice.is_none());
            });
        })
        .unwrap();
        assert!(requests.try_recv().is_err(), "没有发出去");
        works.update(cx, |works, cx| works.delete(&done.id, cx));
        wait(cx, |_| !file.exists());
        std::fs::remove_dir_all(open.folder).unwrap();
    }

    #[gpui_kit::test]
    fn tries_a_failed_picture_again(cx: &mut TestAppContext) {
        let (url, requests) = serve(vec![
            br#"{"data":[]}"#.to_vec(),
            br#"{"data":[{"url":"http://127.0.0.1:1/a.png"}]}"#.to_vec(),
        ]);
        let open = open(WorkKind::Image, &url, cx);
        let (window, studio, works) = (open.window, open.studio.clone(), open.works.clone());
        let picture = Picture {
            kind: ImageKind::Png,
            data: png().into(),
        };
        cx.update_window(window.into(), |_, window, cx| {
            studio.update(cx, |studio, cx| {
                studio.add_picture(picture.clone(), None, cx);
                studio.set_text("换成晚上".into(), window, cx);
            });
            window.render_frame(cx);
            window.click("studio-send", cx);
        })
        .unwrap();
        let idle = |cx: &mut TestAppContext| works.read_with(cx, |works, _| works.jobs_done());
        wait(cx, idle);
        let only = |works: &Works| works.list(WorkKind::Image).next().unwrap().clone();
        let work = works.read_with(cx, |works, _| only(works));
        works.read_with(cx, |works, _| {
            assert_eq!(works.remedy(&work), Some(super::Remedy::Again));
        });
        // 想改一改的话，描述和图都放回来。
        cx.update_window(window.into(), |_, window, cx| {
            studio.update(cx, |studio, cx| {
                assert!(studio.slots.is_empty());
                studio.rework(&work.id, window, cx);
                assert_eq!(studio.prompt(cx), "换成晚上");
                assert_eq!(studio.slots[0].picture, picture);
            });
            window.render_frame(cx);
            let again = format!("remedy-{}", work.id);
            window.click(gpui_kit::SharedString::from(again), cx);
        })
        .unwrap();
        // 原样再来一次。这次画好了，但图取不下来，以后只重新下载。
        wait(cx, idle);
        for _ in 0..2 {
            assert!(requests.recv().unwrap().contains("换成晚上"));
        }
        let work = works.read_with(cx, |works, _| only(works));
        assert_eq!(work.task.as_deref(), Some("http://127.0.0.1:1/a.png"));
        let again = cx.new(|cx| {
            Works::new(
                open.store.clone(),
                open.folder.clone(),
                open.models.clone(),
                cx,
            )
        });
        wait(cx, |cx| {
            again.read_with(cx, |works, _| works.get(&work.id).is_some())
        });
        again.update(cx, |works, cx| {
            assert_eq!(works.remedy(&work), Some(super::Remedy::Fetch));
            works.retry(&work.id, cx);
            assert_eq!(works.get(&work.id).unwrap().state, WorkState::Running);
        });
        wait(cx, |cx| again.read_with(cx, |works, _| works.jobs_done()));
        again.read_with(cx, |works, _| {
            assert_eq!(
                works.remedy(works.get(&work.id).unwrap()),
                Some(super::Remedy::Fetch)
            );
        });
    }

    #[gpui_kit::test]
    fn picks_up_a_video_after_a_restart(cx: &mut TestAppContext) {
        let video = b"\0\0\0\x18ftypmp42".to_vec();
        let (url, requests) = serve(vec![
            br#"{"id":"task_1","status":"queued"}"#.to_vec(),
            br#"{"id":"task_1","status":"queued"}"#.to_vec(),
            br#"{"id":"task_1","status":"completed"}"#.to_vec(),
            video.clone(),
        ]);
        let open = open(WorkKind::Video, &url, cx);
        let picture = Picture {
            kind: ImageKind::Png,
            data: png().into(),
        };
        let (studio, works) = (open.studio.clone(), open.works.clone());
        cx.update_window(open.window.into(), |_, window, cx| {
            studio.update(cx, |studio, cx| {
                studio.pick_template(&super::templates::all(WorkKind::Video)[0], window, cx);
                assert!(!studio.can_send(cx), "还没放照片");
                studio.add_picture(picture.clone(), None, cx);
                assert_eq!(studio.slots[0].role, Role::First);
                assert!(studio.can_send(cx));
            });
            window.render_frame(cx);
            window.click("studio-send", cx);
        })
        .unwrap();
        let submitted = |works: &Works| {
            let mut list = works.list(WorkKind::Video);
            list.next().is_some_and(|work| work.task.is_some())
        };
        wait(cx, |cx| works.read_with(cx, |works, _| submitted(works)));
        works.read_with(cx, |works, _| {
            assert!(!works.would_lose_work(), "提交后关掉也不会丢");
        });
        // 关掉再打开。
        cx.update_window(open.window.into(), |_, window, _| window.remove_window())
            .unwrap();
        drop((studio, works, open.studio, open.works));
        cx.run_until_parked();
        let (store, folder) = (open.store, open.folder.clone());
        let works = cx.new(|cx| Works::new(store, folder, open.models, cx));
        wait(cx, |cx| {
            works.read_with(cx, |works, _| {
                let mut list = works.list(WorkKind::Video);
                list.next()
                    .is_some_and(|work| work.state == WorkState::Done)
            })
        });
        works.read_with(cx, |works, _| {
            let work = works.list(WorkKind::Video).next().unwrap();
            assert_eq!(std::fs::read(works.file(work).unwrap()).unwrap(), video);
            assert!(works.thumb(work).is_some(), "首帧当封面");
        });
        let first = requests.recv().unwrap();
        assert!(first.contains("input_reference"));
        assert!(requests.iter().all(|request| request.starts_with("GET ")));
        std::fs::remove_dir_all(open.folder).unwrap();
    }

    #[gpui_kit::test]
    fn drops_pictures_the_new_model_cannot_use(cx: &mut TestAppContext) {
        let open = open(WorkKind::Video, "http://127.0.0.1:9/v1", cx);
        let picture = || Picture {
            kind: ImageKind::Png,
            data: png().into(),
        };
        cx.update_window(open.window.into(), |_, window, cx| {
            open.studio.update(cx, |studio, cx| {
                studio.add_picture(picture(), None, cx);
                studio.add_picture(picture(), None, cx);
                studio.add_picture(picture(), None, cx);
                assert!(studio.notice.is_some(), "首帧和尾帧之外放不下了");
                let roles: Vec<_> = studio.slots.iter().map(|slot| slot.role).collect();
                assert_eq!(roles, [Role::First, Role::Last]);
                studio.choose_model(Provider::Custom, "grok-imagine-video", window, cx);
                assert_eq!(studio.slots.len(), 1);
            });
            window.render_frame(cx);
        })
        .unwrap();
    }

    #[test]
    fn names_a_picture_by_its_description() {
        assert_eq!(title_of("  一只猫\n在窗台上"), "一只猫");
        assert_eq!(title_of(&"长".repeat(30)).chars().count(), 17);
    }
}
