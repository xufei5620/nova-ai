//! 只在 Windows 上有的部分：应用包、数字签名、进程。

use std::{
    os::windows::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use windows::{
    Foundation::Uri,
    Management::Deployment::{DeploymentOptions, PackageManager},
    Win32::{
        Foundation::{
            CloseHandle, ERROR_FILE_NOT_FOUND, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM,
        },
        Security::{
            Cryptography::{CERT_NAME_ATTR_TYPE, CertGetNameStringW, szOID_ORGANIZATION_NAME},
            WinTrust::{
                WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0,
                WINTRUST_FILE_INFO, WTD_CHOICE_FILE, WTD_REVOKE_WHOLECHAIN, WTD_STATEACTION_CLOSE,
                WTD_STATEACTION_VERIFY, WTD_UI_NONE, WTHelperGetProvSignerFromChain,
                WTHelperProvDataFromStateData, WinVerifyTrust,
            },
        },
        System::{
            Com::{
                CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize,
            },
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Threading::{
                GetExitCodeProcess, INFINITE, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
                PROCESS_SYNCHRONIZE, WaitForSingleObject,
            },
        },
        UI::{
            Shell::{
                AO_NONE, ApplicationActivationManager, IApplicationActivationManager,
                SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
            },
            WindowsAndMessaging::{
                HWND_BROADCAST, SMTO_ABORTIFHUNG, SW_HIDE, SendMessageTimeoutW, WM_SETTINGCHANGE,
            },
        },
    },
    core::{HRESULT, HSTRING, PCWSTR, w},
};

use nova_core::tr;
use windows_registry::{CURRENT_USER, LOCAL_MACHINE};

use crate::Error;

pub struct Package {
    pub path: PathBuf,
    pub version: [u16; 4],
    pub healthy: bool,
}

pub fn find_package(family: &str) -> Option<Package> {
    let found = || -> windows::core::Result<Option<Package>> {
        let packages = PackageManager::new()?
            .FindPackagesByUserSecurityIdPackageFamilyName(&HSTRING::new(), &family.into())?;
        let Some(package) = packages.into_iter().next() else {
            return Ok(None);
        };
        let version = package.Id()?.Version()?;
        Ok(Some(Package {
            path: package
                .InstalledPath()
                .map(|path| path.to_os_string().into())
                .unwrap_or_default(),
            version: [
                version.Major,
                version.Minor,
                version.Build,
                version.Revision,
            ],
            healthy: package.Status()?.VerifyIsOK()?,
        }))
    };
    found().ok().flatten()
}

/// 安装应用包。Windows 会核对包的签名，不需要微软商店。
pub fn add_package(path: &Path, family: &str, name: &str, admin: bool) -> Result<(), Error> {
    if admin {
        return add_package_as_admin(path, family, name);
    }
    let add = || -> windows::core::Result<Result<(), (HRESULT, String)>> {
        let uri = Uri::CreateUri(&HSTRING::from(path))?;
        let operation = PackageManager::new()?.AddPackageAsync(
            &uri,
            None::<&windows_collections::IIterable<Uri>>,
            DeploymentOptions::None,
        )?;
        match operation.join() {
            Ok(result) => match result.ExtendedErrorCode()? {
                code if code.is_err() => Ok(Err((code, result.ErrorText()?.to_string()))),
                _ => Ok(Ok(())),
            },
            Err(error) => Ok(Err((error.code(), error.message()))),
        }
    };
    match add() {
        Ok(Ok(())) => Ok(()),
        Ok(Err((code, text))) => Err(explain(code, &text, name)),
        Err(error) => Err(explain(error.code(), &error.message(), name)),
    }
}

fn explain(code: HRESULT, text: &str, name: &str) -> Error {
    let reason = match code.0 as u32 {
        0x8007_3D28 | 0x8007_0005 => return Error::NeedsAdmin,
        0x8007_3D02 => return Error::Running(vec![name.into()]),
        0x800B_0100..=0x800B_0114 | 0x8009_6010 => {
            return Error::Untrusted(format!("0x{:08X}", code.0));
        }
        0x8007_3CFD => tr(
            "Windows 版本太旧，请先更新系统",
            "This version of Windows is too old. Update Windows first",
        ),
        0x8007_3CF3 => tr(
            "缺少它依赖的 Windows 组件",
            "A Windows component it depends on is missing",
        ),
        0x8007_0070 | 0x8007_3CF4 => tr("磁盘空间不够", "Not enough disk space"),
        0x8007_3CFF | 0x8007_0420 | 0x8007_0422 | 0x8007_06BA => tr(
            "这台电脑的 Windows 应用安装功能被关闭或坏了，可以改用命令行版",
            "App installation is turned off or broken on this computer. Use the command line version instead",
        ),
        _ => tr("Windows 没能装上", "Windows could not install it"),
    };
    Error::Install(format!("{reason} (0x{:08X}) {text}", code.0).trim().into())
}

/// 弹出 Windows 的管理员确认框，用系统自带的命令安装。
fn add_package_as_admin(path: &Path, family: &str, name: &str) -> Result<(), Error> {
    // 单引号里只有单引号本身需要写两遍。
    let quoted = path.display().to_string().replace('\'', "''");
    let arguments = HSTRING::from(format!(
        "-NoProfile -NonInteractive -WindowStyle Hidden -Command \"try {{ Add-AppxPackage -Path '{quoted}' -ErrorAction Stop }} catch {{ exit 1 }}\""
    ));
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let program = HSTRING::from(format!(
        r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe"
    ));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(program.as_ptr()),
        lpParameters: PCWSTR(arguments.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        // 用户在确认框里点了“否”。
        ShellExecuteExW(&mut info).map_err(|_| Error::Cancelled)?;
        let process = Handle(info.hProcess);
        WaitForSingleObject(process.0, INFINITE);
        let mut code = 0;
        GetExitCodeProcess(process.0, &mut code)
            .map_err(|error| explain(error.code(), &error.message(), name))?;
        match code {
            0 if find_package(family).is_some() => Ok(()),
            // 用的是别人的管理员账号，装到了那个账号里。文件已经在电脑上，给自己登记一下就行。
            0 => register(family, name),
            _ => Err(Error::Install(
                tr("Windows 没能装上", "Windows could not install it").into(),
            )),
        }
    }
}

fn register(family: &str, name: &str) -> Result<(), Error> {
    let register = || {
        PackageManager::new()?
            .RegisterPackageByFamilyNameAndOptionalPackagesAsync(
                &family.into(),
                None::<&windows_collections::IIterable<HSTRING>>,
                DeploymentOptions::None,
                None::<&windows::Management::Deployment::PackageVolume>,
                None::<&windows_collections::IIterable<HSTRING>>,
            )?
            .join()
    };
    match register() {
        Ok(_) => Ok(()),
        Err(error) => Err(explain(error.code(), &error.message(), name)),
    }
}

/// 卸载列表里的一条登记。
pub struct UninstallEntry {
    pub version: Option<String>,
    folder: Option<String>,
    icon: Option<String>,
}

impl UninstallEntry {
    /// 程序可能在哪里。
    pub fn programs(&self, name: &str) -> Vec<PathBuf> {
        let folder = self.folder.iter().filter(|folder| !folder.is_empty());
        let folder = folder.map(|folder| Path::new(folder.trim_matches('"')).join(name));
        // 后面常常跟着图标编号，比如 `a.exe,0`。
        let icon = self.icon.iter().filter_map(|icon| {
            let path = icon
                .rsplit_once(',')
                .map_or(icon.as_str(), |(path, _)| path);
            let path = path.trim_matches('"');
            path.to_lowercase()
                .ends_with(&name.to_lowercase())
                .then(|| path.into())
        });
        folder.chain(icon).collect()
    }
}

pub fn uninstall_entry(id: &str) -> Option<UninstallEntry> {
    const LIST: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
    const LIST_32: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";
    let places = [
        (CURRENT_USER, LIST),
        (LOCAL_MACHINE, LIST),
        (LOCAL_MACHINE, LIST_32),
    ];
    // 有的安装程序会给编号加上花括号。
    let names = [id.to_string(), format!("{{{id}}}")];
    places.iter().find_map(|(root, list)| {
        names.iter().find_map(|name| {
            let key = root.open(format!(r"{list}\{name}")).ok()?;
            let text = |name| key.get_string(name).ok();
            Some(UninstallEntry {
                version: text("DisplayVersion"),
                folder: text("InstallLocation"),
                icon: text("DisplayIcon"),
            })
        })
    })
}

/// 加到当前用户的 PATH 最前面，新开的终端就能直接用。已经有了就不动。
pub fn add_to_path(folder: &Path) -> std::io::Result<()> {
    let folder = folder.to_string_lossy().replace('/', "\\");
    let key = CURRENT_USER.create("Environment")?;
    let old = match key.get_string("Path") {
        Ok(old) => old,
        Err(error) if error.code() == HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0) => String::new(),
        // 读不出来时不能写，否则会丢掉用户原来的。
        Err(error) => return Err(error.into()),
    };
    let same = |part: &str| {
        part.trim_matches('"')
            .trim_end_matches('\\')
            .eq_ignore_ascii_case(folder.trim_end_matches('\\'))
    };
    if old.split(';').any(same) {
        return Ok(());
    }
    let new = match old.is_empty() {
        true => folder,
        false => format!("{folder};{old}"),
    };
    key.set_expand_string("Path", new)?;
    unsafe {
        // 告诉桌面环境变量变了，否则要重新登录才生效。
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(w!("Environment").as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            2000,
            None,
        );
    }
    Ok(())
}

