//! 输入框下面的设置：有哪些可选，怎样变成发给模型的要求。

use std::rc::Rc;

use nova_core::{
    Backdrop, Drawing, Film, ImageKind, Picture, Quality, Ratio, Resolution, Scale, tr,
};
use nova_providers::{DrawingOptions, FilmOptions};
use serde::{Deserialize, Serialize};

const COUNTS: [u32; 7] = [1, 2, 3, 4, 6, 8, 10];
const FORMATS: [ImageKind; 3] = [ImageKind::Png, ImageKind::Jpeg, ImageKind::Webp];

/// 画风，以及写进描述里的说法。
fn styles() -> Vec<&'static str> {
    vec![
        tr("不指定", "Any"),
        tr("真实照片", "Photo"),
        tr("电影感", "Cinematic"),
        tr("插画", "Illustration"),
        tr("水彩", "Watercolor"),
        tr("动漫", "Anime"),
        tr("3D 卡通", "3D cartoon"),
        tr("极简线条", "Minimal line art"),
        tr("像素风", "Pixel art"),
    ]
}

fn cameras() -> Vec<&'static str> {
    vec![
        tr("不指定", "Any"),
        tr("固定不动", "Fixed"),
        tr("慢慢推近", "Slow push in"),
        tr("慢慢拉远", "Slow pull back"),
        tr("向左平移", "Pan left"),
        tr("向右平移", "Pan right"),
        tr("环绕", "Orbit"),
        tr("跟着主角走", "Follow the subject"),
        tr("从高处俯拍", "From above"),
    ]
}

fn speeds() -> Vec<&'static str> {
    vec![
        tr("自然", "Natural"),
        tr("慢动作", "Slow motion"),
        tr("快节奏", "Fast paced"),
    ]
}

/// 参考图怎么用。
pub fn uses() -> [&'static str; 3] {
    [
        tr("在这张上改", "Edit this one"),
        tr("只学它的风格", "Style only"),
        tr("用里面的人或物", "Use what's in it"),
    ]
}

/// 用户选的设置，图片和视频各存一份。数字是选项的序号，不认识的当作第一个。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub ratio: usize,
    pub scale: usize,
    pub count: u32,
    pub quality: usize,
    pub style: usize,
    pub backdrop: usize,
    pub format: usize,
    pub press: usize,
    pub resolution: usize,
    pub seconds: u32,
    pub silent: usize,
    pub camera: usize,
    pub speed: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            ratio: 0,
            scale: 0,
            count: 1,
            quality: 0,
            style: 0,
            backdrop: 0,
            format: 0,
            press: 0,
            resolution: 0,
            seconds: 8,
            silent: 0,
            camera: 0,
            speed: 0,
        }
    }
}

/// 现在能用哪些设置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Options {
    Image(DrawingOptions),
    Video {
        model: FilmOptions,
        /// 放了首帧，比例跟着图走。
        first: bool,
        /// 放了参考图，清晰度和时长的上限会低一些。
        references: bool,
    },
}

/// 点开后能选什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    Shape,
    /// 张数或时长。
    Amount,
    More,
}

type Set = Rc<dyn Fn(&mut Settings, usize)>;

/// 面板里的一组选项。
#[derive(Clone)]
pub struct Group {
    pub id: &'static str,
    pub title: &'static str,
    pub note: &'static str,
    pub options: Vec<String>,
    /// 比例，画成小图示。
    pub shapes: Vec<Ratio>,
    pub selected: usize,
    pub set: Set,
}

fn group(
    id: &'static str,
    (title, note): (&'static str, &'static str),
    options: Vec<String>,
    selected: usize,
    set: impl Fn(&mut Settings, usize) + 'static,
) -> Group {
    Group {
        id,
        title,
        note,
        selected: selected.min(options.len().saturating_sub(1)),
        options,
        shapes: Vec::new(),
        set: Rc::new(set),
    }
}

fn texts(options: impl IntoIterator<Item = &'static str>) -> Vec<String> {
    options.into_iter().map(Into::into).collect()
}

fn pick<T: Copy>(all: &[T], index: usize) -> T {
    all[if index < all.len() { index } else { 0 }]
}

/// 不超过 `value` 的最后一个。
fn nearest(all: &[u32], value: u32) -> usize {
    all.iter().rposition(|known| *known <= value).unwrap_or(0)
}

