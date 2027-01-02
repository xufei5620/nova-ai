//! 看看一张图片会认出什么：`cargo run -p nova-ocr --example read -- 图片`

fn main() {
    let path = std::env::args().nth(1).expect("要读的图片");
    let image = image::open(path).expect("打开图片").into_rgb8();
    for _ in 0..2 {
        let started = std::time::Instant::now();
        let text = nova_ocr::read(&image).expect("识别");
        eprintln!("{:.1?}", started.elapsed());
        println!("{text}");
    }
}
