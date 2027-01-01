//! 命令行试验：检查一篇稿子的参考文献和图表编号。不用 AI，不联网。
//!
//! `cargo run -p nova-research --example check -- 论文.pdf`（也可以是 .txt）

use std::{env, error, fs, path::Path};

use nova_harness::Document;
use nova_research::{Manuscript, check};

fn main() -> Result<(), Box<dyn error::Error>> {
    let path = env::args().nth(1).ok_or("用法：check <论文.pdf 或 .txt>")?;
    let is_pdf = Path::new(&path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"));
    let manuscript = if is_pdf {
        let document = Document::read(fs::read(&path)?)?;
        let pages: Vec<&str> = document
            .pages
            .iter()
            .map(|page| page.text.as_str())
            .collect();
        Manuscript::from_pages(&pages)
    } else {
        Manuscript::from_text(&fs::read_to_string(&path)?)
    };
    print!("{}", check(&manuscript, None).to_markdown());
    Ok(())
}
