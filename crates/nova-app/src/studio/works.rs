//! 图片和视频作品：提交、等结果、存文件，两个页面共用。

use std::{
    collections::{HashMap, HashSet, VecDeque},
    hash::{DefaultHasher, Hash as _, Hasher as _},
    io::Cursor,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use futures_util::StreamExt as _;
use gpui_kit::{prelude::*, *};
use nova_core::{
    Attachment, AttachmentContent, Drawing, EventStream, Film, Picture, SessionEvent, tr,
};
use nova_providers::{
    FilmEvent, FilmStream, ProviderConfig, draw_with, extend, fetch_drawn, film, follow,
};
use nova_store::{Store, Work, WorkKind, WorkState};

use crate::model::{Provider, SharedModels};

/// 缩略图最长的一边。
const THUMB: u32 = 400;

/// 一次要做的东西，除了发给模型的要求以外。
#[derive(Debug, Clone)]
pub struct Order {
    pub title: String,
    /// 用户写的描述，不含按设置加上去的话。
    pub prompt: String,
    pub detail: String,
    /// 改自哪个作品，和它最早的那个版本。
    pub from: Option<String>,
    pub root: Option<String>,
    pub provider: Provider,
    pub model: String,
}

/// 发给模型的全部要求。没做成时可以原样再来一次。
#[derive(Debug, Clone)]
pub enum Ask {
    Draw(Drawing),
    Film(Film),
}

/// 没做成的作品能怎样补救。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remedy {
    /// 图画好了，只差下载。
    Fetch,
    Again,
}

/// 视频做到哪一步了。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage {
    /// 图画好了，正在重新下载。
    Fetching,
    Queued,
    Progress(u8),
    /// 暂时取不到，可以再试。
    Interrupted(SharedString),
}

pub enum WorksEvent {
    Done(String),
}

impl EventEmitter<WorksEvent> for Works {}

struct Job {
    works: Vec<String>,
    _task: Task<()>,
}

pub struct Works {
    store: Store,
    folder: PathBuf,
    models: SharedModels,
    /// 新的在前。
    list: Vec<Work>,
    jobs: Vec<Job>,
    stages: HashMap<String, Stage>,
    /// 还没做成的作品是怎么要的。只记这次打开软件以后的。
    asks: HashMap<String, (Order, Ask)>,
    /// 有封面的视频。
    posters: HashSet<String>,
    /// 存不进数据库时的说明。
    pub notice: Option<SharedString>,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs() as i64)
}

fn thumb_name(id: &str) -> String {
    format!("{id}.thumb.png")
}

/// 缩小到列表里用的大小。
fn thumbnail(data: &[u8]) -> Option<Vec<u8>> {
    let image = image::load_from_memory(data).ok()?;
    let small = image.thumbnail(THUMB, THUMB * 2);
    let mut png = Cursor::new(Vec::new());
    small.write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some(png.into_inner())
}

/// 写好作品和缩略图，返回文件名。
fn write(
    folder: &Path,
    id: &str,
    extension: &str,
    data: &[u8],
    picture: bool,
) -> std::io::Result<String> {
    std::fs::create_dir_all(folder)?;
    let name = format!("{id}.{extension}");
    std::fs::write(folder.join(&name), data)?;
    if picture {
        // 缩不小的图直接用原图当缩略图。
        let small = thumbnail(data);
        std::fs::write(
            folder.join(thumb_name(id)),
            small.as_deref().unwrap_or(data),
        )?;
    }
    Ok(name)
}

/// 同一张图总是得到同一个编号，聊天里的图不会重复收进作品。
fn id_of(data: &[u8]) -> String {
    let mut hasher = DefaultHasher::new();
    data.hash(&mut hasher);
    format!("chat-{:016x}", hasher.finish())
}

