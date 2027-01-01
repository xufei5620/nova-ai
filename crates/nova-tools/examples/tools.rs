//! 没有界面时用来试用和测试：会真的安装工具、修改当前用户的设置。
//!
//! ```text
//! tools status
//! tools install|install-admin|update|open chatgpt|codex|claude [文件夹]
//! tools keep|official|nova codex|claude
//! ```
//!
//! `nova` 从环境变量 `NOVA_TOOLS_URL` 和 `NOVA_TOOLS_KEY` 读地址和密钥；
//! 备份和收好的登录在 `%LOCALAPPDATA%\nova-tools-test`，测完用 `keep` 恢复原样。
//! `NOVA_TOOLS_LANGUAGE` 设置 ChatGPT 的界面语言；`NOVA_TOOLS_DIRECT=1` 不走系统代理。

use std::{env, path::PathBuf, process::ExitCode, time::Duration};

use nova_tools::{
    Cancel, Choice, Endpoint, Error, Machine, Options, Progress, Settings, Tool, apply,
    explain_exit, find, install, install_as_admin, open, status, update, version,
};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Error> {
    let mut machine = Machine::current(PathBuf::new())?;
    machine.store = machine.local.join("nova-tools-test");
    let args: Vec<_> = env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let tool = match args.get(1) {
        Some(&"codex") => Tool::CodexCli,
        Some(&"claude") => Tool::ClaudeCode,
        _ => Tool::ChatGpt,
    };
    let options = Options {
        direct: env::var_os("NOVA_TOOLS_DIRECT").is_some(),
        cancel: Cancel::default(),
        progress: &|progress| {
            if !matches!(progress, Progress::Downloading { .. }) {
                println!("{progress:?}");
            }
        },
    };
    let choice = match args.first() {
        Some(&"status") | None => return show(&machine),
        Some(&"install") => {
            println!("{:#?}", install(&machine, tool, &options)?);
            return Ok(());
        }
        Some(&"install-admin") => {
            println!("{:#?}", install_as_admin(&machine, tool, &options)?);
            return Ok(());
        }
        Some(&"update") => {
            println!("{:#?}", update(&machine, tool, &options)?);
            return Ok(());
        }
        Some(&"open") => {
            let folder = args
                .get(2)
                .map_or_else(|| machine.home.clone(), PathBuf::from);
            let started = open(&machine, tool, &folder)?;
            match started.exit_code(Duration::from_secs(10)) {
                None => println!("running"),
                Some(code) => println!("exited: {}", explain_exit(code).unwrap_or_default()),
            }
            return Ok(());
        }
        Some(&"keep") => Choice::Keep,
        Some(&"official") => Choice::Official,
        Some(&"nova") => Choice::Nova(Endpoint {
            base_url: env::var("NOVA_TOOLS_URL").unwrap_or_default(),
            key: env::var("NOVA_TOOLS_KEY").unwrap_or_default(),
            model: None,
        }),
        Some(_) => return Err(Error::Unsupported),
    };
    let language = env::var("NOVA_TOOLS_LANGUAGE").ok();
    let outcome = apply(&machine, tool.settings(), &choice, language.as_deref())?;
    println!("{outcome:#?}");
    Ok(())
}

fn show(machine: &Machine) -> Result<(), Error> {
    for tool in Tool::ALL {
        match find(machine, tool) {
            Some(found) => println!("{}: {:?} {found:#?}", tool.name(), version(&found)),
            None => println!("{}: -", tool.name()),
        }
    }
    for settings in [Settings::Codex, Settings::ClaudeCode] {
        println!("{settings:?}: {:#?}", status(machine, settings)?);
    }
    Ok(())
}
