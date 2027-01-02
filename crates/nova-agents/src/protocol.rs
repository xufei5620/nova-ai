//! ACP 第 1 版的消息。只解析用得到的字段，其余忽略，未知的更新类型直接跳过。

use std::{fs, path::PathBuf};

use base64::{Engine as _, prelude::BASE64_STANDARD};
use nova_core::{Attachment, AttachmentContent, tr};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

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
        /// 工作途中补充的话能马上看到。不能的会等这一轮结束再发。
        steering: bool,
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
    Question(QuestionRequest),
    /// 它自己提供的命令和技能，随时可能更新，每次都是完整的列表。
    Commands(Vec<SlashCommand>),
    /// 智能体撤回了一个审批或提问，不用再回答。
    Withdrawn(u64),
    /// 开始处理一条消息。排队的消息轮到时也会有。
    TurnStarted,
    TurnEnded(TurnEnd),
    /// 对话占用的上下文长度。
    Usage {
        used: u64,
        size: u64,
    },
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigOption {
    pub id: String,
    pub name: String,
    pub category: String,
    pub current: String,
    pub choices: Vec<ConfigChoice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    /// 计划写好了，要从只做计划切换到动手。
    SwitchMode,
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
    /// 还没做完，这一轮就停了。只由应用自己标。
    Stopped,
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
    /// 智能体对这条命令的说明。
    pub note: Option<String>,
    /// 涉及的文件。
    pub paths: Option<Vec<String>>,
    /// 搜索的内容或网址。
    pub target: Option<String>,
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

/// 用户发出的一条消息。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Prompt {
    pub text: String,
    /// 图片，以及没有对应文件的文字。
    pub attachments: Vec<Attachment>,
    /// 电脑上的文件，由智能体自己去读，格式和大小不限。
    pub files: Vec<PathBuf>,
}

impl From<String> for Prompt {
    fn from(text: String) -> Self {
        Self {
            text,
            ..Default::default()
        }
    }
}

impl Prompt {
    /// 对方不接收图片时，存成临时文件让它自己去读。存不下来的仍按原样发，由对方说明原因。
    pub(crate) fn images_as_files(mut self) -> Self {
        let dir = std::env::temp_dir().join("nova-ai-images");
        let mut kept = Vec::new();
        for attachment in self.attachments {
            let AttachmentContent::Image(kind, data) = &attachment.content else {
                kept.push(attachment);
                continue;
            };
            let digest = Sha256::digest(&data[..]);
            let name: String = digest[..8]
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            let extension = kind.mime().trim_start_matches("image/");
            let path = dir.join(format!("{name}.{extension}"));
            let saved = fs::create_dir_all(&dir).and_then(|()| fs::write(&path, &data[..]));
            match saved {
                Ok(()) => self.files.push(path),
                Err(_) => kept.push(attachment),
            }
        }
        self.attachments = kept;
        self
    }

    pub(crate) fn blocks(&self) -> Vec<Value> {
        let mut text = self.text.clone();
        if !self.files.is_empty() {
            text.push_str(tr(
                "\n\n附件（这台电脑上的文件）：",
                "\n\nAttached files on this computer:",
            ));
            for file in &self.files {
                text.push_str(&format!("\n- {}", file.display()));
            }
        }
        // 斜杠命令要求文字在最前面。
        let mut blocks = vec![json!({"type": "text", "text": text.trim_start()})];
        for attachment in &self.attachments {
            let file = |content: &str| {
                json!({
                    "type": "text",
                    "text": format!("<file name={:?}>\n{content}\n</file>", attachment.name),
                })
            };
            blocks.push(match &attachment.content {
                AttachmentContent::Image(kind, data) => json!({
                    "type": "image",
                    "mimeType": kind.mime(),
                    "data": BASE64_STANDARD.encode(data),
                }),
                AttachmentContent::Text(content) | AttachmentContent::Figure(content) => {
                    file(content)
                }
                AttachmentContent::Document(document) => file(&document.text),
            });
        }
        blocks
    }
}

/// 一个命令或技能。用法是把 [`SlashCommand::prefix`] 写在消息最前面。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashCommand {
    /// 不带斜杠。技能可能以 `$` 开头。
    pub name: String,
    pub description: String,
    /// 后面要跟什么内容。为空表示不需要。
    pub hint: String,
}

impl SlashCommand {
    /// Codex 的技能直接写 `$名字`，其余都以斜杠开头。
    pub fn prefix(&self) -> String {
        if self.is_skill() {
            self.name.clone()
        } else {
            format!("/{}", self.name)
        }
    }

    pub fn is_skill(&self) -> bool {
        self.name.starts_with('$')
    }
}