impl Works {
    pub fn new(
        store: Store,
        folder: PathBuf,
        models: SharedModels,
        cx: &mut Context<Self>,
    ) -> Self {
        let (saved, place) = (store.works(), folder.clone());
        cx.spawn(async move |this, cx| {
            let Ok(saved) = saved.await else { return };
            let posters: HashSet<String> = cx
                .background_spawn(async move {
                    let files = std::fs::read_dir(place).into_iter().flatten().flatten();
                    files
                        .filter_map(|file| {
                            let name = file.file_name().into_string().ok()?;
                            Some(name.strip_suffix(".thumb.png")?.to_string())
                        })
                        .collect()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.posters.extend(posters);
                match saved {
                    Ok(saved) => this.restore(saved),
                    Err(error) => {
                        let title = tr("读不出以前的作品", "Cannot read past works");
                        this.notice = Some(format!("{title}: {error}").into());
                    }
                }
                this.resume(cx);
                cx.notify();
            });
        })
        .detach();
        Self {
            store,
            folder,
            models,
            list: Vec::new(),
            jobs: Vec::new(),
            stages: HashMap::new(),
            asks: HashMap::new(),
            posters: HashSet::new(),
            notice: None,
        }
    }

    fn restore(&mut self, saved: Vec<Work>) {
        for mut work in saved {
            if self.list.iter().any(|known| known.id == work.id) {
                continue;
            }
            // 上次没做完的图接不回来；视频有编号就能接着取。
            let lost = work.kind == WorkKind::Image || work.task.is_none();
            if work.state == WorkState::Running && lost {
                work.state = WorkState::Failed(
                    tr(
                        "软件关掉时还没做完",
                        "Nova AI was closed before this finished",
                    )
                    .into(),
                );
            }
            self.list.push(work);
        }
    }

    pub fn list(&self, kind: WorkKind) -> impl Iterator<Item = &Work> {
        self.list.iter().filter(move |work| work.kind == kind)
    }

    pub fn get(&self, id: &str) -> Option<&Work> {
        self.list.iter().find(|work| work.id == id)
    }

    /// 同一张图改出来的各个版本，旧的在前。
    pub fn versions(&self, root: &str) -> Vec<&Work> {
        let same = self.list.iter().rev();
        same.filter(|work| work.root == root && work.state == WorkState::Done)
            .collect()
    }

    pub fn stage(&self, id: &str) -> Option<&Stage> {
        self.stages.get(id)
    }

    pub fn is_running(&self, kind: WorkKind) -> bool {
        self.list(kind)
            .any(|work| work.state == WorkState::Running && self.in_hand(&work.id))
    }

    #[cfg(test)]
    pub fn jobs_done(&self) -> bool {
        self.jobs.is_empty()
    }

    /// 没做成的作品还能怎么办。
    pub fn remedy(&self, work: &Work) -> Option<Remedy> {
        if !matches!(work.state, WorkState::Failed(_)) {
            None
        } else if work.kind == WorkKind::Image && work.task.is_some() {
            Some(Remedy::Fetch)
        } else {
            self.asks.contains_key(&work.id).then_some(Remedy::Again)
        }
    }

    /// 没做成的作品当时是怎么要的。
    pub fn ask(&self, id: &str) -> Option<&(Order, Ask)> {
        self.asks.get(id)
    }

    fn in_hand(&self, id: &str) -> bool {
        self.jobs
            .iter()
            .any(|job| job.works.iter().any(|known| known == id))
    }

    /// 现在关掉软件会丢掉正在做的东西。已经提交的视频不算，下次能接着取。
    pub fn would_lose_work(&self) -> bool {
        self.list.iter().any(|work| {
            work.state == WorkState::Running && work.task.is_none() && self.in_hand(&work.id)
        })
    }

    pub fn file(&self, work: &Work) -> Option<PathBuf> {
        work.file.as_ref().map(|name| self.folder.join(name))
    }

    pub fn thumb(&self, work: &Work) -> Option<PathBuf> {
        self.posters
            .contains(&work.id)
            .then(|| self.folder.join(thumb_name(&work.id)))
    }

