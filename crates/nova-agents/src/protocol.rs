//! ACP 第 1 版的消息。只解析用得到的字段，其余忽略，未知的更新类型直接跳过。

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// 一次工具输出最多保留的字节数。
const MAX_OUTPUT: usize = 64 * 1024;
/// 需要登录时适配器返回的错误码。
pub(crate) const AUTH_REQUIRED: i64 = -32000;

/// 模型服务里没有智能体能用的模型时，Claude 适配器返回的错误码。
pub(crate) const NO_MODEL: i64 = -32012;

/// 智能体发给界面的事件。
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    /// 会话可以用了。`id` 用于以后恢复。`context_lost` 表示想恢复旧会话但没有成功。
    Ready {
        id: String,
        options: Vec<ConfigOption>,
        context_lost: bool,
    },
    LoginRequired(Vec<LoginMethod>),
    /// 在浏览器里登录完成，需要重新连接。
    LoggedIn,
    Options(Vec<ConfigOption>),
    Text {
        message: Option<String>,
        text: String,
    },
    Thought(String),
    Tool(ToolUpdate),
    Plan(Vec<PlanStep>),
    Permission(PermissionRequest),
    TurnEnded(TurnEnd),
    /// 一次操作失败，连接仍然可用。
    Error(String),
    /// 连接已断开，之后不会再有事件。
    Closed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnEnd {
    Done,
    Cancelled,
    Refused,
    /// 达到长度或步数上限。
    Limit,
    Failed,
}

