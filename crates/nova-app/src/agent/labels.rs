use gpui_kit::component::{Icon, IconName};
use nova_agents::{AgentKind, ChoiceKind, ConfigChoice, ConfigOption, ToolKind};
use nova_core::tr;

use crate::brand::Brand;

/// 完全放行的模式，切换前要再确认一次。
pub fn is_unrestricted(mode: &str) -> bool {
    matches!(mode, "bypassPermissions" | "agent-full-access")
}

/// 选项值的名字。认识的权限模式和思考强度用统一的说法，其余用它自己给的名字。
pub fn choice_label(option: &ConfigOption, choice: &ConfigChoice) -> String {
    let known = match choice.value.as_str() {
        value if option.category == "thought_level" => match value {
            "none" | "off" => Some(tr("不思考", "None")),
            "minimal" => Some(tr("极低", "Minimal")),
            "low" => Some(tr("低", "Low")),
            "medium" => Some(tr("中", "Medium")),
            "high" => Some(tr("高", "High")),
            "xhigh" => Some(tr("很高", "Extra high")),
            "max" => Some(tr("最高", "Max")),
            "default" => Some(tr("默认", "Default")),
            _ => None,
        },
        "default" if option.category == "model" => Some(tr("默认模型", "Default model")),
        _ if option.category != "mode" => None,
        "default" | "read-only" => Some(tr("逐项审批", "Ask every time")),
        "acceptEdits" => Some(tr("自动接受文件修改", "Accept file edits")),
        "workspace-write" => Some(tr("可改工作文件夹", "Edit in this folder")),
        "plan" => Some(tr("只做计划", "Plan only")),
        "auto" | "agent" => Some(tr("由它自行判断", "Let it decide")),
        "bypassPermissions" | "agent-full-access" => {
            Some(tr("完全放行（危险）", "Full access (dangerous)"))
        }
        _ => None,
    };
    known.map_or_else(|| choice.name.clone(), Into::into)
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
    }
    .icon()
}

/// 权限方式的说明，显示在选项下面。
pub fn mode_hint(mode: &str) -> &'static str {
    match mode {
        "default" | "read-only" => tr(
            "每次改文件、运行命令前都问你",
            "Asks before every edit and command",
        ),
        "acceptEdits" => tr(
            "改文件不用问，运行命令前问你",
            "Edits files freely, asks before commands",
        ),
        "workspace-write" => tr(
            "在工作文件夹里改文件不用问",
            "Edits files in this folder freely",
        ),
        "plan" => tr("先写计划，不动文件", "Writes a plan without touching files"),
        "auto" | "agent" => tr(
            "它觉得安全就直接做，有风险才问你",
            "Acts on its own and asks when something looks risky",
        ),
        _ => "",
    }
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