impl Settings {
    fn ratios(options: Options) -> Vec<Ratio> {
        match options {
            Options::Image(model) => model.ratios.into(),
            Options::Video { first: true, .. } => Vec::new(),
            Options::Video { model, .. } => model.ratios.into(),
        }
    }

    /// 实际会用的比例。模型不支持的当作自动。
    pub fn ratio(&self, options: Options) -> Ratio {
        let ratio = pick(&Ratio::ALL, self.ratio);
        if Self::ratios(options).contains(&ratio) {
            ratio
        } else {
            Ratio::Auto
        }
    }

    pub fn set_ratio(&mut self, ratio: Ratio) {
        let at = Ratio::ALL.iter().position(|known| *known == ratio);
        self.ratio = at.unwrap_or(0);
    }

    /// GPT 的尺寸是按比例算出的像素，没选比例就没有尺寸可选。
    fn can_scale(model: DrawingOptions, ratio: Ratio) -> bool {
        model.scales && (!model.exact || ratio != Ratio::Auto)
    }

    fn scale(&self, options: Options) -> Scale {
        match options {
            Options::Image(model) if model.scales => pick(&Scale::ALL, self.scale),
            _ => Scale::default(),
        }
    }

    fn counts(options: Options) -> Vec<u32> {
        let max = match options {
            Options::Image(model) => model.count,
            Options::Video { .. } => 1,
        };
        COUNTS.into_iter().filter(|count| *count <= max).collect()
    }

    pub fn count(&self, options: Options) -> u32 {
        let counts = Self::counts(options);
        counts[nearest(&counts, self.count)]
    }

    fn all_seconds(options: Options) -> Vec<u32> {
        match options {
            Options::Video {
                model, references, ..
            } => model.seconds(references),
            Options::Image(_) => vec![1],
        }
    }

    pub fn seconds(&self, options: Options) -> u32 {
        let all = Self::all_seconds(options);
        all[nearest(&all, self.seconds)]
    }

    fn resolutions(options: Options) -> Vec<Resolution> {
        match options {
            Options::Video {
                model, references, ..
            } => model.resolutions(references),
            Options::Image(_) => vec![Resolution::default()],
        }
    }

    fn resolution(&self, options: Options) -> Resolution {
        let all = Self::resolutions(options);
        all[self.resolution.min(all.len() - 1)]
    }

    fn format(&self, options: Options) -> ImageKind {
        match options {
            Options::Image(model) if model.format => pick(&FORMATS, self.format),
            _ => ImageKind::Png,
        }
    }

    fn backdrop(&self, options: Options) -> Backdrop {
        let backdrop = match options {
            Options::Image(model) if model.backdrop => pick(&Backdrop::ALL, self.backdrop),
            _ => Backdrop::default(),
        };
        // JPEG 不能透明。
        if backdrop == Backdrop::Transparent && self.format(options) == ImageKind::Jpeg {
            return Backdrop::default();
        }
        backdrop
    }

    /// 输入框下面按钮上的字。
    pub fn shape_label(&self, options: Options) -> String {
        let ratio = match self.ratio(options) {
            Ratio::Auto => tr("自动比例", "Auto ratio").to_string(),
            ratio => ratio.label(),
        };
        match options {
            Options::Image(model) if !Self::can_scale(model, self.ratio(options)) => ratio,
            Options::Image(_) => format!("{ratio} · {}", self.scale(options).label()),
            Options::Video { first, .. } => {
                let ratio = match first {
                    true => tr("跟首帧", "As first frame").into(),
                    false => ratio,
                };
                format!("{ratio} · {}", self.resolution(options).label())
            }
        }
    }

    pub fn amount_label(&self, options: Options) -> String {
        match options {
            Options::Image(_) => images_label(self.count(options)),
            Options::Video { .. } => seconds_label(self.seconds(options)),
        }
    }

    /// “更多设置”里改过几项。
    pub fn changed(&self, options: Options) -> usize {
        let groups = self.groups(Panel::More, options);
        groups.iter().filter(|group| group.selected > 0).count()
    }

