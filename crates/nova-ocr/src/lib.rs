//! 在本机认出图片里的文字，不联网。

mod layout;

use std::{error::Error, sync::OnceLock};

use image::{
    RgbImage,
    imageops::{self, FilterType},
};
use rten::Model;
use rten_imageproc::{
    BoundingRect, PointF, RetrievalMode, RotatedRect, Vec2, find_contours, min_area_rect,
};
use rten_tensor::{NdTensor, prelude::*};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

const MIN_SIDE: f32 = 736.;
/// 放得更大时，噪点也会变大，反而认不出来。
const MAX_ENLARGE: f32 = 1.5;
const MAX_SIDE: f32 = 1600.;
/// 一个像素有多大把握属于文字。
const PIXEL_THRESHOLD: f32 = 0.3;
const BOX_THRESHOLD: f32 = 0.5;
/// 模型给出的是缩小的文字区域，按这个比例放大回来。
const UNCLIP: f32 = 1.6;
const LINE_HEIGHT: u32 = 48;
/// 低于这个把握的行多半是图案。
const MIN_SCORE: f32 = 0.5;
/// 判断方向时看几行。
const SAMPLE: usize = 4;

/// 认出的一行字和它在图片里的范围。
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub text: String,
    /// 0 到 1。
    pub score: f32,
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

struct Engine {
    detect: Model,
    recognize: Model,
    /// 模型输出的编号对应的字，0 表示没有字。
    characters: Vec<String>,
}

fn engine() -> Result<&'static Engine> {
    static ENGINE: OnceLock<std::result::Result<Engine, String>> = OnceLock::new();
    let load = || -> Result<Engine> {
        let detect = Model::load_static_slice(include_bytes!("../models/det.onnx"))?;
        let recognize = Model::load_static_slice(include_bytes!("../models/rec.onnx"))?;
        let list = recognize.metadata().get("character");
        let list = list.ok_or("模型里没有字表")?.lines();
        let mut characters = vec![String::new()];
        characters.extend(list.map(Into::into));
        characters.push(" ".into());
        Ok(Engine {
            detect,
            recognize,
            characters,
        })
    };
    let engine = ENGINE.get_or_init(|| load().map_err(|error| error.to_string()));
    engine.as_ref().map_err(|error| error.clone().into())
}

/// 认出整张图片的文字，按阅读顺序排好。没有文字时返回空字符串。一页要几秒。
pub fn read(image: &RgbImage) -> Result<String> {
    let engine = engine()?;
    let areas = engine.detect(image)?;
    if areas.is_empty() {
        return Ok(String::new());
    }
    // 扫描时可能放倒了。竖排的日文也会进来，转过来认得更差，就保持原样。
    let tall = areas.iter().filter(|area| is_tall(area)).count() * 2 > areas.len();
    if tall {
        let turned = imageops::rotate90(image);
        let turned_areas = engine.detect(&turned)?;
        let score = |image, areas: &[Area]| engine.sample(image, areas, false);
        if score(&turned, &turned_areas)? > score(image, &areas)? {
            return engine.upright(&turned, turned_areas);
        }
    }
    engine.upright(image, areas)
}

fn is_tall(area: &Area) -> bool {
    area.height > area.width * 1.5
}

/// 一行字所在的矩形，可以是斜的。
struct Area {
    center: PointF,
    /// 沿文字方向的单位向量。
    along: (f32, f32),
    width: f32,
    height: f32,
}

impl Engine {
    /// 倒着的字有时也认得出来，但顺序全反了，所以先比较哪一头朝上认得更准。
    fn upright(&self, image: &RgbImage, areas: Vec<Area>) -> Result<String> {
        let lines = if self.sample(image, &areas, true)? > self.sample(image, &areas, false)? {
            let image = imageops::rotate180(image);
            self.recognize(&image, &self.detect(&image)?)?
        } else {
            self.recognize(image, &areas)?
        };
        Ok(layout::text(lines))
    }

    /// 挑几行最宽的认一下，认出的字越多、越有把握，分数越高。
    fn sample(&self, image: &RgbImage, areas: &[Area], flipped: bool) -> Result<f32> {
        let mut widest: Vec<_> = areas.iter().collect();
        widest.sort_by(|a, b| b.width.total_cmp(&a.width));
        widest.truncate(SAMPLE);
        let mut total = 0.;
        for area in &widest {
            let mut crop = crop(image, area);
            if flipped {
                crop = imageops::rotate180(&crop);
            }
            let (text, score) = &self.read_lines(&[crop])?[0];
            // 倒着的字常常只认出一两个，单看把握分不出来。
            total += score * text.chars().count() as f32;
        }
        Ok(total)
    }

