use std::{
    io::Cursor,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
};

use image::{DynamicImage, ImageReader, Limits, RgbImage};

type Progress = Arc<dyn Fn(u32, u32) + Send + Sync>;

/// 报告识别的进度，也可以中途取消。
#[derive(Clone, Default)]
pub struct Control {
    progress: Option<Progress>,
    cancelled: Arc<AtomicBool>,
    alive: Option<mpsc::Sender<()>>,
    /// 已经识别的图片数量。
    done: Arc<AtomicU32>,
}

impl Control {
    /// `progress` 收到已识别和一共要识别的图片数量。
    pub fn new(progress: impl Fn(u32, u32) + Send + Sync + 'static) -> Self {
        Self {
            progress: Some(Arc::new(progress)),
            ..Self::default()
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub(crate) fn watched(self) -> (Self, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        let alive = Some(tx);
        (Self { alive, ..self }, rx)
    }

    /// 还在正常工作，没有卡住。
    pub(crate) fn beat(&self) {
        if let Some(alive) = &self.alive {
            let _ = alive.send(());
        }
    }

    /// 认出图片里的文字。`total` 是一共要识别的数量。
    pub(crate) fn recognize(&self, image: &RgbImage, total: u32) -> String {
        if self.is_cancelled() {
            return String::new();
        }
        let report = |done| {
            self.beat();
            if let Some(progress) = &self.progress {
                progress(done, total.max(done));
            }
        };
        report(self.done.load(Ordering::Relaxed));
        let text = nova_ocr::read(image).unwrap_or_default();
        report(self.done.fetch_add(1, Ordering::Relaxed) + 1);
        text
    }
}

/// 解码 PNG 或 JPEG。太大的图片缩小，太小的多半是图标，不处理。
pub(crate) fn decode(bytes: &[u8]) -> Option<RgbImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    if image.width() < 200 || image.height() < 60 {
        return None;
    }
    let image = if image.width().max(image.height()) > 2400 {
        image.thumbnail(2400, 2400)
    } else {
        image
    };
    Some(on_white(image))
}

/// 透明的地方当作白色，否则黑字会看不见。
fn on_white(image: DynamicImage) -> RgbImage {
    if !image.color().has_alpha() {
        return image.into_rgb8();
    }
    let image = image.into_rgba8();
    RgbImage::from_fn(image.width(), image.height(), |x, y| {
        let [r, g, b, a] = image.get_pixel(x, y).0;
        let blend =
            |c: u8| ((u16::from(c) * u16::from(a) + 255 * (255 - u16::from(a))) / 255) as u8;
        image::Rgb([blend(r), blend(g), blend(b)])
    })
}
