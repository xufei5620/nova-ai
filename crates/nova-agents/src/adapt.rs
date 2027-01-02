//! Grok Build 和 DeepSeek 与标准 ACP 不同的地方，在这里换成标准消息，客户端和界面不用区分。
//!
//! 这两家都没有“权限方式”选项。程序一律以每次询问的方式启动（见 `guard.rs`），
//! 要不要自动同意由 Nova 在这里决定。

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Component, Path, PathBuf},
};

use nova_core::tr;
use serde_json::{Map, Value, json};

use crate::{AgentKind, ConfigChoice, ConfigOption};

/// 比这大的文件不读出来做对比。
const MAX_COMPARED: u64 = 1024 * 1024;
/// 沙箱拒绝时，DeepSeek 写给模型看的说明都以它开头。
const SANDBOX_NOTE: &str = "[sandbox: ";

pub(crate) struct Adapter {
    kind: AgentKind,
    cwd: PathBuf,
    mode: Mode,
    /// DeepSeek 正在做的步骤。它的审批消息只有编号，内容要从这里补上。
    calls: HashMap<String, Value>,
    /// 等待回答的提问：消息编号和各个问题的原文。
    questions: HashMap<String, Vec<String>>,
    /// 等待确认的计划的消息编号。
    plans: Vec<String>,
    /// 有专门界面、不单独显示的步骤。完成时的消息只有编号，要靠它认出来。
    separate: HashSet<String>,
    /// Grok 存放计划的文件，写它不算改用户的文件。
    plan_file: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Ask,
    AcceptEdits,
    Unrestricted,
}

impl Mode {
    const ALL: [Self; 3] = [Self::Ask, Self::AcceptEdits, Self::Unrestricted];

    fn value(self) -> &'static str {
        match self {
            Self::Ask => "default",
            Self::AcceptEdits => "acceptEdits",
            Self::Unrestricted => "bypassPermissions",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Ask => "Always ask",
            Self::AcceptEdits => "Accept edits",
            Self::Unrestricted => "Bypass permissions",
        }
    }
}

impl Adapter {
    pub fn new(kind: AgentKind, cwd: &Path) -> Self {
        Self {
            kind,
            cwd: cwd.to_path_buf(),
            mode: Mode::Ask,
            calls: HashMap::new(),
            questions: HashMap::new(),
            plans: Vec::new(),
            separate: HashSet::new(),
            plan_file: None,
        }
    }

    /// 权限方式由 Nova 管理，程序自己没有这个选项。
    pub fn owns_mode(&self) -> bool {
        matches!(self.kind, AgentKind::Grok | AgentKind::DeepSeek)
    }

    /// 切换权限方式。不认识的值不改。
    pub fn set_mode(&mut self, value: &str) {
        if let Some(mode) = Mode::ALL.into_iter().find(|mode| mode.value() == value) {
            self.mode = mode;
        }
    }

    /// 给程序报告的选项补上权限方式。
    pub fn options(&self, mut options: Vec<ConfigOption>) -> Vec<ConfigOption> {
        if self.owns_mode() {
            options.retain(|option| option.category != "mode");
            options.insert(
                0,
                ConfigOption {
                    id: "mode".into(),
                    name: "Mode".into(),
                    category: "mode".into(),
                    current: self.mode.value().into(),
                    choices: Mode::ALL
                        .into_iter()
                        .map(|mode| ConfigChoice {
                            value: mode.value().into(),
                            name: mode.name().into(),
                            description: String::new(),
                        })
                        .collect(),
                },
            );
        }
        options
    }

    /// 打开会话的参数。
    pub fn session(&self, mut params: Value) -> Value {
        if self.kind == AgentKind::Grok {
            // 用户在 Grok 里打开过“全部自动同意”时，这个会话不跟着用。
            params["_meta"] = json!({"yoloMode": false, "autoMode": false});
        }
        params
    }

