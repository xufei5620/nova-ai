//! 适配器需要的 Node.js：优先用电脑上已有的，没有合适的就下载一份放在应用自己的文件夹里。

use std::{
    env, fs, io,
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use nova_core::tr;
use sha2::{Digest as _, Sha256};

use crate::process;

pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// 自带的版本。换版本时要同时更新下面的校验值（官网的 SHASUMS256.txt）。
const VERSION: &str = "24.24.0";

/// 官网安装包的名字和 SHA-256。没有列出的系统要自己装 Node.js。
const ARCHIVE: Option<(&str, &str)> = if cfg!(all(windows, target_arch = "x86_64")) {
    Some((
        "node-v24.24.0-win-x64.zip",
        "97cde0e6f2bfc44422cdb37ea507ca06f257b8bd70852ee532d44684e46561fc",
    ))
} else if cfg!(all(windows, target_arch = "aarch64")) {
    Some((
        "node-v24.24.0-win-arm64.zip",
        "e182bd1026a6811c5ef22d8380dcc0bbb78006f752ee911f830f9b418e0da22f",
    ))
} else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some((
        "node-v24.24.0-linux-x64.tar.gz",
        "dde10a3a9dc4b3a942ecd0aef322dd9ed3ad869eebe7988cfba8101efd6ea937",
    ))
} else {
    None
};

pub(crate) struct Node {
    pub program: PathBuf,
    version: String,
}

impl Node {
    /// `root` 是应用自己存放连接组件的文件夹。返回的一定能用。
    /// `accepts` 判断版本能不能用。
    pub fn find(root: &Path, accepts: fn([u32; 3]) -> bool) -> Option<Self> {
        let own = Self::bundled(root).into_iter();
        Self::best(own.chain(Self::installed()), accepts).filter(|node| node.is_accepted(accepts))
    }

    /// 之前下载好的那一份。文件夹是校验、解压都完成之后才出现的，不用再运行一次。
    fn bundled(root: &Path) -> Option<Self> {
        let program = folder(root).join(if cfg!(windows) {
            "node.exe"
        } else {
            "bin/node"
        });
        program.is_file().then(|| Self {
            program,
            version: VERSION.into(),
        })
    }

    /// 优先用版本够新又带 npm 的，其次是版本够新的。找到最合适的就不再往后看。
    /// 别的软件自带的往往较旧或不带 npm。
    fn best(nodes: impl Iterator<Item = Self>, accepts: fn([u32; 3]) -> bool) -> Option<Self> {
        let mut best: Option<(u8, Self)> = None;
        for node in nodes {
            let rank = match (node.is_accepted(accepts), node.npm()) {
                (true, Some(_)) => return Some(node),
                (true, None) => 1,
                (false, _) => 0,
            };
            if best.as_ref().is_none_or(|(known, _)| rank > *known) {
                best = Some((rank, node));
            }
        }
        best.map(|(_, node)| node)
    }

    fn is_accepted(&self, accepts: fn([u32; 3]) -> bool) -> bool {
        parse_version(&self.version).is_some_and(accepts)
    }

    fn installed() -> impl Iterator<Item = Self> {
        find_program("node").filter_map(|candidate| {
            // 版本管理工具放在 PATH 里的可能只是转发程序，问出真正的位置。
            let output = process::run(
                Command::new(candidate)
                    .args(["-p", "process.execPath + '\\n' + process.versions.node"]),
                PROBE_TIMEOUT,
            )
            .ok()
            .filter(|output| output.status.success())?;
            let text = String::from_utf8(output.stdout).ok()?;
            let (program, version) = text.trim().split_once('\n')?;
            Some(Self {
                program: program.trim().into(),
                version: version.trim().into(),
            })
        })
    }

    /// npm 随 Node.js 安装。直接运行它的脚本，不经过 npm.cmd，省去批处理的转义问题。
    pub fn npm(&self) -> Option<PathBuf> {
        let dir = self.program.parent()?;
        ["node_modules", "../lib/node_modules"]
            .into_iter()
            .map(|modules| dir.join(modules).join("npm/bin/npm-cli.js"))
            .find(|path| path.is_file())
    }
}

/// 这个系统能不能由应用自己下载 Node.js。
pub(crate) fn can_download() -> bool {
    ARCHIVE.is_some()
}

fn folder(root: &Path) -> PathBuf {
    root.join(format!("node-{VERSION}"))
}

/// 下载、校验并解压。`progress` 收到完成的百分比。
pub(crate) fn download(root: &Path, progress: &dyn Fn(u8) -> bool) -> Result<(), String> {
    let (name, expected) =
        ARCHIVE.ok_or_else(|| tr("没有找到 Node.js", "Node.js was not found"))?;
    let failed = |error: &dyn std::fmt::Display| {
        format!(
            "{}\n{error}",
            tr(
                "运行环境没有下载成功。请检查网络后再试一次。",
                "The runtime could not be downloaded. Check your network and try again."
            )
        )
    };
    let archive = root.join(format!("{name}.partial"));
    let partial = root.join("node.partial");
    let clean = || {
        let _ = fs::remove_file(&archive);
        let _ = fs::remove_dir_all(&partial);
    };
    clean();
    let result = (|| -> Result<(), String> {
        fs::create_dir_all(&partial).map_err(|error| failed(&error))?;
        let url = format!("https://nodejs.org/dist/v{VERSION}/{name}");
        let digest = fetch(&url, &archive, progress).map_err(|error| failed(&error))?;
        if digest != expected {
            return Err(failed(&tr(
                "下载的文件不完整或被改动过",
                "The downloaded file is incomplete or was altered",
            )));
        }
        extract(&archive, &partial).map_err(|error| failed(&error))?;
        // 压缩包里只有一个文件夹。
        let inner = fs::read_dir(&partial)
            .and_then(|mut dir| dir.next().ok_or(io::ErrorKind::NotFound)?)
            .map_err(|error| failed(&error))?
            .path();
        let target = folder(root);
        let _ = fs::remove_dir_all(&target);
        process::rename(&inner, &target).map_err(|error| failed(&error))
    })();
    clean();
    result
}