/// 智能体问用户的问题，可以一次问几个。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionRequest {
    /// 回答时原样传回。
    pub key: u64,
    pub message: String,
    pub fields: Vec<QuestionField>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionField {
    id: String,
    pub title: String,
    pub description: String,
    pub choices: Vec<QuestionChoice>,
    /// 可以选几个。
    pub multiple: bool,
    /// 能不能自己写。没有选项时只能写。
    pub free_text: bool,
    kind: FieldKind,
    /// 自己写的内容放在哪个字段。
    note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FieldKind {
    Text,
    Boolean,
    Number,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionChoice {
    pub value: String,
    pub label: String,
    pub description: String,
}

/// 对一个问题的回答，与 [`QuestionRequest::fields`] 一一对应。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FieldAnswer {
    pub selected: Vec<String>,
    pub text: String,
}

impl FieldAnswer {
    pub fn is_empty(&self) -> bool {
        self.selected.is_empty() && self.text.trim().is_empty()
    }
}

impl QuestionField {
    fn write(&self, answer: &FieldAnswer, content: &mut Map<String, Value>) {
        let text = answer.text.trim();
        if let Some(note) = self.note.as_ref().filter(|_| !text.is_empty()) {
            content.insert(note.clone(), text.into());
        }
        let value = match (self.kind, self.choices.is_empty()) {
            (_, false) if answer.selected.is_empty() => return,
            (FieldKind::Boolean, _) => (answer.selected[0] == "true").into(),
            (_, false) if self.multiple => answer.selected.clone().into(),
            (_, false) => answer.selected[0].clone().into(),
            (_, true) if text.is_empty() => return,
            (FieldKind::Number, true) => match (text.parse::<i64>(), text.parse::<f64>()) {
                (Ok(number), _) => number.into(),
                (_, Ok(number)) => number.into(),
                _ => text.into(),
            },
            (_, true) => text.into(),
        };
        content.insert(self.id.clone(), value);
    }
}

/// 回答提问的内容。`None` 表示跳过。
pub(crate) fn question_reply(fields: &[QuestionField], answers: Option<Vec<FieldAnswer>>) -> Value {
    let Some(answers) = answers else {
        return json!({"action": "decline"});
    };
    let mut content = Map::new();
    for (field, answer) in fields.iter().zip(&answers) {
        field.write(answer, &mut content);
    }
    json!({"action": "accept", "content": content})
}

/// 把表单请求整理成问题。不是表单或没有问题时返回 `None`。
pub fn question_request(key: u64, params: &Value) -> Option<QuestionRequest> {
    if params["mode"] != "form" {
        return None;
    }
    let mut fields: Vec<QuestionField> = Vec::new();
    for (id, schema) in params["requestedSchema"]["properties"].as_object()? {
        let list = [&schema["oneOf"], &schema["items"]["anyOf"]]
            .into_iter()
            .find_map(Value::as_array);
        let plain = [&schema["enum"], &schema["items"]["enum"]]
            .into_iter()
            .find_map(Value::as_array);
        let kind = match schema["type"].as_str() {
            Some("boolean") => FieldKind::Boolean,
            Some("number" | "integer") => FieldKind::Number,
            _ => FieldKind::Text,
        };
        let choice = |value: String, label: String, description: String| QuestionChoice {
            value,
            label,
            description,
        };
        let choices: Vec<_> = match (list, plain) {
            _ if kind == FieldKind::Boolean => vec![
                choice("true".into(), tr("是", "Yes").into(), String::new()),
                choice("false".into(), tr("否", "No").into(), String::new()),
            ],
            (Some(list), _) => list
                .iter()
                .map(|item| {
                    let value = text(&item["const"]);
                    let label = item["title"].as_str().unwrap_or(&value).to_string();
                    choice(value, label, text(&item["description"]))
                })
                .collect(),
            (None, Some(plain)) => plain
                .iter()
                .map(|item| choice(text(item), text(item), String::new()))
                .collect(),
            _ => Vec::new(),
        };
        // 两个适配器都把“自己写”放在单独的字段里，编号以所属问题的编号开头。
        let owner = fields
            .iter_mut()
            .find(|f| !f.choices.is_empty() && id.starts_with(&format!("{}_", f.id)));
        if let (true, Some(owner)) = (choices.is_empty() && kind == FieldKind::Text, owner) {
            owner.note = Some(id.clone());
            owner.free_text = true;
            continue;
        }
        fields.push(QuestionField {
            id: id.clone(),
            title: text(&schema["title"]),
            description: text(&schema["description"]),
            free_text: choices.is_empty(),
            multiple: schema["type"] == "array",
            choices,
            kind,
            note: None,
        });
    }
    (!fields.is_empty()).then(|| QuestionRequest {
        key,
        message: text(&params["message"]),
        fields,
    })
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
            "elicitation": { "form": {} },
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
        "usage_update" => AgentEvent::Usage {
            used: update["used"].as_u64()?,
            size: update["size"].as_u64().filter(|size| *size > 0)?,
        },
        "available_commands_update" => AgentEvent::Commands(
            update["availableCommands"]
                .as_array()?
                .iter()
                .map(|command| SlashCommand {
                    name: text(&command["name"]),
                    description: text(&command["description"]),
                    hint: text(&command["input"]["hint"]),
                })
                .filter(|command| !command.name.is_empty())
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
    let input = &value["rawInput"];
    let first = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| input[*key].as_str())
            .filter(|text| !text.trim().is_empty())
            .map(str::to_string)
    };
    let paths: Vec<_> = value["locations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|location| location["path"].as_str().map(Into::into))
        .collect();
    Some(ToolUpdate {
        id: value["toolCallId"].as_str()?.into(),
        title: value["title"].as_str().map(Into::into),
        kind: ToolKind::deserialize(&value["kind"]).ok(),
        status: ToolStatus::deserialize(&value["status"]).ok(),
        command: first(&["command"]),
        note: first(&["description", "command_description"]),
        paths: (!paths.is_empty()).then_some(paths),
        target: first(&["pattern", "query", "url"]),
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
        assert_eq!(
            session_update(&json!({"sessionUpdate": "usage_update", "used": 5, "size": 10})),
            Some(AgentEvent::Usage { used: 5, size: 10 })
        );
    }

    #[test]
    fn reads_what_a_step_is_about() {
        let update = json!({"sessionUpdate": "tool_call", "toolCallId": "t", "kind": "switch_mode",
            "locations": [{"path": "/w/a"}],
            "rawInput": {"command": "ls", "description": "列出文件", "pattern": "x"}});
        let Some(AgentEvent::Tool(tool)) = session_update(&update) else {
            panic!("应是工具调用");
        };
        assert_eq!(tool.kind, Some(ToolKind::SwitchMode));
        assert_eq!(tool.paths, Some(vec!["/w/a".to_string()]));
        assert_eq!(tool.note.as_deref(), Some("列出文件"));
        assert_eq!(tool.target.as_deref(), Some("x"));
    }

    #[test]
    fn images_can_be_sent_as_files() {
        let image = Attachment::from_bytes("a.png", b"\x89PNG\r\n\x1a\nfile".to_vec()).unwrap();
        let prompt = Prompt {
            attachments: vec![image],
            ..Default::default()
        };
        let prompt = prompt.images_as_files();
        assert!(prompt.attachments.is_empty());
        assert_eq!(prompt.files[0].extension().unwrap(), "png");
        assert!(prompt.files[0].is_file());
    }

    #[test]
    fn sends_files_as_paths_and_images_as_data() {
        let prompt = Prompt {
            text: "看".into(),
            attachments: vec![
                Attachment::from_bytes("a.png", b"\x89PNG\r\n\x1a\n".to_vec()).unwrap(),
                Attachment::from_bytes("b.txt", b"hi".to_vec()).unwrap(),
            ],
            files: vec!["/w/报告.pdf".into()],
        };
        let blocks = prompt.blocks();
        assert!(
            blocks[0]["text"]
                .as_str()
                .unwrap()
                .ends_with("- /w/报告.pdf")
        );
        assert_eq!(blocks[1]["mimeType"], "image/png");
        assert!(blocks[2]["text"].as_str().unwrap().contains("hi"));
    }

    #[test]
    fn questions_keep_the_typed_answer_with_its_choices() {
        let params = json!({"mode": "form", "message": "？", "requestedSchema": {"properties": {
            "question_0": {"type": "string", "title": "颜色",
                "oneOf": [{"const": "红", "title": "红"}, {"const": "蓝", "title": "蓝"}]},
            "question_0_custom": {"type": "string", "title": "Other"},
            "question_1": {"type": "array", "items": {"anyOf": [{"const": "a"}, {"const": "b"}]}},
            "sure": {"type": "boolean"}, "total": {"type": "integer"}}}});
        let request = question_request(1, &params).unwrap();
        assert_eq!(request.fields.len(), 4);
        assert!(request.fields[0].free_text && request.fields[1].multiple);
        let answer = |selected: &[&str], text: &str| FieldAnswer {
            selected: selected.iter().map(|s| s.to_string()).collect(),
            text: text.into(),
        };
        let answers = vec![
            answer(&[], "绿"),
            answer(&["a", "b"], ""),
            answer(&["false"], ""),
            answer(&[], "3"),
        ];
        assert_eq!(
            question_reply(&request.fields, Some(answers))["content"],
            json!({"question_0_custom": "绿", "question_1": ["a", "b"],
                "sure": false, "total": 3})
        );
        assert_eq!(question_reply(&request.fields, None)["action"], "decline");
        assert_eq!(question_request(1, &json!({"mode": "url"})), None);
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