    /// 把收到的消息换成标准的写法。`None` 表示不用处理。
    pub fn incoming(&mut self, message: Value) -> Option<Value> {
        match self.kind {
            AgentKind::Claude | AgentKind::Codex => Some(message),
            AgentKind::Grok => self.grok(message),
            AgentKind::DeepSeek => self.deepseek(message),
        }
    }

    /// 按选定的权限方式，不用问用户就同意的操作。返回要选的那一项。
    pub fn approve(&self, params: &Value) -> Option<String> {
        if !self.owns_mode() {
            return None;
        }
        let call = &params["toolCall"];
        if call["kind"] == "switch_mode" {
            return None;
        }
        let paths = edited_paths(call);
        let plan = self.plan_file.as_deref();
        let allowed = match self.mode {
            _ if !paths.is_empty() && paths.iter().all(|path| Some(path.as_path()) == plan) => true,
            Mode::Ask => false,
            Mode::AcceptEdits => {
                !paths.is_empty() && paths.iter().all(|path| is_inside(path, &self.cwd))
            }
            Mode::Unrestricted => true,
        };
        params["options"]
            .as_array()?
            .iter()
            .find(|option| allowed && option["kind"] == "allow_once")
            .and_then(|option| option["optionId"].as_str())
            .map(Into::into)
    }

    /// 把回答换成对方要的写法。
    pub fn outgoing(&mut self, id: &Value, result: Value) -> Value {
        let key = id.to_string();
        if let Some(index) = self.plans.iter().position(|plan| *plan == key) {
            self.plans.remove(index);
            let approved = result["outcome"]["optionId"] == "approve";
            return json!({"outcome": if approved { "approved" } else { "cancelled" }});
        }
        let Some(questions) = self.questions.remove(&key) else {
            return result;
        };
        if result["action"] != "accept" {
            return json!({"outcome": "cancelled"});
        }
        let mut answers = Map::new();
        for (index, question) in questions.into_iter().enumerate() {
            let content = |suffix: &str| match &result["content"][format!("q{index:02}{suffix}")] {
                Value::Array(many) => many.clone(),
                Value::Null => Vec::new(),
                one => vec![one.clone()],
            };
            let chosen = [content(""), content("_other")].concat();
            if !chosen.is_empty() {
                answers.insert(question, chosen.into());
            }
        }
        json!({"outcome": "accepted", "answers": answers})
    }

    fn grok(&mut self, mut message: Value) -> Option<Value> {
        match message["method"].as_str() {
            Some("_x.ai/ask_user_question") => Some(self.ask_question(message)),
            Some("_x.ai/exit_plan_mode") => {
                self.plans.push(message["id"].to_string());
                let params = &message["params"];
                // 确认的结果要显示在这一步上，所以从现在起它是普通的步骤。
                let id = params["toolCallId"].as_str().unwrap_or_default();
                self.separate.remove(id);
                let plan = json!({"type": "text", "text": params["planContent"]});
                let option = |id, kind| json!({"optionId": id, "name": "", "kind": kind});
                Some(json!({
                    "jsonrpc": "2.0", "id": message["id"], "method": "session/request_permission",
                    "params": {
                        "sessionId": params["sessionId"],
                        "toolCall": {
                            "toolCallId": params["toolCallId"], "kind": "switch_mode",
                            "title": "", "content": [{"type": "content", "content": plan}],
                        },
                        "options": [option("approve", "allow_once"), option("keep", "reject_once")],
                    },
                }))
            }
            Some("session/update") => {
                let update = &mut message["params"]["update"];
                if let Some(commands) = update["availableCommands"].as_array_mut() {
                    // 权限方式由 Nova 管，用这个命令也不会真的放行。
                    commands.retain(|command| command["name"] != "always-approve");
                }
                if let Some(path) = update["rawOutput"]["Entered"]["plan_file_path"].as_str() {
                    self.plan_file = Some(path.into());
                }
                // 写给模型看的计划文件位置，不用显示。
                if matches!(
                    update["title"].as_str(),
                    Some("Plan mode entered" | "Plan mode exited")
                ) {
                    update["title"] = Value::Null;
                    update["content"] = Value::Null;
                }
                self.grok_call(update).then_some(message)
            }
            Some("session/request_permission") => {
                let params = &mut message["params"];
                self.grok_call(&mut params["toolCall"]);
                keep_one_time_choices(&mut params["options"]);
                Some(message)
            }
            Some(_) => Some(message),
            None => {
                // 填密钥的方式要在 Grok 的设置文件里完成，这里点了也没有用。
                if let Some(methods) = message["result"]["authMethods"].as_array_mut() {
                    methods.retain(|method| method["id"] != "xai.api_key");
                }
                Some(message)
            }
        }
    }

