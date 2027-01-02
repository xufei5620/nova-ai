use gpui_kit::component::{Icon, IconName};
use nova_agents::{AgentKind, Approval, ChoiceKind, ConfigChoice, ConfigOption, ToolKind};
use nova_core::tr;

use crate::brand::Brand;

/// 完全放行的模式，切换前要再确认一次。
pub fn is_unrestricted(kind: AgentKind, mode: &str) -> bool {
    kind.approval(mode) == Some(Approval::Everything)
}

/// 选项值的名字。权限方式和思考强度各家用统一的说法，其余用它自己给的名字。
pub fn choice_label(kind: AgentKind, option: &ConfigOption, choice: &ConfigChoice) -> String {
    let value = choice.value.as_str();
    let known = match option.category.as_str() {
        "thought_level" => match value {
            "none" | "off" | "disabled" => Some(tr("不思考", "None")),
            "minimal" => Some(tr("极低", "Minimal")),
            "low" => Some(tr("低", "Low")),
            "medium" => Some(tr("中", "Medium")),
            "high" => Some(tr("高", "High")),
            "xhigh" => Some(tr("很高", "Extra high")),
            "max" => Some(tr("最高", "Max")),
            "default" | "enabled" => Some(tr("默认", "Default")),
            _ => None,
        },
        "model" if value == "default" => Some(tr("默认模型", "Default model")),
        // Codex 只给“6.3 Astra”，单独看不知道是哪家的。
        "model"
            if kind == AgentKind::Codex
                && choice.name.starts_with(|c: char| c.is_ascii_digit()) =>
        {
            return format!("GPT-{}", choice.name);
        }
        "mode" if value == "plan" => Some(tr("计划模式", "Plan mode")),
        "mode" if value == "workspace-write" => Some(tr("工作区访问", "Workspace access")),
        "mode" => kind.approval(value).map(|approval| match approval {
            Approval::Ask => tr("请求批准", "Ask for approval"),
            Approval::Edits => tr("自动接受编辑", "Accept edits"),
            Approval::Judged => tr("自动审核", "Auto review"),
            Approval::Everything => tr("完全访问", "Full access"),
        }),
        "speed" => match value {
            "off" => Some(tr("标准", "Standard")),
            "fast" => Some(tr("快速", "Fast")),
            "ultrafast" => Some(tr("极速", "Ultrafast")),
            _ => None,
        },
        _ => match value {
            "on" => Some(tr("开", "On")),
            "off" => Some(tr("关", "Off")),
            _ => None,
        },
    };
    known.map_or_else(|| choice.name.clone(), Into::into)
}

/// “+”菜单里其他选项的名字。
pub fn extra_label(option: &ConfigOption) -> String {
    match option.category.as_str() {
        "speed" => tr("速度", "Speed").into(),
        _ => option.name.clone(),
    }
}

pub fn tool_icon(kind: ToolKind) -> IconName {
    match kind {
        ToolKind::Read => IconName::File,
        ToolKind::Edit | ToolKind::Move => IconName::Replace,
        ToolKind::Delete => IconName::Delete,
        ToolKind::Search => IconName::Search,
        ToolKind::Execute => IconName::SquareTerminal,
        ToolKind::Think => IconName::Bot,
        ToolKind::Fetch => IconName::Globe,
        ToolKind::SwitchMode => IconName::CircleCheck,
        ToolKind::Other => IconName::Settings,
    }
}

/// 官方标志。
pub fn brand_icon(kind: AgentKind) -> Icon {
    match kind {
        AgentKind::Claude => Brand::Claude,
        AgentKind::Codex => Brand::OpenAi,
        AgentKind::Grok => Brand::Grok,
        AgentKind::DeepSeek => Brand::DeepSeek,
        AgentKind::WorkBuddy => Brand::WorkBuddy,
        // 还没有拿到官方的标志文件，先用普通图标，不自己画一个。
        AgentKind::Antigravity => return Icon::new(IconName::Bot),
    }
    .icon()
}

