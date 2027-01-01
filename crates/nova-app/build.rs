//! 给 Windows 程序加上图标和版本信息。

fn main() {
    println!("cargo::rerun-if-changed=assets/nova.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/nova.ico")
            .set("ProductName", "Nova AI")
            .set("FileDescription", "Nova AI")
            .compile()
            .expect("无法写入程序图标");
    }
}