impl TurnEnd {
    pub(crate) fn parse(result: &Value) -> Self {
        match result["stopReason"].as_str() {
            Some("cancelled") => Self::Cancelled,
            Some("refusal") => Self::Refused,
            Some("max_tokens" | "max_turn_requests") => Self::Limit,
            _ => Self::Done,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginMethod {
    pub id: String,
    pub name: String,
    /// 有值时要在终端里带这些参数运行适配器，否则由适配器自己打开浏览器。
    pub terminal_args: Option<Vec<String>>,
}

/// 会话选项，例如权限模式和模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigOption {
    pub id: String,
    pub name: String,
    pub category: String,
    pub current: String,
    pub choices: Vec<ConfigChoice>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigChoice {
    pub value: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    #[default]
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
    Failed,
}

/// 智能体想要或已经做出的一处文件修改。`old` 为空表示新建文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    pub old: Option<String>,
    pub new: String,
}

/// 工具调用的一次更新。没有出现的字段保持原样。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolUpdate {
    pub id: String,
    pub title: Option<String>,
    pub kind: Option<ToolKind>,
    pub status: Option<ToolStatus>,
    pub command: Option<String>,
    pub changes: Option<Vec<FileChange>>,
    /// 完整的输出，替换之前的。
    pub output: Option<String>,
    /// 接在已有输出后面的片段。
    pub output_delta: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub content: String,
    #[serde(default)]
    pub status: PlanStepStatus,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStepStatus {
    InProgress,
    Completed,
    #[default]
    #[serde(other)]
    Pending,
}

/// 等用户决定的一次操作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRequest {
    /// 回答时原样传回。
    pub key: u64,
    /// 可能只含部分字段，其余在同一个编号的工具调用里。
    pub tool: ToolUpdate,
    pub choices: Vec<PermissionChoice>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionChoice {
    pub id: String,
    pub name: String,
    pub kind: ChoiceKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChoiceKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
}

pub(crate) fn initialize_params() -> Value {
    json!({
        "protocolVersion": 1,
        "clientCapabilities": {
            "fs": { "readTextFile": false, "writeTextFile": false },
            "terminal": false,
            "auth": { "terminal": true },
            "_meta": { "terminal_output": true },
        },
        "clientInfo": {
            "name": "nova-ai",
            "title": "Nova AI",
            "version": env!("CARGO_PKG_VERSION"),
        },
    })
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

pub(crate) fn login_methods(result: &Value) -> Vec<LoginMethod> {
    let methods = result["authMethods"].as_array();
    methods
        .into_iter()
        .flatten()
        // 填密钥的方式需要额外界面；用户可以改用环境变量或命令行登录。
        .filter(|method| method["_meta"]["api-key"].is_null())
        .map(|method| LoginMethod {
            id: text(&method["id"]),
            name: text(&method["name"]),
            terminal_args: (method["type"] == "terminal").then(|| {
                let args = method["args"].as_array();
                args.into_iter().flatten().map(text).collect()
            }),
        })
        .collect()
}

pub(crate) fn config_options(value: &Value) -> Vec<ConfigOption> {
    let options = value["configOptions"].as_array();
    options
        .into_iter()
        .flatten()
        .filter(|option| option["type"] == "select")
        .map(|option| {
            let mut choices = Vec::new();
            for entry in option["options"].as_array().into_iter().flatten() {
                // 选项可以分组，这里摊平。
                match entry["options"].as_array() {
                    Some(group) => choices.extend(group.iter().map(config_choice)),
                    None => choices.push(config_choice(entry)),
                }
            }
            ConfigOption {
                id: text(&option["id"]),
                name: text(&option["name"]),
                category: text(&option["category"]),
                current: text(&option["currentValue"]),
                choices,
            }
        })
        .collect()
}

fn config_choice(value: &Value) -> ConfigChoice {
    ConfigChoice {
        value: text(&value["value"]),
        name: text(&value["name"]),
        description: text(&value["description"]),
    }
}

/// 解析一条 `session/update`。不关心的类型返回 `None`。
pub(crate) fn session_update(update: &Value) -> Option<AgentEvent> {
    Some(match update["sessionUpdate"].as_str()? {
        "agent_message_chunk" => AgentEvent::Text {
            message: update["messageId"].as_str().map(Into::into),
            text: update["content"]["text"].as_str()?.into(),
        },
        "agent_thought_chunk" => AgentEvent::Thought(update["content"]["text"].as_str()?.into()),
        "tool_call" | "tool_call_update" => AgentEvent::Tool(tool_update(update)?),
        "plan" => AgentEvent::Plan(
            update["entries"]
                .as_array()?
                .iter()
                .filter_map(|entry| PlanStep::deserialize(entry).ok())
                .collect(),
        ),
        "config_option_update" => AgentEvent::Options(config_options(update)),
        _ => return None,
    })
}

fn tool_update(value: &Value) -> Option<ToolUpdate> {
    let content = value["content"].as_array();
    let (mut changes, mut output) = (Vec::new(), String::new());
    for item in content.into_iter().flatten() {
        match item["type"].as_str() {
            Some("diff") => changes.push(FileChange {
                path: item["path"].as_str()?.into(),
                old: item["oldText"].as_str().map(Into::into),
                new: text(&item["newText"]),
            }),
            Some("content") => {
                if let Some(text) = item["content"]["text"].as_str() {
                    output.push_str(text);
                    output.push('\n');
                }
            }
            _ => {}
        }
    }
    // 命令的输出只在这里；改文件的结果是写给模型看的套话，有差异就不显示。
    if output.is_empty()
        && changes.is_empty()
        && let Some(raw) = value["rawOutput"].as_str()
    {
        output.push_str(raw);
    }
    let meta = &value["_meta"];
    let command = &value["rawInput"]["command"];
    Some(ToolUpdate {
        id: value["toolCallId"].as_str()?.into(),
        title: value["title"].as_str().map(Into::into),
        kind: ToolKind::deserialize(&value["kind"]).ok(),
        status: ToolStatus::deserialize(&value["status"]).ok(),
        command: command.as_str().map(Into::into),
        changes: (!changes.is_empty()).then_some(changes),
        output: (!output.is_empty()).then(|| clip(output.trim_end()).to_string()),
        output_delta: ["terminal_output", "terminal_output_delta"]
            .into_iter()
            .find_map(|key| meta[key]["data"].as_str())
            .map(|data| clip(data).to_string()),
    })
}

pub(crate) fn permission_request(key: u64, params: &Value) -> Option<PermissionRequest> {
    Some(PermissionRequest {
        key,
        tool: tool_update(&params["toolCall"])?,
        choices: params["options"]
            .as_array()?
            .iter()
            .filter_map(|option| {
                Some(PermissionChoice {
                    id: option["optionId"].as_str()?.into(),
                    name: text(&option["name"]),
                    kind: ChoiceKind::deserialize(&option["kind"]).ok()?,
                })
            })
            .collect(),
    })
}

/// 过长时只留末尾，命令的结论通常在最后。
pub(crate) fn clip(text: &str) -> &str {
    let mut start = text.len().saturating_sub(MAX_OUTPUT);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tool_calls_with_diffs() {
        let update = json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "t", "title": "Edit a.rs",
            "kind": "edit", "status": "completed", "rawOutput": "updated",
            "content": [{"type": "diff", "path": "/w/a.rs", "oldText": null, "newText": "x"}],
        });
        let Some(AgentEvent::Tool(tool)) = session_update(&update) else {
            panic!("应是工具调用");
        };
        assert_eq!(tool.kind, Some(ToolKind::Edit));
        assert_eq!(tool.status, Some(ToolStatus::Completed));
        assert_eq!(tool.changes.unwrap()[0].old, None);
        assert_eq!(tool.output, None);
    }

    #[test]
    fn missing_fields_stay_unset() {
        let update = json!({"sessionUpdate": "tool_call_update", "toolCallId": "t",
            "_meta": {"terminal_output": {"data": "行\n"}}});
        let Some(AgentEvent::Tool(tool)) = session_update(&update) else {
            panic!("应是工具调用");
        };
        assert_eq!(
            tool,
            ToolUpdate {
                id: "t".into(),
                output_delta: Some("行\n".into()),
                ..Default::default()
            }
        );
        assert_eq!(
            session_update(&json!({"sessionUpdate": "usage_update"})),
            None
        );
    }

    #[test]
    fn unknown_permission_kinds_are_dropped() {
        let params = json!({"toolCall": {"toolCallId": "t"}, "options": [
            {"optionId": "a", "name": "Yes", "kind": "allow_once"},
            {"optionId": "b", "name": "?", "kind": "future"}]});
        let request = permission_request(3, &params).unwrap();
        assert_eq!((request.key, request.choices.len()), (3, 1));
    }

    #[test]
    fn hides_key_login_and_flattens_groups() {
        let methods = login_methods(&json!({"authMethods": [
            {"id": "api-key", "name": "API Key", "_meta": {"api-key": {}}},
            {"id": "sub", "name": "订阅", "type": "terminal", "args": ["--cli", "login"]},
            {"id": "chat-gpt", "name": "ChatGPT"}]}));
        assert_eq!(methods.len(), 2);
        assert_eq!(methods[0].terminal_args.as_ref().unwrap().len(), 2);
        assert_eq!(methods[1].terminal_args, None);

        let options = config_options(&json!({"configOptions": [
            {"id": "model", "name": "Model", "type": "select", "currentValue": "b", "options": [
                {"group": "g", "name": "G", "options": [{"value": "a", "name": "A"}]},
                {"value": "b", "name": "B"}]},
            {"id": "flag", "name": "F", "type": "boolean", "currentValue": true}]}));
        assert_eq!(options.len(), 1);
        assert_eq!(options[0].choices.len(), 2);
    }

    #[test]
    fn clips_long_output_on_a_character_boundary() {
        let long = "中".repeat(MAX_OUTPUT);
        let clipped = clip(&long);
        assert!(clipped.len() <= MAX_OUTPUT && clipped.len() > MAX_OUTPUT - 3);
    }
}
