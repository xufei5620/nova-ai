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
        "mode" if value == "workspace-write" => Some(tr("文件夹内不用问", "Free in this folder")),
        "mode" => kind.approval(value).map(|approval| match approval {
            Approval::Ask => tr("每次问我", "Ask every time"),
            Approval::Edits => tr("改文件不用问", "Edit without asking"),
            Approval::Judged => tr("由它自行判断", "Let it decide"),
            Approval::Everything => tr("全部自动（危险）", "Full access (dangerous)"),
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

pub fn option_label(category: &str) -> &'static str {
    match category {
        "mode" => tr("权限", "Permissions"),
        "model" => tr("模型", "Model"),
        _ => tr("思考强度", "Effort"),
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
        Some(Approval::Everything) => tr("什么都不问", "Never asks"),
        None if choice.value == "workspace-write" => tr(
            "在这个文件夹里直接做，超出范围才问你",
            "Works freely in this folder and asks before going outside it",
        ),
        None => return choice.description.clone(),
    };
    format!("{hint} · {}", choice.name)
}

/// 审批按钮的文字。`name` 是对方给的原文。
pub fn plan_choice_label(name: &str, kind: ChoiceKind) -> &'static str {
    match kind {
        ChoiceKind::AllowAlways if name.contains("auto mode") => {
            tr("开始做，由它自行判断", "Start, and let it decide")
        }
        ChoiceKind::AllowAlways => tr("开始做，自动接受文件修改", "Start, and accept file edits"),
        ChoiceKind::AllowOnce => tr("开始做，每一步都问我", "Start, and ask me every time"),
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
        _ => name.into(),
    }
}