/// 让 `link` 指向 `target` 文件夹，不需要管理员。原来的链接会换掉，真的文件夹不动。
pub fn junction(link: &Path, target: &Path) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt as _;
    if std::fs::symlink_metadata(link).is_ok() {
        // 只删得掉链接和空文件夹，里面有东西时报错。
        std::fs::remove_dir(link)?;
    }
    if let Some(parent) = link.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = |path: &Path| path.to_string_lossy().replace('/', "\\");
    let mut command = std::process::Command::new("cmd");
    command.raw_arg(format!(
        "/d /c mklink /J \"{}\" \"{}\"",
        text(link),
        text(target)
    ));
    let output = crate::process::run(&mut command, Duration::from_secs(20))?;
    match output.status.success() {
        true => Ok(()),
        false => Err(std::io::Error::other(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        )),
    }
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// 打开应用包里的程序，返回进程号。
pub fn activate(app: &str) -> Result<u32, Error> {
    let app = HSTRING::from(app);
    // 这个接口要求线程自己先初始化 COM，不去动调用者的线程。
    let result = thread::spawn(move || unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let pid = (|| {
            let manager: IApplicationActivationManager =
                CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)?;
            manager.ActivateApplication(&app, PCWSTR::null(), AO_NONE)
        })();
        CoUninitialize();
        pid
    })
    .join();
    match result {
        Ok(Ok(pid)) => Ok(pid),
        Ok(Err(error)) if matches!(error.code().0 as u32, 0x8027_0254 | 0x8007_0490) => {
            Err(Error::NotInstalled)
        }
        Ok(Err(error)) => Err(Error::Install(format!(
            "{} (0x{:08X}) {}",
            tr("没能打开", "Could not open it"),
            error.code().0,
            error.message()
        ))),
        Err(_) => Err(Error::Unsupported),
    }
}