    pub fn groups(&self, panel: Panel, options: Options) -> Vec<Group> {
        let in_prompt = tr("会写进描述里", "Added to your description");
        match (panel, options) {
            (Panel::Shape, _) => {
                let ratios = Self::ratios(options);
                let mut groups = Vec::new();
                if ratios.len() > 1 {
                    let now = self.ratio(options);
                    let at = ratios.iter().position(|ratio| *ratio == now);
                    let choices = ratios.clone();
                    let mut shape = group(
                        "ratio",
                        (tr("比例", "Ratio"), ""),
                        ratios.iter().map(|ratio| ratio.label()).collect(),
                        at.unwrap_or(0),
                        move |settings, index| settings.set_ratio(choices[index]),
                    );
                    shape.shapes = ratios;
                    groups.push(shape);
                }
                match options {
                    Options::Image(model) => {
                        if Self::can_scale(model, self.ratio(options)) {
                            groups.push(group(
                                "scale",
                                (
                                    tr("尺寸", "Size"),
                                    tr("越大越清楚，也越慢", "Larger is sharper and slower"),
                                ),
                                texts(Scale::ALL.map(Scale::label)),
                                self.scale,
                                |settings, index| settings.scale = index,
                            ));
                        }
                    }
                    Options::Video { references, .. } => {
                        let all = Self::resolutions(options);
                        let note = match (references, &all[..]) {
                            (true, _) => tr(
                                "用了参考图，最高 720p",
                                "At most 720p with reference pictures",
                            ),
                            (_, [_]) => tr("这个模型只有这一种", "The only one for this model"),
                            (_, [.., Resolution::P720]) => {
                                tr("这个模型最高 720p", "This model goes up to 720p")
                            }
                            _ => "",
                        };
                        groups.push(group(
                            "resolution",
                            (tr("清晰度", "Resolution"), note),
                            texts(all.iter().map(|resolution| resolution.label())),
                            self.resolution,
                            |settings, index| settings.resolution = index,
                        ));
                    }
                }
                groups
            }
            (Panel::Amount, Options::Image(_)) => {
                let counts = Self::counts(options);
                let note = match counts.len() {
                    1 => tr("这个模型一次只能画一张", "This model makes one at a time"),
                    _ => "",
                };
                vec![group(
                    "count",
                    (tr("一次画几张", "How many pictures"), note),
                    counts.iter().map(|count| images_label(*count)).collect(),
                    nearest(&counts, self.count),
                    move |settings, index| settings.count = counts[index],
                )]
            }
            (Panel::Amount, Options::Video { .. }) => {
                let all = Self::all_seconds(options);
                vec![group(
                    "seconds",
                    (tr("时长", "Length"), ""),
                    all.iter().map(|seconds| seconds_label(*seconds)).collect(),
                    nearest(&all, self.seconds),
                    move |settings, index| settings.seconds = all[index],
                )]
            }
            (Panel::More, Options::Image(model)) => {
                let mut groups = Vec::new();
                if model.quality {
                    groups.push(group(
                        "quality",
                        (
                            tr("质量", "Quality"),
                            tr("越高越细，也越慢", "Higher is finer and slower"),
                        ),
                        texts(Quality::ALL.map(Quality::label)),
                        self.quality,
                        |settings, index| settings.quality = index,
                    ));
                }
                groups.push(group(
                    "style",
                    (tr("风格", "Style"), in_prompt),
                    texts(styles()),
                    self.style,
                    |settings, index| settings.style = index,
                ));
                let format = self.format(options);
                if model.backdrop {
                    let jpeg = format == ImageKind::Jpeg;
                    let all = &Backdrop::ALL[..if jpeg { 2 } else { 3 }];
                    let now = self.backdrop(options);
                    groups.push(group(
                        "backdrop",
                        (
                            tr("背景", "Background"),
                            match jpeg {
                                true => tr("JPEG 不能透明", "JPEG cannot be transparent"),
                                false => "",
                            },
                        ),
                        texts(all.iter().map(|backdrop| backdrop.label())),
                        all.iter().position(|known| *known == now).unwrap_or(0),
                        |settings, index| settings.backdrop = index,
                    ));
                }
                if model.format {
                    groups.push(group(
                        "format",
                        (tr("文件格式", "File format"), ""),
                        texts(["PNG", "JPEG", "WebP"]),
                        self.format,
                        |settings, index| settings.format = index,
                    ));
                    if format != ImageKind::Png {
                        groups.push(group(
                            "press",
                            (tr("文件大小", "File size"), ""),
                            texts([
                                tr("原样", "Full"),
                                tr("小一点", "Smaller"),
                                tr("最小", "Smallest"),
                            ]),
                            self.press,
                            |settings, index| settings.press = index,
                        ));
                    }
                }
                groups
            }
            (Panel::More, Options::Video { model, .. }) => {
                let mut groups = Vec::new();
                if model.sound {
                    groups.push(group(
                        "sound",
                        (tr("声音", "Sound"), ""),
                        texts([tr("有声音", "With sound"), tr("不要声音", "Silent")]),
                        self.silent,
                        |settings, index| settings.silent = index,
                    ));
                }
                groups.push(group(
                    "camera",
                    (tr("镜头", "Camera"), in_prompt),
                    texts(cameras()),
                    self.camera,
                    |settings, index| settings.camera = index,
                ));
                groups.push(group(
                    "speed",
                    (tr("动作快慢", "Pace"), in_prompt),
                    texts(speeds()),
                    self.speed,
                    |settings, index| settings.speed = index,
                ));
                groups
            }
        }
    }