    /// 整理 Grok 的一个步骤。返回 `false` 表示不单独显示，因为有专门的界面。
    fn grok_call(&mut self, call: &mut Value) -> bool {
        let Some(id) = call["toolCallId"].as_str() else {
            return true;
        };
        if self.separate.contains(id) {
            return false;
        }
        let tool = call["_meta"]["x.ai/tool"]["name"].as_str();
        let separate = [
            "todo_write",
            "ask_user_question",
            "enter_plan_mode",
            "exit_plan_mode",
        ];
        if tool.is_some_and(|tool| separate.contains(&tool)) {
            self.separate.insert(id.into());
            return false;
        }
        // 询问由 Nova 附带的规则触发时，标题后面会带上规则的名字。
        if let Some(title) = call["title"].as_str()
            && let Some((title, _)) = title.split_once(" — hook '")
        {
            call["title"] = title.into();
        }
        if call["kind"] == "execute" && call["status"].is_null() {
            // 这时的内容是命令的说明，不是输出。
            call["content"] = Value::Null;
        }
        for item in call["content"].as_array_mut().into_iter().flatten() {
            if item["oldText"] == "" {
                item["oldText"] = Value::Null;
            }
        }
        let path = call["rawInput"]["file_path"].as_str();
        if let (true, Some(path)) = (call["locations"].is_null(), path) {
            call["locations"] = json!([{"path": path}]);
        }
        absolute_paths(call, &self.cwd);
        true
    }

    /// 把 Grok 的提问换成标准表单。
    fn ask_question(&mut self, message: Value) -> Value {
        let mut properties = Map::new();
        let mut questions = Vec::new();
        let list = message["params"]["questions"].as_array();
        for (index, item) in list.into_iter().flatten().enumerate() {
            let choices: Vec<_> = item["options"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|option| {
                    json!({"const": option["label"], "title": option["label"],
                        "description": option["description"]})
                })
                .collect();
            let title = &item["question"];
            let field = if item["multiSelect"] == true {
                json!({"type": "array", "title": title, "items": {"anyOf": choices}})
            } else {
                json!({"type": "string", "title": title, "oneOf": choices})
            };
            properties.insert(format!("q{index:02}"), field);
            properties.insert(format!("q{index:02}_other"), json!({"type": "string"}));
            questions.push(title.as_str().unwrap_or_default().to_string());
        }
        // 只有一个短问题时，界面显示的是这一句，不是字段的标题。
        let heading = questions.first().cloned();
        self.questions.insert(message["id"].to_string(), questions);
        json!({
            "jsonrpc": "2.0", "id": message["id"], "method": "elicitation/create",
            "params": {"mode": "form", "message": heading, "requestedSchema": {"properties": properties}},
        })
    }

    fn deepseek(&mut self, mut message: Value) -> Option<Value> {
        match message["method"].as_str() {
            Some("session/update") => {
                let update = &mut message["params"]["update"];
                match update["sessionUpdate"].as_str() {
                    Some("tool_call") => *update = self.deepseek_call(update)?,
                    Some("tool_call_update") => self.deepseek_result(update)?,
                    _ => {}
                }
            }
            Some("session/request_permission") => {
                let params = &mut message["params"];
                let id = params["toolCall"]["toolCallId"].as_str().unwrap_or("");
                if let Some(call) = self.calls.get(id) {
                    params["toolCall"] = call.clone();
                }
                keep_one_time_choices(&mut params["options"]);
            }
            _ => {}
        }
        Some(message)
    }