pub fn exit_code(pid: u32, wait: Duration) -> Option<u32> {
    unsafe {
        let access = PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION;
        let process = Handle(OpenProcess(access, false, pid).ok()?);
        if WaitForSingleObject(process.0, wait.as_millis() as u32) != WAIT_OBJECT_0 {
            return None;
        }
        let mut code = 0;
        GetExitCodeProcess(process.0, &mut code).ok()?;
        Some(code)
    }
}

pub fn process_names() -> Vec<String> {
    let mut names = Vec::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return names;
        };
        let snapshot = Handle(snapshot);
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut next = Process32FirstW(snapshot.0, &mut entry);
        while next.is_ok() {
            let end = entry.szExeFile.iter().position(|&c| c == 0);
            names.push(String::from_utf16_lossy(
                &entry.szExeFile[..end.unwrap_or(entry.szExeFile.len())],
            ));
            next = Process32NextW(snapshot.0, &mut entry);
        }
    }
    names
}

/// 签名的公司名。签名无效、过期或被吊销时返回 `None`。
pub fn signer(path: &Path) -> Option<String> {
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut file = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(path.as_ptr()),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut file },
        dwStateAction: WTD_STATEACTION_VERIFY,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    unsafe {
        let window = HWND(std::ptr::without_provenance_mut(usize::MAX));
        let status = WinVerifyTrust(window, &mut action, (&raw mut data).cast());
        let name = (status == 0).then(|| company(&data)).flatten();
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(window, &mut action, (&raw mut data).cast());
        name
    }
}