    /// 每张图片是一行字，返回文字和把握。
    fn read_lines(&self, images: &[RgbImage]) -> Result<Vec<(String, f32)>> {
        let widest = images.iter().map(|image| image.width()).max();
        let input = tensor(images, widest.unwrap_or(0).max(320));
        let output: NdTensor<f32, 3> = self
            .recognize
            .run_one(input.view().into(), None)?
            .try_into()?;
        let lines = 0..images.len();
        Ok(lines.map(|line| self.decode(output.slice(line))).collect())
    }

    /// 字太大或噪点太多时，缩小一半反而找得更全。
    fn detect(&self, image: &RgbImage) -> Result<Vec<Area>> {
        let covered = |areas: &[Area]| areas.iter().map(|a| a.width * a.height).sum::<f32>();
        let (full, half) = (self.detect_at(image, 1.)?, self.detect_at(image, 0.5)?);
        let more = covered(&half) > covered(&full) * 1.3;
        Ok(if more { half } else { full })
    }

    fn detect_at(&self, image: &RgbImage, zoom: f32) -> Result<Vec<Area>> {
        let (width, height) = (image.width() as f32, image.height() as f32);
        let scale = (MIN_SIDE / width.min(height)).clamp(1., MAX_ENLARGE);
        let scale = scale.min(MAX_SIDE / width.max(height)) * zoom;
        let round = |side: f32| ((side * scale / 32.).round().max(1.) * 32.) as u32;
        let (columns, rows) = (round(width), round(height));
        let small = imageops::resize(image, columns, rows, FilterType::Triangle);
        let input = tensor(&[small], columns);
        let output: NdTensor<f32, 4> =
            self.detect.run_one(input.view().into(), None)?.try_into()?;
        let heat = output.slice((0, 0));
        // 稍微加粗，让断开的笔画连起来。
        let mask = NdTensor::from_fn([rows as usize, columns as usize], |[y, x]| {
            (y.saturating_sub(1)..=y)
                .any(|y| (x.saturating_sub(1)..=x).any(|x| heat[[y, x]] > PIXEL_THRESHOLD))
        });
        let (scale_x, scale_y) = (width / columns as f32, height / rows as f32);
        let mut areas = Vec::new();
        for contour in find_contours(mask.view(), RetrievalMode::External).iter() {
            let points: Vec<PointF> = contour.iter().map(|point| point.to_f32()).collect();
            let Some(rect) = min_area_rect(&points) else {
                continue;
            };
            if rect.width().min(rect.height()) < 3. || mean(&heat, &rect) < BOX_THRESHOLD {
                continue;
            }
            areas.push(expand(&rect, scale_x, scale_y));
        }
        Ok(areas)
    }

    fn recognize(&self, image: &RgbImage, areas: &[Area]) -> Result<Vec<Line>> {
        let mut crops: Vec<_> = areas.iter().map(|area| (area, crop(image, area))).collect();
        // 长度相近的放在一批，少算空白。
        crops.sort_by_key(|(_, crop)| crop.width());
        // 整页歪着时按转正后的位置排，否则同一行会被拆开。
        let mut angles: Vec<_> = areas.iter().filter(|area| !is_tall(area)).collect();
        angles.sort_by(|a, b| a.along.1.total_cmp(&b.along.1));
        let (cos, sin) = angles.get(angles.len() / 2).map_or((1., 0.), |a| a.along);
        let mut lines = Vec::new();
        for batch in crops.chunks(6) {
            let images: Vec<_> = batch.iter().map(|(_, crop)| crop.clone()).collect();
            let read = self.read_lines(&images)?;
            for ((area, _), (text, score)) in batch.iter().zip(read) {
                if score < MIN_SCORE || text.trim().is_empty() {
                    continue;
                }
                let (x, y) = area.along;
                let (along_x, along_y) = ((x * cos + y * sin).abs(), (y * cos - x * sin).abs());
                let (x, y) = (area.center.x, area.center.y);
                let (x, y) = (x * cos + y * sin, y * cos - x * sin);
                let half_width = (area.width * along_x + area.height * along_y) / 2.;
                let half_height = (area.width * along_y + area.height * along_x) / 2.;
                lines.push(Line {
                    text: text.trim().into(),
                    score,
                    left: x - half_width,
                    right: x + half_width,
                    top: y - half_height,
                    bottom: y + half_height,
                });
            }
        }
        Ok(lines)
    }