    /// DeepSeek 只给工具名和参数，在这里补上种类、文件和改动。
    fn deepseek_call(&mut self, call: &Value) -> Option<Value> {
        let input = &call["rawInput"];
        let name = call["title"].as_str()?;
        if name == "todo_write" {
            return Some(json!({"sessionUpdate": "plan", "entries": input["todos"]}));
        }
        let mut call = call.clone();
        let path = input["file_path"].as_str();
        let (kind, content) = match name {
            "read" | "read_image" => ("read", json!([])),
            "write" => {
                let path = path?;
                let old = existing_text(&self.cwd.join(path));
                let new = &input["content"];
                (
                    "edit",
                    json!([{"type": "diff", "path": path, "oldText": old, "newText": new}]),
                )
            }
            "edit" => (
                "edit",
                json!([{"type": "diff", "path": path?,
                    "oldText": input["old_string"], "newText": input["new_string"]}]),
            ),
            "apply_patch" => {
                let patch = input["input"].as_str()?;
                match patch_changes(patch) {
                    Some(changes) => ("edit", changes),
                    // 看不懂就不能断定只改了哪些文件，把原文给用户看。
                    None => {
                        call["rawInput"]["command"] = patch.into();
                        ("other", json!([]))
                    }
                }
            }
            "bash" | "pwsh" => ("execute", json!([])),
            "glob" | "grep" => ("search", json!([])),
            "web_fetch" => ("fetch", json!([])),
            "web_search" => {
                let queries = input["queries"].as_array().into_iter().flatten();
                let queries: Vec<_> = queries.filter_map(Value::as_str).collect();
                let queries = queries.join(", ");
                call["rawInput"]["query"] = queries.into();
                ("fetch", json!([]))
            }
            _ => {
                if let Some(text) = input["description"].as_str() {
                    call["title"] = text.into();
                }
                ("other", json!([]))
            }
        };
        call["kind"] = kind.into();
        if let Some(path) = path {
            call["locations"] = json!([{"path": path}]);
        } else if name == "apply_patch" {
            let paths = content.as_array().into_iter().flatten();
            let paths = paths.map(|change| json!({"path": change["path"]}));
            call["locations"] = paths.collect();
        }
        call["content"] = content;
        absolute_paths(&mut call, &self.cwd);
        let id = call["toolCallId"].as_str()?.to_string();
        self.calls.insert(id, call.clone());
        Some(call)
    }

    fn deepseek_result(&mut self, update: &mut Value) -> Option<()> {
        if !matches!(update["status"].as_str(), Some("completed" | "failed")) {
            return Some(());
        }
        // 没有记录的是已经换成计划的那一种。
        let call = self.calls.remove(update["toolCallId"].as_str()?)?;
        let mut output = String::new();
        for item in update["content"].as_array().into_iter().flatten() {
            output.push_str(item["content"]["text"].as_str().unwrap_or_default());
            output.push('\n');
        }
        let denied = output.contains("[sandbox: escalation available");
        if call["kind"] == "edit" && update["status"] == "completed" {
            // 改好的结果是写给模型看的套话，改动本身已经显示了。
            output.clear();
        }
        if denied {
            let lines = output
                .lines()
                .filter(|line| !line.trim_start_matches("Error: ").starts_with(SANDBOX_NOTE));
            output = lines.collect::<Vec<_>>().join("\n");
            output.push_str(tr(
                "\n这一步会改动电脑，先拦下了。它需要的话会再来问你。",
                "\nThis step would change your computer, so it was held back. It will ask you if it needs to.",
            ));
            // 没有真的改动。
            update["status"] = "failed".into();
        }
        update["content"] =
            json!([{"type": "content", "content": {"type": "text", "text": output.trim()}}]);
        Some(())
    }
}