unsafe fn company(data: &WINTRUST_DATA) -> Option<String> {
    unsafe {
        let provider = WTHelperProvDataFromStateData(data.hWVTStateData);
        let signer = WTHelperGetProvSignerFromChain(provider, 0, false, 0).as_ref()?;
        let certificate = signer.pasCertChain.as_ref()?.pCert;
        let mut name = [0; 256];
        let size = CertGetNameStringW(
            certificate,
            CERT_NAME_ATTR_TYPE,
            0,
            Some(szOID_ORGANIZATION_NAME.0.cast()),
            Some(&mut name),
        );
        (size > 1).then(|| String::from_utf16_lossy(&name[..size as usize - 1]))
    }
}

// 这些接口只有 Windows 上有，由 GitHub 的 Windows 机器测试。
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_packages_and_processes() {
        assert!(find_package("Nobody.Nothing_8wekyb3d8bbwe").is_none());
        let own = std::env::current_exe().unwrap();
        let own = own.file_name().unwrap().to_string_lossy().into_owned();
        assert!(process_names().contains(&own));
        assert_eq!(exit_code(std::process::id(), Duration::ZERO), None);
    }

    #[test]
    fn checks_signatures() {
        // 自己编译的没有签名。
        assert_eq!(signer(&std::env::current_exe().unwrap()), None);
        let root = std::env::var("SystemRoot").unwrap();
        // 系统里少数把签名直接放在文件里的程序。
        let signed = Path::new(&root).join("explorer.exe");
        assert_eq!(signer(&signed).as_deref(), Some("Microsoft Corporation"));
        let copy = std::env::temp_dir().join(format!("nova-signer-{}.exe", std::process::id()));
        let mut bytes = std::fs::read(&signed).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 1;
        std::fs::write(&copy, bytes).unwrap();
        assert_eq!(signer(&copy), None);
        std::fs::remove_file(copy).unwrap();
    }

    #[test]
    fn links_folders_and_reads_the_uninstall_list() {
        let root = std::env::temp_dir().join(format!("nova-link-{}", std::process::id()));
        for name in ["a b", "c"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
            std::fs::write(root.join(name).join("name"), name).unwrap();
            junction(&root.join("link"), &root.join(name)).unwrap();
            let read = std::fs::read_to_string(root.join("link/name")).unwrap();
            assert_eq!(read, name);
        }
        assert!(root.join("a b/name").exists(), "只换链接，不删原来的文件");
        assert!(junction(&root.join("c"), &root.join("a b")).is_err());
        std::fs::remove_dir(root.join("link")).unwrap();
        std::fs::remove_dir_all(root).unwrap();

        assert!(uninstall_entry("nova-nothing").is_none());
        let entry = UninstallEntry {
            version: None,
            folder: Some(String::new()),
            icon: Some(r"C:\A\App.exe,0".into()),
        };
        assert_eq!(entry.programs("app.exe"), [Path::new(r"C:\A\App.exe")]);
        assert!(entry.programs("other.exe").is_empty());
    }

    #[test]
    fn explains_why_a_package_cannot_be_installed() {
        let path = std::env::temp_dir().join(format!("nova-bad-{}.msix", std::process::id()));
        std::fs::write(&path, "not a package").unwrap();
        let error = add_package(&path, "Nobody.Nothing_8wekyb3d8bbwe", "", false).unwrap_err();
        assert!(matches!(error, Error::Install(_)), "{error:?}");
        std::fs::remove_file(path).unwrap();
    }
}