/// 权限方式的说明，后面带上它原来的名字。不认识的用它自己的说明。
pub fn mode_hint(kind: AgentKind, choice: &ConfigChoice) -> String {
    let hint = match kind.approval(&choice.value) {
        Some(Approval::Ask) => tr(
            "改文件、运行命令前都问你",
            "Asks before every edit and command",
        ),
        Some(Approval::Edits) => tr(
            "改文件直接做，运行命令前问你",
            "Edits files freely, asks before commands",
        ),
        Some(Approval::Judged) => tr(
            "觉得安全就直接做，有风险才问你",
            "Acts on its own and asks when something looks risky",
        ),
        Some(Approval::Everything) => tr(
            "不再问你，电脑上的文件都能改，有风险",
            "Never asks and can change any file on this computer (risky)",
        ),
        None if choice.value == "workspace-write" => tr(
            "在这个文件夹里直接做，超出范围才问你",
            "Works freely in this folder and asks before going outside it",
        ),
        None => return choice.description.clone(),
    };
    format!("{hint} · {}", choice.name)
}

/// 思考强度的一句话说明。
pub fn effort_hint(value: &str) -> &'static str {
    match value {
        "none" | "off" => tr("直接回答，不思考", "Answers without thinking"),
        "minimal" | "low" => tr("回答快，适合简单的事", "Quick, for simple work"),
        "medium" => tr("速度和质量兼顾，适合日常", "Balanced, for everyday work"),
        "high" => tr("想得更仔细，适合复杂的事", "More careful, for complex work"),
        "xhigh" => tr("想得很深，花的时间更长", "Deep thinking that takes longer"),
        "max" => tr(
            "想得最深，额度消耗更快",
            "Deepest thinking, uses more quota",
        ),
        "ultra" => tr(
            "想得最深，还会自动分工，额度消耗最快",
            "Deepest thinking plus delegation, uses the most quota",
        ),
        "default" => tr("由模型自己决定", "Let the model decide"),
        _ => "",
    }
}

pub fn speed_hint(value: &str) -> &'static str {
    match value {
        "off" => tr("标准速度，正常消耗额度", "Default speed, normal usage"),
        "fast" => tr("约 1.5 倍速度，额度消耗更快", "1.5x speed, increased usage"),
        "ultrafast" => tr("最快，额度消耗最快", "Fastest, highest usage"),
        _ => "",
    }
}

/// 模型的说明。认得的换成中文，不认得的用它自己的。
pub fn model_hint(description: &str) -> String {
    let text = description.to_lowercase();
    let has = |part: &str| text.contains(part);
    let known = if has("most capable") {
        tr("能力最强", "")
    } else if has("toughest") {
        tr("适合最难的任务", "")
    } else if has("complex work and everyday") {
        tr("复杂工作和日常都适合", "")
    } else if has("previous generation") {
        tr("上一代模型", "")
    } else if has("legacy") {
        tr("较早的模型", "")
    } else if has("go-to model") {
        tr("速度快，日常首选", "")
    } else if has("visual understanding") {
        tr("省额度，擅长看图和操作电脑", "")
    } else if has("affordable") || has("simpler tasks") {
        tr("省额度，适合简单任务", "")
    } else if has("fastest") {
        tr("回答最快", "")
    } else {
        ""
    };
    if known.is_empty() {
        description.into()
    } else {
        known.into()
    }
}

/// 审批按钮的文字。`name` 是对方给的原文。
pub fn plan_choice_label(name: &str, kind: ChoiceKind) -> &'static str {
    match kind {
        ChoiceKind::AllowAlways if name.contains("auto mode") => {
            tr("开始做，自动审核", "Start with auto review")
        }
        ChoiceKind::AllowAlways => tr("开始做，自动接受编辑", "Start, and accept edits"),
        ChoiceKind::AllowOnce => tr("开始做，逐项请求批准", "Start, and ask for approval"),
        _ => tr("先不做，继续改计划", "Not yet, keep planning"),
    }
}

/// “始终允许”管多大范围。只翻译认得的说法，其余必须原样给用户看。
pub fn scope_label(name: &str) -> String {
    match name {
        "Yes, allow all edits during this session" => tr(
            "这个任务里改文件都不再问",
            "stop asking about file edits in this task",
        )
        .into(),
        "Yes, and don't ask again for these files" => tr(
            "这个任务里改这些文件不再问",
            "stop asking about these files in this task",
        )
        .into(),
        "Allow for Session" | "Allow for session" => tr(
            "这个任务里同样的操作不再问",
            "stop asking about the same action in this task",
        )
        .into(),
        _ => named_scope(name).unwrap_or_else(|| name.into()),
    }
}

