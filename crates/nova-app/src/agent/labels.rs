use gpui_kit::component::{Icon, IconName};
use nova_agents::{AgentKind, ConfigChoice, ConfigOption, ToolKind};
use nova_core::tr;

use crate::brand::Brand;

/// 完全放行的模式，切换前要再确认一次。
pub fn is_unrestricted(mode: &str) -> bool {
    matches!(mode, "bypassPermissions" | "agent-full-access")
}

/// 选项值的名字。认识的权限模式用统一的说法，其余用智能体给的名字。
pub fn choice_label(option: &ConfigOption, choice: &ConfigChoice) -> String {
    let known = match choice.value.as_str() {
        _ if option.category != "mode" => None,
        "default" | "read-only" => Some(tr("逐项审批", "Ask every time")),
        "acceptEdits" => Some(tr("自动接受文件修改", "Accept file edits")),
        "workspace-write" => Some(tr("可改工作文件夹", "Edit in this folder")),
        "plan" => Some(tr("只做计划", "Plan only")),
        "auto" | "agent" => Some(tr("智能体自行判断", "Agent decides")),
        "bypassPermissions" | "agent-full-access" => {
            Some(tr("完全放行（危险）", "Full access (dangerous)"))
        }
        _ => None,
    };
    known.map_or_else(|| choice.name.clone(), Into::into)
}

pub fn option_label(option: &ConfigOption) -> String {
    match option.category.as_str() {
        "mode" => tr("权限", "Permissions").into(),
        "model" => tr("模型", "Model").into(),
        "thought_level" => tr("思考强度", "Effort").into(),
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
        ToolKind::Other => IconName::Settings,
    }
}

/// 智能体的官方标志。
pub fn brand_icon(kind: AgentKind) -> Icon {
    match kind {
        AgentKind::Claude => Brand::Claude,
        AgentKind::Codex => Brand::OpenAi,
    }
    .icon()
}