/// “始终允许”会被程序自己记住，而 Nova 仍然每次都问，留着只会误导。
fn keep_one_time_choices(options: &mut Value) {
    if let Some(options) = options.as_array_mut() {
        options
            .retain(|option| matches!(option["kind"].as_str(), Some("allow_once" | "reject_once")));
    }
}

fn absolute_paths(call: &mut Value, cwd: &Path) {
    for list in ["locations", "content"] {
        for item in call[list].as_array_mut().into_iter().flatten() {
            if let Some(path) = item["path"].as_str() {
                item["path"] = cwd.join(path).to_string_lossy().into();
            }
        }
    }
}

/// 一次修改涉及的全部文件。不是改文件，或说不清改哪些文件时为空。
fn edited_paths(call: &Value) -> Vec<PathBuf> {
    if call["kind"] != "edit" {
        return Vec::new();
    }
    ["locations", "content"]
        .into_iter()
        .flat_map(|list| call[list].as_array().into_iter().flatten())
        .filter_map(|item| item["path"].as_str().map(PathBuf::from))
        .collect()
}

/// 是不是工作文件夹里的普通文件。以点开头的文件和文件夹常常是设置，改了会影响别的程序，不算在内。
fn is_inside(path: &Path, cwd: &Path) -> bool {
    let Ok(rest) = path.strip_prefix(cwd) else {
        return false;
    };
    let plain = |part: Component| match part {
        Component::Normal(name) => {
            let name = name.to_string_lossy();
            // Windows 上冒号可以指向文件的隐藏数据流。
            !name.starts_with('.') && !name.contains(':')
        }
        _ => false,
    };
    if rest.as_os_str().is_empty() || !rest.components().all(plain) {
        return false;
    }
    // 中间可能有指向外面的链接，以真实位置为准。
    let real = path
        .ancestors()
        .find(|path| path.symlink_metadata().is_ok())
        .and_then(|path| path.canonicalize().ok());
    matches!((real, cwd.canonicalize()), (Some(real), Ok(cwd)) if real.starts_with(&cwd))
}

/// 文件原来的内容。文件不存在时为 `None`，太大或不是文字时按空的算。
fn existing_text(path: &Path) -> Option<String> {
    let file = fs::metadata(path).ok()?;
    let text =
        (file.is_file() && file.len() <= MAX_COMPARED).then(|| fs::read_to_string(path).ok());
    Some(text.flatten().unwrap_or_default())
}