/// 中间带着命令、网址或文件夹名的说法。名字原样留着，只翻译前后的话。
fn named_scope(name: &str) -> Option<String> {
    // 一条命令里又读写文件夹又运行程序时，两样写在一起。
    let both = name
        .strip_prefix("Yes, and allow access to ")
        .or_else(|| name.strip_prefix("Yes, and allow "))
        .and_then(|rest| rest.strip_suffix(" commands"))
        .and_then(|rest| rest.split_once(" access and ").or(rest.split_once(" and ")));
    if let Some((folders, commands)) = both {
        let text = tr(
            "以后在这个项目里读写 {folders}、运行 {commands} 都不再问",
            "stop asking about access to {folders} and about {commands} commands",
        );
        let text = text.replace("{folders}", folders);
        return Some(text.replace("{commands}", commands));
    }
    // 更具体的排在前面。
    let forms = [
        (
            "Yes, and don't ask again for commands that start with ",
            "",
            tr(
                "以后运行 {} 开头的命令都不再问",
                "stop asking about commands that start with {}",
            ),
        ),
        (
            "Yes, and don't ask again for this command in this session",
            "",
            tr(
                "这个任务里再运行这个命令不再问",
                "stop asking about this command in this task",
            ),
        ),
        (
            "Yes, and don't ask again for ",
            " commands",
            tr("以后运行 {} 都不再问", "stop asking about {} commands"),
        ),
        (
            "Yes, and don't ask again for ",
            "",
            tr("以后用 {} 都不再问", "stop asking about {}"),
        ),
        (
            "Yes, allow reading from ",
            " from this project",
            tr(
                "以后在这个项目里读 {} 都不再问",
                "stop asking about reading {} in this project",
            ),
        ),
        (
            "Yes, allow reading from ",
            " during this session",
            tr(
                "这个任务里读 {} 都不再问",
                "stop asking about reading {} in this task",
            ),
        ),
        (
            "Yes, allow all edits in ",
            " during this session",
            tr(
                "这个任务里改 {} 里的文件都不再问",
                "stop asking about edits in {} in this task",
            ),
        ),
        (
            "Yes, and always allow access to ",
            " from this project",
            tr(
                "以后在这个项目里读写 {} 都不再问",
                "always allow access to {} from this project",
            ),
        ),
        (
            "Yes, and allow this host for this conversation",
            "",
            tr(
                "这个任务里连接这个网址不再问",
                "stop asking about this host in this task",
            ),
        ),
        (
            "Yes, and allow this host in the future",
            "",
            tr("以后连接这个网址都不再问", "always allow this host"),
        ),
        (
            "Yes, and allow these permissions for this session",
            "",
            tr(
                "这个任务里这些权限不再问",
                "stop asking about these permissions in this task",
            ),
        ),
    ];
    forms.into_iter().find_map(|(before, after, text)| {
        let middle = name.strip_prefix(before)?.strip_suffix(after)?;
        // 整句都认得的不该有多余的字；该有名字的不能是空的。
        (text.contains("{}") != middle.is_empty()).then(|| text.replace("{}", middle))
    })
}

#[cfg(test)]
mod tests {
    use nova_core::tr;

    use super::scope_label;

    #[test]
    fn keeps_names_when_translating_how_far_a_permission_goes() {
        for (name, kept) in [
            ("Yes, and don't ask again for npm test commands", "npm test"),
            ("Yes, and don't ask again for example.com", "example.com"),
            (
                "Yes, and don't ask again for commands that start with `git add`",
                "`git add`",
            ),
            (
                "Yes, and allow access to .cache/ and which node * commands",
                tr(
                    "读写 .cache/、运行 which node *",
                    ".cache/ and about which node *",
                ),
            ),
            ("Yes, allow all edits in src/ during this session", "src/"),
        ] {
            let label = scope_label(name);
            assert!(label.contains(kept) && label != name, "{label}");
        }
        // 不认得的一字不改。
        let odd = "Yes, and do something new";
        assert_eq!(scope_label(odd), odd);
    }
}
