//! 安装和更新的自动测试用的小程序，代替 nova-app.exe 打进测试安装包，见 installer/test.ps1。
//! 结果追加到 `NOVA_PROBE_LOG` 指定的文件。

use std::{fs::File, io::Write as _};

use futures_channel::mpsc::TryRecvError;
use nova_update::{Channel, Download, Event, Instances, Update};

fn log(text: std::fmt::Arguments) {
    if let Some(path) = std::env::var_os("NOVA_PROBE_LOG") {
        let mut file = File::options().append(true).create(true).open(path);
        writeln!(file.as_mut().unwrap(), "{text}").unwrap();
    }
}

fn main() {
    let lock = std::env::temp_dir().join("nova-probe.lock");
    let instances = Instances::join(&lock).unwrap();
    let Some(updater) = nova_update::startup(instances.alone()) else {
        log(format_args!("not installed"));
        return;
    };
    let failed = updater.last_update_failed();
    log(format_args!(
        "started {} failed={failed}",
        updater.version()
    ));
    if std::env::args().nth(1).as_deref() != Some("update") {
        return;
    }
    let mut events = updater.check(Channel::Beta, Download::Always);
    let found = loop {
        match events.try_recv() {
            Ok(Event::Finished(found)) => break found,
            Ok(Event::Downloading(_)) => {}
            Err(TryRecvError::Closed) => break Err("closed".into()),
            Err(TryRecvError::Empty) => std::thread::sleep(std::time::Duration::from_millis(20)),
        }
    };
    match found {
        Ok(found) => {
            let Some(Update::Downloaded(pending)) = found.update else {
                log(format_args!("latest"));
                return;
            };
            log(format_args!(
                "downloaded {} required={} notes={}",
                pending.version(),
                found.required,
                pending.notes().trim()
            ));
            if let Err(error) = updater.install_after_exit(&pending, &[]) {
                log(format_args!("error {error}"));
            }
        }
        Err(error) => log(format_args!("error {error}")),
    }
}
