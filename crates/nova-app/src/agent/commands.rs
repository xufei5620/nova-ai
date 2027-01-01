//! Claude Code、Codex 自己提供的命令和技能，怎样列出来、怎样搜索。

use gpui_kit::{
    component::{ActiveTheme as _, menu::PopupMenuItem},
    prelude::*,
    *,
};
use nova_agents::SlashCommand;
use nova_core::tr;

/// 打命令时最多列出几个。
const MAX_SUGGESTIONS: usize = 8;

/// 名字下面带一行小字说明的菜单项。
pub fn menu_item(label: String, hint: String) -> PopupMenuItem {
    if hint.is_empty() {
        return PopupMenuItem::new(label);
    }
    let (label, hint) = (SharedString::from(label), SharedString::from(hint));
    PopupMenuItem::element(move |_, cx| {
        div().max_w(px(320.)).child(label.clone()).child(
            div()
                .truncate()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(hint.clone()),
        )
    })
}

/// 计划和目标有单独的位置。退出登录会影响它自己的程序，改名在侧边栏里做。
pub fn is_listed(command: &SlashCommand) -> bool {
    !matches!(
        command.name.as_str(),
        "plan" | "goal" | "logout" | "login" | "rename"
    )
}

/// 常用命令用大白话，其余用它自己的说明。
pub fn describe(command: &SlashCommand) -> String {
    let known = match command.name.as_str() {
        "compact" => tr("压缩前面的对话，腾出空间", ""),
        "review" => tr("检查改动有没有问题", ""),
        "review-branch" => tr("检查和某个分支相比的改动", ""),
        "review-commit" => tr("检查某次提交", ""),
        "status" => tr("查看账号、模型和用量", ""),
        "skills" => tr("列出所有技能", ""),
        "mcp" => tr("查看连接的外部工具", ""),
        "init" => tr("了解这个项目，写一份说明给以后用", ""),
        "context" => tr("查看对话占了多少空间", ""),
        "usage" => tr("查看用量和额度", ""),
        "goal" => tr("定一个目标，它会一直做到完成", ""),
        "plan" => tr("打开计划模式", ""),
        // Codex 自带的技能。
        "$imagegen" => tr("生成或修改图片", ""),
        "$openai-docs" => tr("查 OpenAI 的官方文档", ""),
        "$review-agent" => tr("只检查不改动，先指出最严重的问题", ""),
        "$skill-creator" => tr("新建或修改一个技能", ""),
        "$skill-installer" => tr("安装现成的技能", ""),
        "$create-statusline" => tr("给命令行做一个状态栏", ""),
        _ => "",
    };
    if known.is_empty() {
        let line = command.description.lines().next();
        line.unwrap_or_default().trim().into()
    } else {
        known.into()
    }
}

/// 正在打一个命令，还没写后面的内容。
pub fn typing(text: &str) -> bool {
    text.starts_with(['/', '$']) && !text.contains(char::is_whitespace)
}

/// 名字以打的字开头的排前面，其次是名字里包含的。
pub fn matching<'a>(commands: &'a [SlashCommand], typed: &str) -> Vec<&'a SlashCommand> {
    let typed = typed.to_lowercase();
    let word = &typed[1..];
    let mut found: Vec<_> = commands
        .iter()
        .filter(|command| is_listed(command) || command.name == "goal")
        .filter_map(|command| {
            let prefix = command.prefix().to_lowercase();
            if !prefix.starts_with(&typed[..1]) {
                return None;
            }
            prefix[1..].find(word).map(|at| (at > 0, command))
        })
        .collect();
    found.sort_by_key(|(inside, _)| *inside);
    found
        .into_iter()
        .map(|(_, command)| command)
        .take(MAX_SUGGESTIONS)
        .collect()
}

#[cfg(test)]
mod tests {
    use nova_agents::SlashCommand;

    use super::{matching, typing};

    #[test]
    fn finds_commands_while_typing() {
        let command = |name: &str| SlashCommand {
            name: name.into(),
            description: String::new(),
            hint: String::new(),
        };
        let all = ["pre-review", "review", "logout", "$pdf", "goal"].map(command);
        let names = |typed: &str| {
            let found = matching(&all, typed);
            found.iter().map(|c| c.name.as_str()).collect::<Vec<_>>()
        };
        assert_eq!(names("/REV"), ["review", "pre-review"]);
        assert_eq!(names("$"), ["$pdf"]);
        assert_eq!(names("/"), ["pre-review", "review", "goal"]);
        assert!(typing("/re") && !typing("/review 一下") && !typing("说说"));
    }
}
