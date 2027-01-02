use image::{RgbImage, codecs::jpeg::JpegEncoder};
use nova_core::{PageImage, tr};
use pdf_oxide::{
    PdfDocument,
    rendering::{RenderOptions, render_page_fit},
};

use crate::{Control, ReadError, fill, isolated, output::Output};

/// 一页少于这么多字，多半是图片，剩下的只是页码或水印。
const MIN_CHARS: usize = 10;
/// 少于这么多字的页，再看图确认一遍。
const FEW_CHARS: usize = 60;
/// 识别时把页面画成这么大，长边的像素。
const PAGE_SIDE: u32 = 1600;
/// 最多留这么多页的样子，再多就只留文字，免得聊天记录太大。
const MAX_IMAGES: usize = 100;

/// 按页读出文字，第 1 页在最前。读不出文字的页是空字符串。
pub fn pages(bytes: Vec<u8>) -> Result<Vec<String>, ReadError> {
    isolated(Control::default(), move |_| {
        let (pdf, count) = open(bytes)?;
        Ok((0..count).map(|index| page(&pdf, index)).collect())
    })
}

pub fn read(bytes: Vec<u8>, out: &mut Output) -> Result<(), ReadError> {
    let (pdf, count) = open(bytes)?;
    let mut texts = Vec::new();
    for index in 0..count {
        if !out.has_room() {
            break;
        }
        texts.push(page(&pdf, index));
    }
    let scanned = scanned(&texts);
    let total = scanned.iter().filter(|scanned| **scanned).count() as u32;
    out.count = count as u32;
    for (index, (text, scanned)) in texts.iter().zip(scanned).enumerate() {
        let number = index + 1;
        if !out.has_room() {
            let place = tr("第 {} 页（共 {} 页）", "page {} of {}");
            out.stopped_at(&fill(place, &[&index, &count]));
            break;
        }
        out.heading(&fill(tr("[第 {} 页]", "[Page {}]"), &[&number]));
        let image = scanned.then(|| render(&pdf, index)).flatten();
        let Some(image) = image else {
            out.line(text);
            continue;
        };
        let found = out.control.recognize(&image, total);
        // 差不多时用文件自己的文字，它不会认错。
        let better = !is_readable(text) || chars(&found) > chars(text) * 3 / 2;
        if !better {
            out.line(text);
            continue;
        }
        // 没有字的可能是照片，只留下它的样子。
        if !found.is_empty() {
            out.recognized += 1;
            out.line(&found);
        }
        if out.images.len() < MAX_IMAGES
            && !is_blank(&image)
            && let Some(data) = jpeg(&image)
        {
            out.images.push(PageImage {
                page: number as u32,
                data: data.into(),
            });
        }
    }
    Ok(())
}

/// 哪些页要看图识别：读不出文字的、文字很少的（可能只是扫描软件加的水印），
/// 以及每页都一样的。
fn scanned(texts: &[String]) -> Vec<bool> {
    let same = |a: usize, b: usize| texts.get(a).is_some_and(|text| texts.get(b) == Some(text));
    (0..texts.len())
        .map(|index| {
            let repeated = same(index, index + 1) || index > 0 && same(index, index - 1);
            repeated || !is_readable(&texts[index]) || chars(&texts[index]) < FEW_CHARS
        })
        .collect()
}

fn chars(text: &str) -> usize {
    text.chars().filter(|c| c.is_alphanumeric()).count()
}

fn render(pdf: &PdfDocument, index: usize) -> Option<RgbImage> {
    let options = RenderOptions::default().as_raw();
    let page = render_page_fit(pdf, index, PAGE_SIDE, PAGE_SIDE, &options).ok()?;
    // 背景是白色，没有透明的地方。
    let pixels = page.data.as_chunks::<4>().0.iter();
    let pixels = pixels.flat_map(|[r, g, b, _]| [*r, *g, *b]).collect();
    RgbImage::from_raw(page.width, page.height, pixels)
}

fn is_blank(image: &RgbImage) -> bool {
    image.pixels().all(|pixel| pixel.0.iter().all(|c| *c > 240))
}

fn jpeg(image: &RgbImage) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    let encoder = JpegEncoder::new_with_quality(&mut data, 70);
    image.write_with_encoder(encoder).ok()?;
    Some(data)
}

fn open(bytes: Vec<u8>) -> Result<(PdfDocument, usize), ReadError> {
    let pdf = PdfDocument::from_bytes(bytes).map_err(|_| ReadError::Unreadable)?;
    // 只限制打印和复制的文件，密码是空的，可以直接读。
    if pdf.is_encrypted() && !pdf.authenticate(b"").unwrap_or(false) {
        return Err(ReadError::Encrypted);
    }
    let count = pdf.page_count().map_err(|_| ReadError::Unreadable)?;
    Ok((pdf, count))
}

fn page(pdf: &PdfDocument, index: usize) -> String {
    pdf.extract_text(index).unwrap_or_default()
}

fn is_readable(text: &str) -> bool {
    let (mut all, mut bad) = (0, 0);
    for c in text.chars().filter(|c| !c.is_whitespace()) {
        all += 1;
        let private = matches!(c, '\u{e000}'..='\u{f8ff}');
        bad += usize::from(c == char::REPLACEMENT_CHARACTER || c.is_control() || private);
    }
    all >= MIN_CHARS && bad * 20 <= all
}
