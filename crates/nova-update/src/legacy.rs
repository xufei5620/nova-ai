//! 0.1 用 Inno Setup 安装，装在另一个文件夹。换成新安装包后把它卸载，避免留下两个 Nova AI。
//! 聊天记录在 `%LOCALAPPDATA%\nova-ai`，不在安装文件夹里，卸载不会碰到。

/// 快捷方式里的路径可能是 UTF-16，也可能是单字节编码。
fn mentions(link: &[u8], text: &str) -> bool {
    let wide: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    [text.as_bytes(), &wide]
        .iter()
        .any(|needle| link.windows(needle.len()).any(|part| part == *needle))
}

#[cfg(windows)]
pub fn remove() {
    use std::{
        fs, process,
        thread::sleep,
        time::{Duration, Instant},
    };

    use windows_registry::CURRENT_USER;

    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{6C2B0B7E-3C0B-4D7B-9B0E-5E1F6A0D9A51}_is1";
    let installed = || CURRENT_USER.open(KEY);
    let Ok(uninstaller) = installed().and_then(|key| key.get_string("UninstallString")) else {
        return;
    };
    let uninstaller = std::path::PathBuf::from(uninstaller.trim_matches('"'));
    let Some(folder) = uninstaller.parent() else {
        return;
    };
    // 旧版还在运行时文件删不掉，留到下次启动。
    let app = folder.join("nova-app.exe");
    if app.exists() && fs::OpenOptions::new().write(true).open(&app).is_err() {
        return;
    }
    // 新旧快捷方式同名，旧卸载程序会把新的也删掉，先记下来再放回去。
    let old_target = format!(
        r"{}\nova-app.exe",
        folder.file_name().unwrap_or_default().to_string_lossy()
    );
    let links: Vec<_> = [
        dirs::desktop_dir(),
        dirs::data_dir().map(|dir| dir.join(r"Microsoft\Windows\Start Menu\Programs")),
    ]
    .into_iter()
    .flatten()
    .filter_map(|dir| {
        let path = dir.join("Nova AI.lnk");
        let link = fs::read(&path).ok()?;
        (!mentions(&link, &old_target)).then_some((path, link))
    })
    .collect();
    let finished = process::Command::new(&uninstaller)
        .args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"])
        .status();
    if finished.is_err() {
        return;
    }
    // 卸载由临时文件夹里的副本完成，可能比上面的进程晚一点结束。
    let start = Instant::now();
    while (installed().is_ok() || uninstaller.exists()) && start.elapsed() < Duration::from_secs(15)
    {
        sleep(Duration::from_millis(100));
    }
    for (path, link) in links {
        if !path.exists() {
            let _ = fs::write(path, link);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mentions;

    #[test]
    fn finds_paths_in_shortcuts() {
        let old = r"Nova AI\nova-app.exe";
        let wide: Vec<u8> = r"C:\用户\Programs\Nova AI\nova-app.exe"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert!(mentions(&wide, old));
        assert!(mentions(br"..\Programs\Nova AI\nova-app.exe", old));
        assert!(!mentions(br"C:\x\NovaAI\current\nova-app.exe", old));
    }
}