/// 存到文件，返回内容的 SHA-256。
pub(crate) fn fetch(
    url: &str,
    path: &Path,
    progress: &dyn Fn(u8) -> bool,
) -> Result<String, Box<dyn std::error::Error>> {
    let client = reqwest::blocking::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(20))
        .timeout(DOWNLOAD_TIMEOUT)
        .build()?;
    let mut response = client.get(url).send()?.error_for_status()?;
    let total = response.content_length().unwrap_or(0).max(1);
    let (mut file, mut hash) = (fs::File::create(path)?, Sha256::new());
    let (mut done, mut shown) = (0u64, 0);
    let mut buffer = vec![0; 128 * 1024];
    loop {
        let count = response.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        file.write_all(&buffer[..count])?;
        hash.update(&buffer[..count]);
        done += count as u64;
        let percent = (done * 100 / total).min(100) as u8;
        if percent != shown {
            shown = percent;
            if !progress(percent) {
                return Err(io::Error::from(io::ErrorKind::Interrupted).into());
            }
        }
    }
    Ok(hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn extract(archive: &Path, target: &Path) -> io::Result<()> {
    if cfg!(windows) {
        let mut zip = zip::ZipArchive::new(io::BufReader::new(fs::File::open(archive)?))?;
        return Ok(zip.extract(target)?);
    }
    untar(archive, target)
}

pub(crate) fn untar(archive: &Path, target: &Path) -> io::Result<()> {
    let output = process::run(
        Command::new("tar")
            .arg("-xzf")
            .arg(archive)
            .arg("-C")
            .arg(target),
        Duration::from_secs(300),
    )?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(String::from_utf8_lossy(&output.stderr)))
    }
}

/// 按 PATH 的顺序找程序，再找常见的安装位置。应用启动后才装的程序不在当前 PATH 里。
pub(crate) fn find_program(name: &str) -> impl Iterator<Item = PathBuf> {
    let extensions: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd"]
    } else {
        &[""]
    };
    let path = env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = env::split_paths(&path).collect();
    let extra = [
        ("ProgramFiles", "nodejs"),
        ("APPDATA", "npm"),
        ("USERPROFILE", ".local/bin"),
        ("HOME", ".local/bin"),
    ];
    for (variable, dir) in extra {
        dirs.extend(env::var_os(variable).map(|base| PathBuf::from(base).join(dir)));
    }
    let names: Vec<_> = extensions
        .iter()
        .map(|ext| format!("{name}{ext}"))
        .collect();
    dirs.into_iter()
        .filter(|dir| dir.is_absolute())
        .flat_map(move |dir| names.clone().into_iter().map(move |name| dir.join(name)))
        .filter(|path| path.is_file())
}

pub(crate) fn parse_version(text: &str) -> Option<[u32; 3]> {
    text.split(|c: char| !c.is_ascii_digit() && c != '.')
        .find_map(|word| {
            let mut parts = word.split('.').map(str::parse);
            match (parts.next(), parts.next(), parts.next()) {
                (Some(Ok(a)), Some(Ok(b)), Some(Ok(c))) => Some([a, b, c]),
                _ => None,
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_versions_from_cli_output() {
        assert_eq!(parse_version("2.1.327 (Claude Code)"), Some([2, 1, 327]));
        assert_eq!(
            parse_version("codex-cli 0.180.0-alpha.1"),
            Some([0, 180, 0])
        );
        assert_eq!(parse_version("22.24.0"), Some([22, 24, 0]));
        assert_eq!(parse_version("未知"), None);
        assert!(ARCHIVE.is_none_or(|(name, _)| name.contains(&format!("v{VERSION}-"))));
    }

    #[test]
    fn prefers_a_supported_node_with_npm() {
        let root = env::temp_dir().join(format!("nova-node-{}", std::process::id()));
        let npm = root.join("full/node_modules/npm/bin");
        fs::create_dir_all(&npm).unwrap();
        fs::write(npm.join("npm-cli.js"), "").unwrap();
        let node = |dir: &str, version: &str| Node {
            program: root.join(dir).join("node"),
            version: version.into(),
        };
        let pick = |nodes: Vec<Node>| {
            Node::best(nodes.into_iter(), |v| v[0] >= 22).map(|node| node.version)
        };

        let all = vec![
            node("full", "18.0.0"),
            node("bare", "22.1.0"),
            node("full", "24.0.0"),
        ];
        assert_eq!(pick(all).as_deref(), Some("24.0.0"));
        let without_npm = vec![node("full", "18.0.0"), node("bare", "22.1.0")];
        assert_eq!(pick(without_npm).as_deref(), Some("22.1.0"));
        assert_eq!(pick(Vec::new()), None);
        fs::remove_dir_all(&root).unwrap();
    }

    /// 会联网下载约 50 MB，只在手动检查时运行。
    #[test]
    #[ignore]
    fn downloads_a_working_node() {
        let root = env::temp_dir().join(format!("nova-download-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        download(&root, &|_| true).unwrap();
        let node = Node::bundled(&root).unwrap();
        assert!(node.npm().is_some());
        let output = Command::new(&node.program).arg("-v").output().unwrap();
        assert_eq!(
            String::from_utf8(output.stdout).unwrap().trim(),
            format!("v{VERSION}")
        );
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_dir_all(&root).unwrap();
    }
}
