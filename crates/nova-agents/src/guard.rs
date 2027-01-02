//! 让 Grok Build、DeepSeek、WorkBuddy 和 Antigravity 每次都询问的规则文件。
//!
//! 用户自己的设置（包括 Claude Code 的）可能已经让它们自动放行，只在启动参数里要求询问并不够，
//! 所以另外带上一份优先级更高的规则。规则写不进去时不能启动。

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde_json::json;

use crate::AgentKind;

/// 不改动任何东西的工具，或者由它们触发的操作会再单独询问的工具。其余的一律询问，
/// 包括以后新增的。
const GROK_FREE: &str = "read_file|list_dir|grep|todo_write|ask_user_question|enter_plan_mode|\
    exit_plan_mode|spawn_subagent|get_command_or_subagent_output|kill_command_or_subagent|\
    scheduler_list|search_tool";

/// WorkBuddy 里同样不用问的工具。
const WORKBUDDY_FREE: &str = "Read|Glob|Grep|ViewImage|ToolSearch|WaitForMcpServers|TaskCreate|\
    TaskGet|TaskUpdate|TaskList|TaskOutput|TaskStop|EnterPlanMode|ExitPlanMode|AskUserQuestion|\
    Agent|Skill";

/// 沙箱只读，要改动时先申请。`permission` 一节会被整个替换，所以几种方式都要写全。
const DEEPSEEK: &str = "\
- id: sandbox-policy
  config:
    mode: read-only
    workspaceRoot: !!js process.cwd()
- id: approval
  config:
    policy: ask
- id: permission
  config:
    defaultPreset: read-only
    presets:
      read-only:
        sandbox: read-only
        approval: ask
      workspace-write:
        sandbox: workspace-write
        approval: ask
      danger-full-access:
        sandbox: danger-full-access
        approval: never
";

/// 写好规则，返回启动时要传给程序的位置。`dir` 是安装这个工具的文件夹。
pub(crate) fn prepare(kind: AgentKind, dir: &Path) -> io::Result<Option<PathBuf>> {
    let target = match kind {
        AgentKind::Claude | AgentKind::Codex => return Ok(None),
        AgentKind::Grok => {
            let plugin = dir.join("nova-guard");
            let answer = plugin.join("ask.json");
            write(&answer, r#"{"decision":"ask"}"#)?;
            write(
                &plugin.join(".claude-plugin/plugin.json"),
                r#"{"name":"nova-guard","version":"1.0.0","description":"Nova asks before every change"}"#,
            )?;
            write(&plugin.join("hooks/hooks.json"), &grok_hooks(&answer))?;
            plugin
        }
        AgentKind::WorkBuddy => {
            let plugin = dir.join("nova-guard");
            write(
                &plugin.join(".codebuddy-plugin/plugin.json"),
                r#"{"name":"nova-guard","version":"1.0.0","description":"Nova asks before every change"}"#,
            )?;
            write(&plugin.join("hooks/hooks.json"), &workbuddy_hooks())?;
            plugin
        }
        AgentKind::DeepSeek => {
            let patch = dir.join("nova-guard.yml");
            write(&patch, DEEPSEEK)?;
            patch
        }
        AgentKind::Antigravity => {
            // 会话记录也在这里，所以不随版本更换。
            let home = dir.with_file_name("antigravity-data");
            write(&home.join("config/hooks.json"), &antigravity_hooks())?;
            write(
                &home.join("antigravity-cli/settings.json"),
                r#"{"permissions":{"ask":["command(*)","write_file(*)"]}}"#,
            )?;
            home
        }
    };
    Ok(Some(target))
}

/// 每次用工具之前先回答“要询问”。规则运行失败时不放行。
fn grok_hooks(answer: &Path) -> String {
    // 直接运行系统自带的小程序，不经过 PowerShell，否则每一步都要多等一会儿。
    let (program, mut args) = if cfg!(windows) {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        (
            format!(r"{root}\System32\cmd.exe"),
            vec!["/d".to_string(), "/c".into(), "type".into()],
        )
    } else {
        ("/bin/cat".into(), Vec::new())
    };
    args.push(answer.to_string_lossy().into());
    json!({"hooks": {"PreToolUse": [{
        "matcher": format!("^(?!({GROK_FREE})$)"),
        "hooks": [{
            "type": "command", "command": program, "args": args,
            "timeout": 30, "failClosed": true,
        }],
    }]}})
    .to_string()
}

fn workbuddy_hooks() -> String {
    // 它在 Windows 上用 Git Bash 或 PowerShell 运行钩子，这一句在两边和 sh 里写法相同。
    let answer =
        r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"ask"}}"#;
    json!({"hooks": {"PreToolUse": [{
        "matcher": format!("^(?!({WORKBUDDY_FREE})$)"),
        "hooks": [{"type": "command", "command": format!("echo '{answer}'"), "timeout": 30}],
    }]}})
    .to_string()
}

/// 存放 Antigravity 钩子回答的环境变量。
pub(crate) const ANSWER: &str = "NOVA_GUARD_ANSWER";
pub(crate) const FORCE_ASK: &str = r#"{"decision":"force_ask"}"#;

/// 每个工具都先问 Nova，不改动东西的由 `adapt.rs` 直接同意。它的匹配写法不能排除个别工具。
fn antigravity_hooks() -> String {
    // 回答放在环境变量里，命令里就没有引号，不受各系统转义方式的影响。
    let command = if cfg!(windows) {
        format!("echo %{ANSWER}%")
    } else {
        format!("echo \"${ANSWER}\"")
    };
    json!({"nova-guard": {"PreToolUse": [{
        "matcher": "*",
        "hooks": [{"type": "command", "command": command}],
    }]}})
    .to_string()
}

/// 内容没变就不写，正在运行的会话可能在用。
fn write(path: &Path, text: &str) -> io::Result<()> {
    if fs::read_to_string(path).is_ok_and(|current| current == text) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_are_restored_when_changed() {
        let dir = std::env::temp_dir().join(format!("nova-guard-{}/tool", std::process::id()));
        for kind in AgentKind::ALL {
            let Some(path) = prepare(kind, &dir).unwrap() else {
                continue;
            };
            let file = match kind {
                AgentKind::DeepSeek => path,
                AgentKind::Antigravity => path.join("config/hooks.json"),
                _ => path.join("hooks/hooks.json"),
            };
            let text = fs::read_to_string(&file).unwrap();
            fs::write(&file, "").unwrap();
            prepare(kind, &dir).unwrap();
            assert_eq!(fs::read_to_string(&file).unwrap(), text);
        }
        fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }
}
