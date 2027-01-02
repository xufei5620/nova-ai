//! 提前放好 Claude 桌面端的工作区文件。
//!
//! Claude 第一次用 Cowork 时要从官网下约 1.4 GB，国内常常下不动。它自己会认
//! `vm_bundles/warm/<版本>/` 里提前下好的文件，用之前核对校验值，所以放在这里是安全的：
//! 内容不对它就不用，照旧自己下载。需要哪些文件，从装好的 Claude 里读。

use std::{fs, path::Path};

use crate::{
    Error, Machine, Options, Progress,
    detect::CLAUDE_FAMILY,
    download::{self, Request},
    files,
    install::from_bucket,
    net, source,
};

const NAMES: [&str; 3] = ["rootfs.vhdx", "vmlinuz", "initrd"];

#[derive(Debug, PartialEq, Eq)]
struct Part {
    name: &'static str,
    sha256: String,
    size: u64,
}

pub fn prepare(
    machine: &Machine,
    package: &Path,
    arm: bool,
    options: &Options,
) -> Result<(), Error> {
    let program = fs::read(package.join("app/resources/app.asar"))?;
    let cpu = if arm { "arm64" } else { "x64" };
    let Some((version, parts)) = wanted(&program, cpu) else {
        // 新版换了写法，交给 Claude 自己下载。
        return Err(Error::Unsupported);
    };
    drop(program);
    // Claude 第一次打开时在第一个位置建数据文件夹；应用包自己的位置已经有的，就一直用那里。
    let moved = machine.local.join("Claude-Data").join(CLAUDE_FAMILY);
    let data = match moved.is_dir() {
        true => moved,
        false => machine
            .local
            .join("Packages")
            .join(CLAUDE_FAMILY)
            .join("LocalCache/Roaming/Claude"),
    };
    let bundles = data.join("vm_bundles");
    if bundles.join("claudevm.bundle/rootfs.vhdx").exists() {
        return Ok(());
    }
    let folder = bundles.join("warm").join(&version);
    let client = net::client(options, true)?;
    for part in parts {
        let target = folder.join(format!("{}.zst", part.name));
        if fs::metadata(&target).is_ok_and(|file| file.len() == part.size) {
            continue;
        }
        let key = format!(
            "xingmang/offline/claude-components/vm/{version}/win32-{cpu}/{}/{}.zst",
            part.sha256, part.name
        );
        let path = machine
            .store("downloads")
            .join(format!("claude-{}", part.name));
        from_bucket(
            Request {
                client: &client,
                url: &source::bucket_url(&key),
                path: &path,
                digest: Some(&part.sha256),
                size: Some(part.size),
                may_switch: true,
            },
            options,
            &|progress| {
                if let Progress::Downloading { done, total, speed } = progress {
                    (options.progress)(Progress::Preparing { done, total, speed });
                }
            },
        )?;
        if files::hash_file::<sha2::Sha256>(&path)? != part.sha256 {
            download::remove(&path);
            return Err(Error::Untrusted("SHA-256".into()));
        }
        fs::create_dir_all(&folder)?;
        fs::rename(&path, &target)?;
        download::remove(&path);
    }
    Ok(())
}

/// 从程序里的 `versions:[{sha:"…",files:{…win32:{arm64:[…],x64:[…]}}}` 读出第一版要的文件。
fn wanted(program: &[u8], cpu: &str) -> Option<(String, Vec<Part>)> {
    let start = find(program, b"versions:[{sha:\"")? + b"versions:[{sha:\"".len();
    let rest = &program[start..];
    // 只看第一版那一段，几十 KB 足够了。
    let text = String::from_utf8_lossy(&rest[..rest.len().min(1 << 16)]);
    let (version, text) = text.split_once('"')?;
    let first = text.split_once("{sha:\"").map_or(text, |(first, _)| first);
    let (_, windows) = first.split_once("win32:{")?;
    let (_, list) = windows.split_once(&format!("{cpu}:["))?;
    // 里面还有一层增量文件的列表，按括号找到这一层的结尾。
    let mut depth = 1;
    let end = list.find(|c: char| {
        depth += i32::from(c == '[') - i32::from(c == ']');
        depth == 0
    })?;
    let list = &list[..end];
    let parts = NAMES.map(|name| {
        let (_, part) = list.split_once(&format!("{{name:\"{name}\",checksum:\""))?;
        let (sha256, part) = part.split_once("\",size:")?;
        let size = part.split([',', '}']).next()?;
        let size = match size.strip_prefix("0x") {
            Some(hex) => u64::from_str_radix(hex, 16).ok()?,
            None => size.parse().ok()?,
        };
        let hex = |text: &str| text.bytes().all(|byte| byte.is_ascii_hexdigit());
        (sha256.len() == 64 && hex(sha256)).then(|| Part {
            name,
            sha256: sha256.into(),
            size,
        })
    });
    let parts = parts.into_iter().collect::<Option<Vec<_>>>()?;
    let good = version.len() == 40 && version.bytes().all(|byte| byte.is_ascii_hexdigit());
    good.then(|| (version.into(), parts))
}

fn find(text: &[u8], wanted: &[u8]) -> Option<usize> {
    let mut from = 0;
    loop {
        let at = from + text[from..].iter().position(|byte| *byte == wanted[0])?;
        if text[at..].starts_with(wanted) {
            return Some(at);
        }
        from = at + 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_files_claude_wants() {
        let version = "9".repeat(40);
        let sum = |digit: &str| digit.repeat(64);
        let list = |digit: &str| {
            format!(
                "[{{name:\"rootfs.vhdx\",checksum:\"{}\",size:0x10,deltas:[{{fromSha:\"a\",checksum:\"{}\",size:5}}]}},\
                 {{name:\"vmlinuz\",checksum:\"{}\",size:14,rawSize:1}},{{name:\"initrd\",checksum:\"{}\",size:15}}]",
                sum(digit),
                sum("f"),
                sum("b"),
                sum("c")
            )
        };
        let program = format!(
            "junk versions:x;versions:[{{sha:\"{version}\",files:{{unix:{{x64:{}}},win32:{{arm64:{},x64:{}}}}}}},{{sha:\"old\"",
            list("0"),
            list("1"),
            list("2")
        );
        let (found, parts) = wanted(program.as_bytes(), "x64").unwrap();
        assert_eq!(found, version);
        assert_eq!(parts[0].sha256, sum("2"));
        assert_eq!([16, 14, 15], [0, 1, 2].map(|i| parts[i].size));
        let (_, parts) = wanted(program.as_bytes(), "arm64").unwrap();
        assert_eq!(parts[0].sha256, sum("1"));
        assert_eq!(wanted(b"something else", "x64"), None);
    }

    /// 用真的 Claude 安装包里的 app.asar 检查，路径放在 `NOVA_TEST_ASAR`。
    #[test]
    #[ignore]
    fn reads_the_real_program() {
        let path = std::env::var("NOVA_TEST_ASAR").unwrap();
        println!("{:#?}", wanted(&fs::read(path).unwrap(), "x64").unwrap());
    }
}