    /// 面板最下面的一句说明。
    pub fn foot(&self, panel: Panel, options: Options) -> Option<String> {
        match (panel, options) {
            (Panel::Shape, Options::Image(model)) => {
                let ratio = self.ratio(options);
                if model.ratios.len() == 1 {
                    return Some(
                        tr(
                            "这个模型自己决定比例，可以在描述里写明，例如“竖图”",
                            "This model picks the ratio itself. You can ask for one in your description, such as “portrait”",
                        )
                        .into(),
                    );
                }
                let scale = self.scale(options);
                match scale.pixels(ratio).filter(|_| model.exact) {
                    Some((width, height)) => Some(format!(
                        "{} {width} × {height}",
                        tr("输出像素", "Output pixels")
                    )),
                    None if model.scales && model.exact => Some(
                        tr(
                            "自动由模型决定。选好比例后可以再选尺寸，最大 4K",
                            "Auto lets the model decide. Pick a ratio to choose a size up to 4K",
                        )
                        .into(),
                    ),
                    None => None,
                }
            }
            (Panel::Shape, Options::Video { first: true, .. }) => Some(
                tr(
                    "放了首帧，比例跟着首帧图走",
                    "The ratio follows the first frame",
                )
                .into(),
            ),
            (Panel::More, Options::Image(model)) if !model.format => Some(
                tr(
                    "这个模型不能选质量和文件格式",
                    "This model has no quality or file format settings",
                )
                .into(),
            ),
            _ => None,
        }
    }

    /// 存在作品上、给人看的说明。
    pub fn summary(&self, options: Options) -> String {
        match options {
            Options::Image(_) => self.shape_label(options),
            Options::Video { .. } => format!(
                "{} · {}",
                seconds_label(self.seconds(options)),
                self.shape_label(options)
            ),
        }
    }

    pub fn drawing(
        &self,
        prompt: &str,
        pictures: Vec<Picture>,
        uses: &[usize],
        options: Options,
    ) -> Drawing {
        let mut lines = vec![prompt.to_string()];
        for (index, used) in uses.iter().enumerate() {
            let number = index + 1;
            let line = match used {
                1 => tr(
                    "第 {n} 张图只参考它的画风，不要照搬内容。",
                    "Only borrow the style of picture {n}, not its content.",
                ),
                2 => tr(
                    "使用第 {n} 张图里的人或物，保持样子不变。",
                    "Use the person or object from picture {n} and keep its look.",
                ),
                _ => continue,
            };
            lines.push(line.replace("{n}", &number.to_string()));
        }
        if self.style > 0 {
            let style = pick(&styles(), self.style);
            lines.push(format!("{}{style}", tr("画风：", "Style: ")));
        }
        let mut drawing = Drawing::new(lines.join("\n"));
        drawing.ratio = self.ratio(options);
        drawing.scale = self.scale(options);
        drawing.count = self.count(options);
        if let Options::Image(model) = options {
            if model.quality {
                drawing.quality = pick(&Quality::ALL, self.quality);
            }
            if model.format {
                let format = self.format(options);
                drawing.format = Some(format);
                let small = [None, Some(70), Some(40)];
                drawing.compression = pick(&small, self.press).filter(|_| format != ImageKind::Png);
            }
        }
        drawing.backdrop = self.backdrop(options);
        drawing.pictures = pictures;
        drawing
    }