    fn save(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(work) = self.get(id) else { return };
        let saved = self.store.save_work(work);
        cx.spawn(async move |this, cx| {
            if let Ok(Err(error)) = saved.await {
                let _ = this.update(cx, |this, cx| {
                    let title = tr("作品没有保存成功", "The work was not saved");
                    this.notice = Some(format!("{title}: {error}").into());
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn change(&mut self, id: &str, change: impl FnOnce(&mut Work), cx: &mut Context<Self>) {
        // 已经删掉的不再写回去。
        if let Some(work) = self.list.iter_mut().find(|work| work.id == id) {
            change(work);
            self.save(id, cx);
        }
    }

    fn begin(&mut self, kind: WorkKind, order: &Order, cx: &mut Context<Self>) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let work = Work {
            id: id.clone(),
            kind,
            title: order.title.clone(),
            prompt: order.prompt.clone(),
            provider: order.provider.key().into(),
            model: order.model.clone(),
            detail: order.detail.clone(),
            root: order.root.clone().unwrap_or_else(|| id.clone()),
            task: None,
            file: None,
            state: WorkState::Running,
            created: now(),
        };
        self.list.insert(0, work);
        self.save(&id, cx);
        id
    }

    fn fail(&mut self, id: &str, reason: &str, cx: &mut Context<Self>) {
        self.stages.remove(id);
        let state = WorkState::Failed(reason.into());
        self.change(id, |work| work.state = state, cx);
    }

    fn finished(&mut self, id: &str, file: std::io::Result<String>, cx: &mut Context<Self>) {
        self.stages.remove(id);
        match file {
            Ok(file) => {
                self.asks.remove(id);
                self.change(
                    id,
                    |work| (work.file, work.state) = (Some(file), WorkState::Done),
                    cx,
                );
                if self.get(id).is_some() {
                    cx.emit(WorksEvent::Done(id.into()));
                }
            }
            Err(error) => {
                let title = tr("做好了，但文件没有存上", "Finished, but could not be saved");
                self.fail(id, &format!("{title}: {error}"), cx);
            }
        }
    }

    fn end_job(&mut self, id: &str) {
        self.jobs
            .retain(|job| job.works.first().is_none_or(|known| known != id));
    }

    /// 画图或改图。返回这次要画的作品编号。
    pub fn draw(&mut self, order: Order, drawing: Drawing, cx: &mut Context<Self>) -> Vec<String> {
        let Some(config) = self.config(order.provider, &order.model) else {
            return Vec::new();
        };
        let works: Vec<String> = (0..drawing.count.max(1))
            .map(|_| self.begin(WorkKind::Image, &order, cx))
            .collect();
        for id in &works {
            // 再来时只补这一张。
            let one = Drawing {
                count: 1,
                ..drawing.clone()
            };
            self.asks
                .insert(id.clone(), (order.clone(), Ask::Draw(one)));
        }
        self.collect(works.clone(), draw_with(config, drawing), cx);
        works
    }

    fn config(&self, provider: Provider, model: &str) -> Option<ProviderConfig> {
        let models = self.models.borrow();
        Some(models.ready.get(&provider)?.with_model(model))
    }

    /// 没做成的再来一次：能下载的重新下载，别的按原来的要求重做。位置不变。
    pub fn retry(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(work) = self.get(id).filter(|_| !self.in_hand(id)) else {
            return;
        };
        let Some(remedy) = self.remedy(work) else {
            return;
        };
        let link = work.task.clone();
        let provider = Provider::from_key(&work.provider);
        let model = work.model.clone();
        let Some(config) = provider.and_then(|provider| self.config(provider, &model)) else {
            let missing = tr(
                "做它的模型接口现在没有设置好，请先到设置里看看",
                "The service that made this is not set up. Check Settings first",
            );
            self.notice = Some(missing.into());
            return cx.notify();
        };
        let ask = self.asks.get(id).map(|(_, ask)| ask.clone());
        self.notice = None;
        self.stages.remove(id);
        match (remedy, link, ask) {
            (Remedy::Fetch, Some(link), _) => {
                self.change(id, |work| work.state = WorkState::Running, cx);
                self.stages.insert(id.into(), Stage::Fetching);
                self.collect(vec![id.into()], fetch_drawn(config, link), cx);
            }
            (_, _, Some(ask)) => {
                // 旧编号是没做成的那次的，不能留着。
                self.change(
                    id,
                    |work| (work.task, work.state) = (None, WorkState::Running),
                    cx,
                );
                match ask {
                    Ask::Draw(drawing) => {
                        self.collect(vec![id.into()], draw_with(config, drawing), cx)
                    }
                    Ask::Film(request) => self.watch(id.into(), film(config, request), cx),
                }
            }
            _ => {}
        }
    }

    /// 等图片一张张到，放进 `works` 里。
    fn collect(&mut self, works: Vec<String>, mut events: EventStream, cx: &mut Context<Self>) {
        // 新的在前，所以先画好的放最后一个，看起来从左到右依次出现时不跳动。
        let mut waiting: VecDeque<String> = works.iter().rev().cloned().collect();
        let (first, folder) = (works[0].clone(), self.folder.clone());
        let task = cx.spawn(async move |this, cx| {
            let mut reason: String = tr(
                "模型没有返回图片，可以换个说法再试",
                "The model returned no image. Try rewording the request",
            )
            .into();
            while let Some(event) = events.next().await {
                match event {
                    SessionEvent::Attachment(Attachment {
                        content: AttachmentContent::Image(kind, data),
                        ..
                    }) => {
                        let Some(id) = waiting.pop_front() else {
                            continue;
                        };
                        let (folder, name) = (folder.clone(), id.clone());
                        let file = cx
                            .background_spawn(async move {
                                write(&folder, &name, kind.extension(), &data, true)
                            })
                            .await;
                        let _ = this.update(cx, |this, cx| {
                            this.posters.insert(id.clone());
                            this.finished(&id, file, cx);
                        });
                    }
                    SessionEvent::Undelivered { link, reason } => {
                        let Some(id) = waiting.pop_front() else {
                            continue;
                        };
                        let _ = this.update(cx, |this, cx| {
                            this.fail(&id, &reason, cx);
                            this.change(&id, |work| work.task = Some(link), cx);
                        });
                    }
                    SessionEvent::Failed(why) | SessionEvent::ProxyFailed(why) => reason = why,
                    _ => {}
                }
            }
            let _ = this.update(cx, |this, cx| {
                for id in waiting {
                    this.fail(&id, &reason, cx);
                    // 重新下载时发现链接失效了，以后只能重画。
                    this.change(&id, |work| work.task = None, cx);
                }
                this.end_job(&first);
                cx.notify();
            });
        });
        self.jobs.push(Job { works, _task: task });
        cx.notify();
    }

    /// 做一个视频。
    pub fn film(&mut self, order: Order, request: Film, cx: &mut Context<Self>) -> Option<String> {
        let config = self.config(order.provider, &order.model)?;
        let id = self.begin(WorkKind::Video, &order, cx);
        let poster = request.first.as_ref().or(request.references.first());
        if let Some(poster) = poster.cloned() {
            self.save_poster(id.clone(), poster.data, cx);
        }
        let ask = (order, Ask::Film(request.clone()));
        self.asks.insert(id.clone(), ask);
        self.watch(id.clone(), film(config, request), cx);
        Some(id)
    }

    /// 把做好的视频往后接几秒。
    pub fn extend(&mut self, from: &str, order: Order, seconds: u32, cx: &mut Context<Self>) {
        let source = self.get(from).and_then(|work| self.file(work));
        let config = self.config(order.provider, &order.model);
        let (Some(source), Some(config)) = (source, config) else {
            return;
        };
        let id = self.begin(WorkKind::Video, &order, cx);
        if self.posters.contains(from) {
            let folder = self.folder.clone();
            let (old, new) = (folder.join(thumb_name(from)), folder.join(thumb_name(&id)));
            if std::fs::copy(old, new).is_ok() {
                self.posters.insert(id.clone());
            }
        }
        // 先占住位置，读完文件后换成真正的任务。
        let (work, prompt) = (id.clone(), order.prompt);
        let task = cx.spawn(async move |this, cx| {
            let video = cx.background_spawn(async move { std::fs::read(source) });
            let video = video.await;
            let _ = this.update(cx, |this, cx| {
                this.end_job(&work);
                match video {
                    Ok(video) => {
                        this.watch(work, extend(config, video.into(), prompt, seconds), cx)
                    }
                    Err(error) => this.fail(&work, &error.to_string(), cx),
                }
            });
        });
        self.jobs.push(Job {
            works: vec![id],
            _task: task,
        });
    }

    fn save_poster(&self, id: String, data: Arc<[u8]>, cx: &mut Context<Self>) {
        let path = self.folder.join(thumb_name(&id));
        let folder = self.folder.clone();
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_spawn(async move {
                    std::fs::create_dir_all(folder).ok()?;
                    std::fs::write(path, thumbnail(&data)?).ok()
                })
                .await;
            if saved.is_some() {
                let _ = this.update(cx, |this, cx| {
                    this.posters.insert(id);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// 接着取上次没等到的视频。接口还没设置好的先放着。
    pub fn resume(&mut self, cx: &mut Context<Self>) {
        let left: Vec<String> = self
            .list(WorkKind::Video)
            .filter(|work| work.state == WorkState::Running && !self.in_hand(&work.id))
            .map(|work| work.id.clone())
            .collect();
        for id in left {
            self.follow(&id, cx);
        }
    }

    pub fn follow(&mut self, id: &str, cx: &mut Context<Self>) {
        let config = self.get(id).and_then(|work| {
            let config = self.config(Provider::from_key(&work.provider)?, &work.model)?;
            Some((config, work.task.clone()?))
        });
        if let Some((config, task)) = config.filter(|_| !self.in_hand(id)) {
            self.stages.remove(id);
            self.watch(id.into(), follow(config, task), cx);
        }
    }

    fn watch(&mut self, id: String, mut events: FilmStream, cx: &mut Context<Self>) {
        let (work, folder) = (id.clone(), self.folder.clone());
        let task = cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                let file = match event {
                    FilmEvent::Done(video) => {
                        let (folder, id) = (folder.clone(), work.clone());
                        let write = cx.background_spawn(async move {
                            write(&folder, &id, "mp4", &video, false)
                        });
                        Some(write.await)
                    }
                    event => {
                        let _ = this.update(cx, |this, cx| this.on_film(&work, event, cx));
                        None
                    }
                };
                if let Some(file) = file {
                    let _ = this.update(cx, |this, cx| this.finished(&work, file, cx));
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.end_job(&work);
                cx.notify();
            });
        });
        self.jobs.push(Job {
            works: vec![id],
            _task: task,
        });
        cx.notify();
    }

    fn on_film(&mut self, id: &str, event: FilmEvent, cx: &mut Context<Self>) {
        let stage = match event {
            FilmEvent::Submitted(task) => {
                self.change(id, |work| work.task = Some(task), cx);
                Stage::Queued
            }
            FilmEvent::Queued => Stage::Queued,
            FilmEvent::Progress(done) => Stage::Progress(done),
            FilmEvent::Interrupted(error) => Stage::Interrupted(error.reason.into()),
            FilmEvent::Failed(error) => return self.fail(id, &error.reason, cx),
            FilmEvent::Done(_) => return,
        };
        self.stages.insert(id.into(), stage);
        cx.notify();
    }

    /// 停下一张还在画的图，同一次的其他几张也会停。已经画好的留着。
    pub fn stop(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(at) = self
            .jobs
            .iter()
            .position(|job| job.works.iter().any(|known| known == id))
        else {
            return;
        };
        for id in self.jobs.remove(at).works {
            if self
                .get(&id)
                .is_some_and(|work| work.state == WorkState::Running)
            {
                self.delete(&id, cx);
            }
        }
    }

    pub fn delete(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(at) = self.list.iter().position(|work| work.id == id) else {
            return;
        };
        let work = self.list.remove(at);
        let files = [
            self.file(&work),
            self.posters
                .remove(id)
                .then(|| self.folder.join(thumb_name(id))),
        ];
        cx.background_spawn(async move {
            for file in files.into_iter().flatten() {
                let _ = std::fs::remove_file(file);
            }
        })
        .detach();
        self.stages.remove(id);
        self.asks.remove(id);
        drop(self.store.delete_work(id));
        cx.notify();
    }

    /// 收进聊天里画好的图，返回它的编号。
    pub fn keep(
        &mut self,
        Picture { kind, data }: Picture,
        title: String,
        prompt: String,
        model: String,
        cx: &mut Context<Self>,
    ) -> Task<String> {
        let id = id_of(&data);
        if self.get(&id).is_some() {
            return Task::ready(id);
        }
        let folder = self.folder.clone();
        cx.spawn(async move |this, cx| {
            let name = id.clone();
            let file = cx
                .background_spawn(
                    async move { write(&folder, &name, kind.extension(), &data, true) },
                )
                .await;
            let _ = this.update(cx, |this, cx| {
                let Ok(file) = file else { return };
                if this.get(&id).is_some() {
                    return;
                }
                this.posters.insert(id.clone());
                this.list.insert(
                    0,
                    Work {
                        id: id.clone(),
                        kind: WorkKind::Image,
                        title,
                        prompt,
                        provider: String::new(),
                        model,
                        detail: tr("聊天里画的", "From a chat").into(),
                        root: id.clone(),
                        task: None,
                        file: Some(file),
                        state: WorkState::Done,
                        created: now(),
                    },
                );
                this.save(&id, cx);
            });
            id
        })
    }
}