    /// 每个位置取最可能的字，去掉连着的重复和空白。
    fn decode(&self, steps: rten_tensor::NdTensorView<f32, 2>) -> (String, f32) {
        let (mut text, mut total, mut count) = (String::new(), 0., 0);
        let mut previous = 0;
        for step in 0..steps.size(0) {
            let row = steps.slice(step);
            let (best, score) = row
                .iter()
                .enumerate()
                .fold((0, 0f32), |best, (index, score)| {
                    if *score > best.1 {
                        (index, *score)
                    } else {
                        best
                    }
                });
            if best != 0 && best != previous {
                text.push_str(self.characters.get(best).map_or("", String::as_str));
                total += score;
                count += 1;
            }
            previous = best;
        }
        (text, total / count.max(1) as f32)
    }
}

/// 一批图片，颜色按模型要求的蓝绿红排列，右边不够宽的补零。
fn tensor(images: &[RgbImage], width: u32) -> NdTensor<f32, 4> {
    let height = images.first().map_or(0, |image| image.height());
    let shape = [images.len(), 3, height as usize, width as usize];
    let mut data = Vec::with_capacity(shape.iter().product());
    for image in images {
        for channel in [2, 1, 0] {
            for row in image.rows() {
                data.extend(row.map(|pixel| f32::from(pixel[channel]) / 127.5 - 1.));
                data.resize(data.len() + (width - image.width()) as usize, 0.);
            }
        }
    }
    NdTensor::from_data(shape, data)
}

fn mean(heat: &rten_tensor::NdTensorView<f32, 2>, rect: &RotatedRect) -> f32 {
    let bounds = rect.bounding_rect();
    let clamp = |value: f32, size: usize| (value.max(0.) as usize).min(size - 1);
    let [rows, columns] = heat.shape();
    let (mut total, mut count) = (0., 0);
    for y in clamp(bounds.top(), rows)..=clamp(bounds.bottom(), rows) {
        for x in clamp(bounds.left(), columns)..=clamp(bounds.right(), columns) {
            if rect.contains(PointF::from_yx(y as f32, x as f32)) {
                total += heat[[y, x]];
                count += 1;
            }
        }
    }
    total / count.max(1) as f32
}

/// 放大到完整的文字，并换算回原图的大小。
fn expand(rect: &RotatedRect, scale_x: f32, scale_y: f32) -> Area {
    let (width, height) = (rect.width(), rect.height());
    let grow = width * height * UNCLIP / (width + height);
    let up = rect.up_axis();
    let mut across = Vec2::from_yx(up.x, -up.y);
    let (mut width, mut height) = (width + grow, height + grow);
    // 最小矩形的两条边不分横竖。文字方向取更接近水平的那条。
    if across.x.abs() < across.y.abs() {
        across = up;
        std::mem::swap(&mut width, &mut height);
    }
    let sign = if across.x < 0. { -1. } else { 1. };
    let (x, y) = (across.x * sign * scale_x, across.y * sign * scale_y);
    let length = x.hypot(y).max(f32::EPSILON);
    Area {
        center: PointF::from_yx(rect.center().y * scale_y, rect.center().x * scale_x),
        along: (x / length, y / length),
        width: width * length,
        height: height * (scale_x * across.y).hypot(scale_y * across.x),
    }
}

/// 把一行字转正，缩放到模型要的高度。
fn crop(image: &RgbImage, area: &Area) -> RgbImage {
    let (width, height) = (area.width.round().max(1.), area.height.round().max(1.));
    let (along_x, along_y) = area.along;
    let straight = RgbImage::from_fn(width as u32, height as u32, |x, y| {
        let (x, y) = (x as f32 - width / 2. + 0.5, y as f32 - height / 2. + 0.5);
        let source_x = area.center.x + x * along_x - y * along_y;
        let source_y = area.center.y + x * along_y + y * along_x;
        let source_x = source_x.clamp(0., image.width() as f32 - 1.);
        let source_y = source_y.clamp(0., image.height() as f32 - 1.);
        imageops::interpolate_bilinear(image, source_x, source_y)
            .unwrap_or(image::Rgb([255, 255, 255]))
    });
    let straight = if is_tall(area) {
        imageops::rotate270(&straight)
    } else {
        straight
    };
    let ratio = straight.width() as f32 / straight.height() as f32;
    let width = (LINE_HEIGHT as f32 * ratio).ceil().clamp(1., 4000.) as u32;
    imageops::resize(&straight, width, LINE_HEIGHT, FilterType::Triangle)
}