    pub fn film(&self, prompt: &str, options: Options) -> Film {
        let mut lines = vec![prompt.to_string()];
        if self.camera > 0 {
            let camera = pick(&cameras(), self.camera);
            lines.push(format!("{}{camera}", tr("镜头：", "Camera: ")));
        }
        if self.speed > 0 {
            let speed = pick(&speeds(), self.speed);
            lines.push(format!("{}{speed}", tr("动作：", "Pace: ")));
        }
        let mut film = Film::new(lines.join("\n"));
        film.ratio = self.ratio(options);
        film.resolution = self.resolution(options);
        film.seconds = self.seconds(options);
        film.sound = self.silent == 0;
        film
    }
}

fn images_label(count: u32) -> String {
    match count {
        1 => tr("1 张", "1 picture").into(),
        _ => format!("{count} {}", tr("张", "pictures")),
    }
}

pub fn seconds_label(seconds: u32) -> String {
    format!("{seconds} {}", tr("秒", "s"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(model: &str) -> Options {
        Options::Image(DrawingOptions::of(model))
    }

    #[test]
    fn hides_what_the_model_cannot_do() {
        let settings = Settings {
            quality: 3,
            format: 1,
            press: 1,
            backdrop: 2,
            count: 10,
            ..Default::default()
        };
        let ids = |options| -> Vec<_> {
            let groups = settings.groups(Panel::More, options);
            groups.iter().map(|group| group.id).collect()
        };
        let (full, plain) = (image("gpt-image-2.6-flare"), image("gpt-image-2.6"));
        assert_eq!(
            ids(full),
            ["quality", "style", "backdrop", "format", "press"]
        );
        assert_eq!(ids(plain), ["style", "backdrop"]);
        // JPEG 不能透明，所以透明不算数。
        let drawing = settings.drawing("猫", Vec::new(), &[], full);
        assert_eq!(drawing.backdrop, Backdrop::Auto);
        assert_eq!(
            (drawing.format, drawing.compression),
            (Some(ImageKind::Jpeg), Some(70))
        );
        let drawing = settings.drawing("猫", Vec::new(), &[], plain);
        assert_eq!(drawing.backdrop, Backdrop::Transparent);
        assert_eq!((drawing.format, drawing.quality), (None, Quality::Auto));
        assert_eq!(settings.count(image("dall-e-3")), 1);
    }

    #[test]
    fn a_choice_applies_only_to_its_own_list() {
        let mut settings = Settings::default();
        // 这个模型的比例少，序号和全部比例的不同。
        let options = image("gpt-image-1");
        let groups = settings.groups(Panel::Shape, options);
        let wide = groups[0].options.iter().position(|ratio| ratio == "3:2");
        (groups[0].set)(&mut settings, wide.unwrap());
        assert_eq!(settings.ratio(options), Ratio::Sides(3, 2));
        settings.set_ratio(Ratio::Sides(21, 9));
        assert_eq!(settings.ratio(options), Ratio::Auto);
    }

    #[test]
    fn video_limits_follow_the_pictures() {
        let settings = Settings {
            resolution: 2,
            seconds: 15,
            ratio: 1,
            ..Default::default()
        };
        let options = |model, first, references| Options::Video {
            model: FilmOptions::of(model),
            first,
            references,
        };
        let free = options("grok-imagine-video-1.5", false, false);
        let film = settings.film("猫", free);
        assert_eq!(film.resolution, Resolution::P1080);
        assert_eq!((film.seconds, film.ratio), (15, Ratio::Sides(1, 1)));
        let film = settings.film("猫", options("grok-imagine-video", false, true));
        assert_eq!((film.resolution, film.seconds), (Resolution::P720, 10));
        let first = options("grok-imagine-video-1.5", true, false);
        assert_eq!(settings.film("猫", first).ratio, Ratio::Auto);
        assert_eq!(settings.groups(Panel::Shape, first).len(), 1);
    }

    #[test]
    fn says_how_to_use_each_picture() {
        let options = image("gpt-image-2.6-flare");
        let settings = Settings {
            style: 4,
            ..Default::default()
        };
        let drawing = settings.drawing("猫", Vec::new(), &[0, 1], options);
        assert_eq!(drawing.prompt.lines().count(), 3);
        assert!(drawing.prompt.contains('2'));
    }
}
