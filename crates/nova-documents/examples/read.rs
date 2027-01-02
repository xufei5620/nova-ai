//! 看看一个文件会被读成什么：`cargo run -p nova-documents --example read -- 文件`

use nova_documents::Control;
use std::{env, fs, process::ExitCode, time::Instant};

fn main() -> ExitCode {
    let path = env::args().nth(1).expect("要读的文件");
    let started = Instant::now();
    let control = Control::new(|done, total| eprintln!("{done}/{total}"));
    match nova_documents::read(fs::read(path).expect("读取文件"), control) {
        Ok(document) => {
            println!("{}", document.text);
            let (chars, time) = (document.text.chars().count(), started.elapsed());
            eprintln!(
                "{chars} 字，{time:.1?}，{}，{} 张图",
                document.summary(),
                document.images.len()
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