/// 把 `*** Begin Patch` 格式的补丁拆成各个文件的前后内容。有不认识的标记时返回 `None`。
fn patch_changes(patch: &str) -> Option<Value> {
    let mut changes: Vec<(String, Option<String>, String)> = Vec::new();
    for line in patch.lines() {
        let file = |prefix: &str| {
            line.strip_prefix(prefix)
                .map(|path| path.trim().to_string())
        };
        if let Some(path) = file("*** Add File: ") {
            changes.push((path, None, String::new()));
        } else if let Some(path) = file("*** Update File: ").or_else(|| file("*** Delete File: ")) {
            changes.push((path, Some(String::new()), String::new()));
        } else if let Some(path) = file("*** Move to: ") {
            changes.push((path, None, String::new()));
        } else if line.trim_start().starts_with("***") {
            let known = ["*** Begin Patch", "*** End Patch", "*** End of File"];
            if !known.contains(&line.trim()) {
                return None;
            }
        } else if let Some((_, old, new)) = changes.last_mut() {
            let add = |text: &mut String| {
                text.push_str(line.get(1..).unwrap_or_default());
                text.push('\n');
            };
            match (line.as_bytes().first(), old) {
                (Some(b'+'), _) => add(new),
                (Some(b'-'), Some(old)) => add(old),
                (Some(b' ') | None, Some(old)) => {
                    add(old);
                    add(new);
                }
                _ => {}
            }
        }
    }
    let changes = changes.into_iter()
        .map(|(path, old, new)| json!({"type": "diff", "path": path, "oldText": old, "newText": new}))
        .collect();
    Some(changes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nova-adapt-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ask(call: Value) -> Value {
        json!({"id": 1, "method": "session/request_permission", "params": {
            "toolCall": call, "options": [
                {"optionId": "always", "name": "Always", "kind": "allow_always"},
                {"optionId": "once", "name": "Yes", "kind": "allow_once"},
                {"optionId": "no", "name": "No", "kind": "reject_once"}]}})
    }

    fn update(update: Value) -> Value {
        json!({"method": "session/update", "params": {"update": update}})
    }

    fn grok_edit(path: &Path) -> Value {
        ask(json!({"toolCallId": "t", "kind": "edit",
            "title": "Edit `a` — hook 'plugin/x' asks for confirmation",
            "rawInput": {"file_path": path}}))
    }

    #[test]
    fn standard_tools_are_left_alone() {
        let mut adapter = Adapter::new(AgentKind::Claude, Path::new("/w"));
        let message = grok_edit(Path::new("/w/a"));
        assert_eq!(adapter.incoming(message.clone()), Some(message.clone()));
        adapter.set_mode("bypassPermissions");
        assert_eq!(adapter.approve(&message["params"]), None);
        assert!(adapter.options(Vec::new()).is_empty());
    }

    #[test]
    fn asks_every_time_unless_told_otherwise() {
        let cwd = temp("modes");
        let mut adapter = Adapter::new(AgentKind::Grok, &cwd);
        let edit = adapter.incoming(grok_edit(&cwd.join("a.rs"))).unwrap();
        let run = ask(json!({"toolCallId": "r", "kind": "execute", "title": "rm"}));
        let params = &edit["params"];
        assert_eq!(params["toolCall"]["title"], "Edit `a`");
        // “始终允许”不给选。
        assert_eq!(params["options"].as_array().unwrap().len(), 2);

        assert_eq!(adapter.options(Vec::new())[0].current, "default");
        assert_eq!(adapter.approve(params), None);
        assert_eq!(adapter.approve(&run["params"]), None);

        adapter.set_mode("acceptEdits");
        assert_eq!(adapter.approve(params).as_deref(), Some("once"));
        assert_eq!(adapter.approve(&run["params"]), None);
        for outside in ["../a.rs", ".git/hooks/pre-commit", "sub/../../a.rs"] {
            let edit = adapter.incoming(grok_edit(&cwd.join(outside))).unwrap();
            assert_eq!(adapter.approve(&edit["params"]), None, "{outside}");
        }

        adapter.set_mode("bypassPermissions");
        assert_eq!(adapter.approve(&run["params"]).as_deref(), Some("once"));
        adapter.set_mode("default");
        assert_eq!(adapter.approve(&run["params"]), None);
        fs::remove_dir_all(cwd).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn links_out_of_the_folder_are_not_inside() {
        let (cwd, outside) = (temp("link"), temp("outside"));
        std::os::unix::fs::symlink(&outside, cwd.join("link")).unwrap();
        assert!(!is_inside(&cwd.join("link/a"), &cwd));
        assert!(is_inside(&cwd.join("new/a"), &cwd));
        fs::remove_dir_all(cwd).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn grok_questions_become_forms() {
        let mut adapter = Adapter::new(AgentKind::Grok, Path::new("/w"));
        let message = json!({"id": 5, "method": "_x.ai/ask_user_question", "params": {"questions": [
            {"question": "颜色？", "options": [{"label": "红", "description": "暖"}]},
            {"question": "功能？", "multiSelect": true,
             "options": [{"label": "甲", "description": ""}]}]}});
        let form = adapter.incoming(message.clone()).unwrap();
        let request = crate::question_request(1, &form["params"]).unwrap();
        assert_eq!(request.message, "颜色？");
        assert_eq!(request.fields.len(), 2);
        assert_eq!(request.fields[0].title, "颜色？");
        assert!(request.fields[0].free_text && request.fields[1].multiple);

        let accepted = json!({"action": "accept", "content":
            {"q00_other": "紫", "q01": ["甲"]}});
        assert_eq!(
            adapter.outgoing(&json!(5), accepted),
            json!({"outcome": "accepted", "answers": {"颜色？": ["紫"], "功能？": ["甲"]}})
        );
        adapter.incoming(message);
        assert_eq!(
            adapter.outgoing(&json!(5), json!({"action": "cancel"})),
            json!({"outcome": "cancelled"})
        );
    }

    #[test]
    fn grok_plans_wait_for_the_user_in_every_mode() {
        let mut adapter = Adapter::new(AgentKind::Grok, Path::new("/w"));
        adapter.set_mode("bypassPermissions");
        let plan = json!({"id": 3, "method": "_x.ai/exit_plan_mode",
            "params": {"toolCallId": "p", "planContent": "# 计划"}});
        let message = adapter.incoming(plan).unwrap();
        assert_eq!(adapter.approve(&message["params"]), None);
        let answer = json!({"outcome": {"outcome": "selected", "optionId": "approve"}});
        assert_eq!(
            adapter.outgoing(&json!(3), answer.clone()),
            json!({"outcome": "approved"})
        );
        // 其他审批的回答原样发出。
        assert_eq!(adapter.outgoing(&json!(3), answer.clone()), answer);
    }

    #[test]
    fn deepseek_approvals_show_what_will_change() {
        let cwd = temp("deepseek");
        fs::write(cwd.join("a"), "旧").unwrap();
        let mut adapter = Adapter::new(AgentKind::DeepSeek, &cwd);
        let call = json!({"sessionUpdate": "tool_call", "toolCallId": "t", "title": "write",
            "kind": "other", "rawInput": {"file_path": "a", "content": "新"}});
        adapter.incoming(update(call.clone())).unwrap();
        let message = adapter.incoming(ask(json!({"toolCallId": "t"}))).unwrap();
        let call_shown = &message["params"]["toolCall"];
        assert_eq!(call_shown["kind"], "edit");
        assert_eq!(call_shown["content"][0]["oldText"], "旧");
        assert_eq!(call_shown["content"][0]["newText"], "新");
        adapter.set_mode("acceptEdits");
        assert!(adapter.approve(&message["params"]).is_some());

        let text = "[stderr]\n[sandbox: file access denied under read-only mode]\n\
            [sandbox: escalation available — retry]";
        let result = json!({"sessionUpdate": "tool_call_update", "toolCallId": "t",
            "status": "completed",
            "content": [{"type": "content", "content": {"type": "text", "text": text}}]});
        let shown = adapter.incoming(update(result)).unwrap();
        let shown = &shown["params"]["update"];
        assert_eq!(shown["status"], "failed");
        assert!(!shown.to_string().contains("sandbox"));
        fs::remove_dir_all(cwd).unwrap();
    }

    #[test]
    fn deepseek_todos_are_the_plan() {
        let mut adapter = Adapter::new(AgentKind::DeepSeek, Path::new("/w"));
        let call = json!({"sessionUpdate": "tool_call", "toolCallId": "t", "title": "todo_write",
            "rawInput": {"todos": [{"content": "做", "status": "pending"}]}});
        let plan = adapter.incoming(update(call)).unwrap();
        assert_eq!(plan["params"]["update"]["sessionUpdate"], "plan");
        let done = json!({"sessionUpdate": "tool_call_update", "toolCallId": "t",
            "status": "completed"});
        assert_eq!(adapter.incoming(update(done)), None);
    }

    #[test]
    fn reads_patches() {
        let changes = patch_changes(
            "*** Begin Patch\n*** Update File: a\n@@\n x\n-旧\n+新\n*** Add File: b\n+一\n*** End Patch",
        );
        assert_eq!(
            changes.unwrap(),
            json!([
                {"type": "diff", "path": "a", "oldText": "x\n旧\n", "newText": "x\n新\n"},
                {"type": "diff", "path": "b", "oldText": null, "newText": "一\n"},
            ])
        );
        assert_eq!(patch_changes("***  Update File: /etc/hosts\n+x"), None);
    }
}
