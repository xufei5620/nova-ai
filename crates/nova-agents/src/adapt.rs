//! Grok Build、DeepSeek、WorkBuddy 和 Antigravity 与标准 ACP 不同的地方，在这里换成标准消息，客户端和界面
//! 不用区分。
//!
//! 这几家的权限方式都由 Nova 代管：前两家没有这个选项，后两家有，但
//! WorkBuddy 会被用户以前的设置绕过，Antigravity 默认改文件不询问。
//! 程序一律以每次询问的方式启动（见 `guard.rs`），
//! 要不要自动同意由 Nova 在这里决定。

use std::{
    collections::{HashMap, HashSet},
    env,
    ffi::OsString,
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
const PLAN: &str = "plan";
/// WorkBuddy 放工具原名和原始结果的字段。
const TOOL_NAME: &str = "codebuddy.ai/toolName";
const RESPONSE: &str = "codebuddy.ai/rawResponse";

pub(crate) struct Adapter {
    kind: AgentKind,
    cwd: PathBuf,
    mode: Mode,
    /// 正在只做计划（WorkBuddy 和 Antigravity 有这种方式），这时不自动同意任何操作。
    planning: bool,
    /// 正在做的步骤。DeepSeek 和 WorkBuddy 的审批消息只有编号，内容要从这里补上。
    calls: HashMap<String, Value>,
    /// 等待回答的提问，按消息编号存放。
    questions: HashMap<String, Asked>,
    /// 要赶在下一条回答之前发出的请求：方法和参数。
    requests: Vec<(&'static str, Value)>,
    /// 等待确认的计划的消息编号。
    plans: Vec<String>,
    /// 有专门界面、不单独显示的步骤。完成时的消息只有编号，要靠它认出来。
    separate: HashSet<String>,
    /// Grok 存放计划的文件，写它不算改用户的文件。
    plan_file: Option<PathBuf>,
    /// Antigravity 存放计划和笔记的文件夹，写它不算改用户的文件。
    notes: Option<PathBuf>,
}

/// 会离开 Nova 的会话、另开后台或远程控制，或只对终端界面有用的命令。后台会话不带 `guard.rs` 的
/// 规则，可以不经询问改文件，所以菜单里不列，手动输入也不发。
const WORKBUDDY_OUTSIDE: [&str; 22] = [
    "agent-mode",
    "background",
    "bg",
    "branch",
    "btw",
    "clear",
    "copy",
    "debug",
    "delegate",
    "fork",
    "fork-bg",
    "gateway",
    "keybindings",
    "login",
    "logout",
    "multitask",
    "new",
    "reload-plugins",
    "remote-control",
    "statusline",
    "tool-mode",
    "web",
];

struct Asked {
    /// 各个问题的原文。
    questions: Vec<String>,
    session: Value,
    call: Value,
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
            planning: false,
            calls: HashMap::new(),
            questions: HashMap::new(),
            requests: Vec::new(),
            plans: Vec::new(),
            separate: HashSet::new(),
            plan_file: None,
            notes: None,
        }
    }

    /// 启动参数里有它自己的文件夹时记下来。
    pub fn with_arguments(mut self, args: &[OsString]) -> Self {
        let place = args.iter().position(|arg| arg == "--gemini-dir");
        let home = place.and_then(|place| args.get(place + 1));
        self.notes = home.map(|home| Path::new(home).join("antigravity-cli").join("brain"));
        self
    }

    /// 权限方式由 Nova 管理。
    pub fn owns_mode(&self) -> bool {
        !matches!(self.kind, AgentKind::Claude | AgentKind::Codex)
    }

    /// 自己有“只做计划”的方式，其余的由 Nova 代管。
    fn can_plan(&self) -> bool {
        matches!(self.kind, AgentKind::WorkBuddy | AgentKind::Antigravity)
    }

    /// 程序自己也有权限方式，打开会话后要先切到每次询问。
    pub fn has_own_mode(&self) -> bool {
        !matches!(self.kind, AgentKind::Grok | AgentKind::DeepSeek)
    }

    /// 切换权限方式，不认识的值不改。返回程序自己也要切到的方式。
    pub fn set_mode(&mut self, value: &str) -> Option<&'static str> {
        if self.can_plan() && value == PLAN {
            return Some(PLAN);
        }
        let mode = Mode::ALL.into_iter().find(|mode| mode.value() == value)?;
        self.mode = mode;
        self.planning.then_some(Mode::Ask.value())
    }

    /// 程序自己换到了既不询问、也不是只做计划的方式，要切回去。
    pub fn strayed(&self, options: &[ConfigOption]) -> bool {
        self.can_plan()
            && options.iter().any(|option| {
                option.category == "mode"
                    && ![Mode::Ask.value(), PLAN].contains(&option.current.as_str())
            })
    }

    /// 声明 Nova 支持的扩展。
    pub fn initialize(&self, mut params: Value) -> Value {
        if self.kind == AgentKind::WorkBuddy {
            // 不声明的话，它不会向用户提问。
            params["clientCapabilities"]["_meta"]["codebuddy.ai"] = json!({"question": true});
        }
        params
    }

    /// 能不能接着以前的会话。WorkBuddy 找不到记录时不报错，会悄悄开一个空的，所以先看记录在不在。
    pub fn remembers(&self, session: &str) -> bool {
        self.kind != AgentKind::WorkBuddy
            || workbuddy_dir().is_some_and(|dir| has_record(&dir, session))
    }

    /// 不能发给程序的命令。返回命令的名字。
    pub fn refused<'a>(&self, text: &'a str) -> Option<&'a str> {
        let name = text.trim_start().strip_prefix('/')?;
        let name = name.split_whitespace().next()?;
        let outside = WORKBUDDY_OUTSIDE.contains(&name.to_lowercase().as_str());
        (self.kind == AgentKind::WorkBuddy && outside).then_some(name)
    }

    /// 取出要赶在回答之前发出的请求。
    pub fn take_requests(&mut self) -> Vec<(&'static str, Value)> {
        std::mem::take(&mut self.requests)
    }

    /// 给程序报告的选项补上权限方式。
    pub fn options(&mut self, mut options: Vec<ConfigOption>) -> Vec<ConfigOption> {
        if self.can_plan() {
            self.planning = options
                .iter()
                .any(|option| option.category == "mode" && option.current == PLAN);
            // 沙箱等选项没有合适的说明，也不影响询问，先不显示。
            options.retain(|option| ["model", "thought_level"].contains(&option.category.as_str()));
        }
        if self.owns_mode() {
            options.retain(|option| option.category != "mode");
            let plan = self.can_plan().then(|| ConfigChoice {
                value: PLAN.into(),
                name: "Plan".into(),
                description: String::new(),
            });
            options.insert(
                0,
                ConfigOption {
                    id: "mode".into(),
                    name: "Mode".into(),
                    category: "mode".into(),
                    current: if self.planning {
                        PLAN.into()
                    } else {
                        self.mode.value().into()
                    },
                    choices: Mode::ALL
                        .into_iter()
                        .map(|mode| ConfigChoice {
                            value: mode.value().into(),
                            name: mode.name().into(),
                            description: String::new(),
                        })
                        .chain(plan)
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
            AgentKind::WorkBuddy => self.workbuddy(message),
            AgentKind::Antigravity => self.antigravity(message),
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
            _ if self.kind == AgentKind::Antigravity && self.is_harmless(call) => true,
            _ if self.planning => !paths.is_empty() && paths.iter().all(|path| is_plan(path)),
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
            if self.kind == AgentKind::WorkBuddy {
                if result["outcome"]["optionId"] == "allow" {
                    // 按钮上写的是“每一步都问我”。
                    self.mode = Mode::Ask;
                }
                return result;
            }
            let approved = result["outcome"]["optionId"] == "approve";
            return json!({"outcome": if approved { "approved" } else { "cancelled" }});
        }
        let Some(asked) = self.questions.remove(&key) else {
            return result;
        };
        if self.kind == AgentKind::WorkBuddy {
            return self.workbuddy_answer(asked, &result);
        }
        if result["action"] != "accept" {
            return json!({"outcome": "cancelled"});
        }
        let mut answers = Map::new();
        for (index, question) in asked.questions.into_iter().enumerate() {
            let chosen = chosen(&result, index);
            if !chosen.is_empty() {
                answers.insert(question, chosen.into());
            }
        }
        json!({"outcome": "accepted", "answers": answers})
    }

    fn grok(&mut self, mut message: Value) -> Option<Value> {
        match message["method"].as_str() {
            Some("_x.ai/ask_user_question") => {
                let asked = message["params"]["questions"].clone();
                Some(self.ask_question(&message, &asked))
            }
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

    /// 把提问换成标准表单。
    fn ask_question(&mut self, message: &Value, asked: &Value) -> Value {
        let mut properties = Map::new();
        let mut questions = Vec::new();
        for (index, item) in asked.as_array().into_iter().flatten().enumerate() {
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
        let asked = Asked {
            questions,
            session: message["params"]["sessionId"].clone(),
            call: message["params"]["toolCall"]["toolCallId"].clone(),
        };
        self.questions.insert(message["id"].to_string(), asked);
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

    fn workbuddy(&mut self, mut message: Value) -> Option<Value> {
        match message["method"].as_str() {
            Some("session/update") => {
                let update = &mut message["params"]["update"];
                if let Some(commands) = update["availableCommands"].as_array_mut() {
                    commands.retain(|command| {
                        let name = command["name"].as_str().unwrap_or_default();
                        !WORKBUDDY_OUTSIDE.contains(&name)
                    });
                }
                let kind = update["sessionUpdate"].as_str().unwrap_or_default();
                let shown = !kind.starts_with("tool_call") || self.workbuddy_call(update);
                shown.then_some(message)
            }
            Some("session/request_permission") => self.workbuddy_permission(message),
            Some(_) => Some(message),
            None => {
                if let Some(methods) = message["result"]["authMethods"].as_array_mut() {
                    // 另外两种是腾讯内部和企业自建的，需要先填域名。
                    methods
                        .retain(|method| method["id"] == "internal" || method["id"] == "external");
                    for method in methods {
                        let name = if method["id"] == "internal" {
                            tr("用微信登录（国内版）", "WeChat (China edition)")
                        } else {
                            tr(
                                "用 Google 或 GitHub 登录（国际版）",
                                "Google or GitHub (global edition)",
                            )
                        };
                        method["name"] = name.into();
                    }
                    // 它能恢复会话，只是没有声明。
                    message["result"]["agentCapabilities"]["sessionCapabilities"]["resume"] =
                        json!({});
                }
                Some(message)
            }
        }
    }

    /// 整理 WorkBuddy 的一个步骤。返回 `false` 表示不单独显示。
    fn workbuddy_call(&mut self, call: &mut Value) -> bool {
        let Some(id) = call["toolCallId"].as_str().map(str::to_string) else {
            return true;
        };
        let tool = call["_meta"][TOOL_NAME].as_str().unwrap_or_default();
        if let Some(todos) = call["_meta"][RESPONSE]["todos"].as_array()
            && tool.starts_with("Task")
        {
            // 每次改动步骤后都会带上完整的清单。
            let entries: Vec<_> = todos
                .iter()
                .filter(|todo| todo["status"] != "deleted")
                .map(|todo| json!({"content": todo["content"], "status": todo["status"]}))
                .collect();
            *call = json!({"sessionUpdate": "plan", "entries": entries});
            return true;
        }
        let separate = tool == "EnterPlanMode"
            || tool == "AskUserQuestion"
            || (tool.starts_with("Task") && tool != "TaskStop");
        if separate {
            return false;
        }
        if tool == "ExitPlanMode" {
            // 计划在审批里显示，这里只要结果，说明是写给模型看的。
            call["content"] = Value::Null;
            call["rawOutput"] = Value::Null;
            return matches!(call["status"].as_str(), Some("completed" | "failed"));
        }
        match call["status"].as_str() {
            // 参数还没写完，这时的内容是参数的原文。
            None | Some("in_progress") if call["rawOutput"].is_null() => {
                // 还不知道种类和完整的标题，等下一条。
                return false;
            }
            Some("completed" | "failed") => {
                let known = self.calls.remove(&id);
                if known.is_some_and(|known| known["kind"] == "edit")
                    && call["status"] == "completed"
                {
                    // 写给模型看的套话，改动本身已经显示了。
                    call["content"] = Value::Null;
                    call["rawOutput"] = Value::Null;
                } else if let Some(text) = call["rawOutput"]["text"].as_str() {
                    let text = command_output(text);
                    if call["_meta"][RESPONSE]["exitCode"].as_i64().unwrap_or(0) != 0 {
                        call["status"] = "failed".into();
                    }
                    call["content"] =
                        json!([{"type": "content", "content": {"type": "text", "text": text}}]);
                }
            }
            _ => {
                if call["kind"] == "execute" {
                    // 这时的内容是命令的说明，不是输出。
                    call["content"] = Value::Null;
                }
                absolute_paths(call, &self.cwd);
                self.calls.insert(id, call.clone());
            }
        }
        true
    }

    fn workbuddy_permission(&mut self, mut message: Value) -> Option<Value> {
        let call = &message["params"]["toolCall"];
        let tool = call["_meta"][TOOL_NAME].as_str().unwrap_or_default();
        if tool == "AskUserQuestion" {
            let asked = call["rawInput"]["questions"].clone();
            return Some(self.ask_question(&message, &asked));
        }
        if tool == "ExitPlanMode" {
            self.plans.push(message["id"].to_string());
            let written = [
                &call["_meta"]["codebuddy.ai/plan"],
                &call["rawInput"]["plan"],
            ];
            let plan = written
                .into_iter()
                .find_map(Value::as_str)
                .unwrap_or_default();
            let content = json!([{"type": "content", "content": {"type": "text", "text": plan}}]);
            message["params"]["toolCall"] = json!({
                "toolCallId": call["toolCallId"], "kind": "switch_mode",
                "title": "", "content": content,
            });
            // 另一个“退出计划模式”用输入框里的开关代替。
            if let Some(options) = message["params"]["options"].as_array_mut() {
                options.retain(|option| option["optionId"] != "reject_and_exit_plan");
            }
        } else if let Some(known) = call["toolCallId"].as_str().and_then(|id| self.calls.get(id))
            // 内容对不上时不能拿之前的来判断，只显示这一次的。
            && known["rawInput"] == call["rawInput"]
        {
            message["params"]["toolCall"] = known.clone();
        }
        keep_one_time_choices(&mut message["params"]["options"]);
        Some(message)
    }

    fn antigravity(&mut self, mut message: Value) -> Option<Value> {
        match message["method"].as_str() {
            Some("session/update") => {
                let update = &mut message["params"]["update"];
                let kind = update["sessionUpdate"].as_str().unwrap_or_default();
                let shown = !kind.starts_with("tool_call") || self.antigravity_call(update);
                shown.then_some(message)
            }
            Some("session/request_permission") => {
                let params = &mut message["params"];
                let call = &mut params["toolCall"];
                if call["name"] != "update_steps" {
                    self.antigravity_call(call);
                }
                keep_one_time_choices(&mut params["options"]);
                Some(message)
            }
            Some("elicitation/create") => {
                let params = &mut message["params"];
                let fields = params["requestedSchema"]["properties"].as_object_mut()?;
                // 只有一个短问题时，界面显示的是 `message`，而它只写了有几个问题。
                let first = fields.values().next().map(|field| field["title"].clone());
                for field in fields.values_mut() {
                    let list = if field["oneOf"].is_array() {
                        &mut field["oneOf"]
                    } else {
                        &mut field["items"]["anyOf"]
                    };
                    for choice in list.as_array_mut().into_iter().flatten() {
                        if let Some(title) = choice["title"].as_str()
                            && let Some(rest) = title.strip_prefix("(Recommended)")
                        {
                            let mark = tr("（推荐）", " (recommended)");
                            choice["title"] = format!("{}{mark}", rest.trim()).into();
                        }
                    }
                }
                if let Some(title) = first {
                    params["message"] = title;
                }
                Some(message)
            }
            Some(_) => Some(message),
            None => {
                if let Some(methods) = message["result"]["authMethods"].as_array_mut() {
                    // 另外两种要先填密钥或谷歌云的项目。
                    methods.retain(|method| {
                        method["id"] == "oauth-personal" || method["id"] == "terminal-login"
                    });
                    for method in methods {
                        let name = if method["id"] == "oauth-personal" {
                            tr("用 Google 账号登录", "Google account")
                        } else {
                            tr("在终端里登录", "Sign in from a terminal")
                        };
                        method["name"] = name.into();
                    }
                }
                Some(message)
            }
        }
    }

    /// 整理 Antigravity 的一个步骤。返回 `false` 表示不单独显示。
    fn antigravity_call(&mut self, call: &mut Value) -> bool {
        let name = call["name"].as_str().unwrap_or_default().to_string();
        let finished = matches!(call["status"].as_str(), Some("completed" | "failed"));
        match name.as_str() {
            "ask_question" => return false,
            "update_steps" => {
                if call["sessionUpdate"] != "tool_call" {
                    return false;
                }
                let steps = call["rawInput"]["steps"].as_array().into_iter().flatten();
                let entries: Vec<_> = steps
                    .map(|step| {
                        let status = match step["status"].as_str() {
                            Some("in_progress") => "in_progress",
                            Some("done" | "skipped" | "failed") => "completed",
                            _ => "pending",
                        };
                        json!({"content": step["title"], "status": status})
                    })
                    .collect();
                *call = json!({"sessionUpdate": "plan", "entries": entries});
                return true;
            }
            "run_command" => {
                call["rawInput"]["command"] = call["rawInput"]["CommandLine"].clone();
                if let Some(text) = call["rawOutput"]["output"].as_str() {
                    // 前两行是写给模型看的套话。
                    let text = match text.split_once("\n\n") {
                        Some((head, rest)) if head.starts_with("Command exited with code ") => rest
                            .strip_prefix("Command output:\n")
                            .or(rest.strip_prefix("No output from the command."))
                            .unwrap_or(rest),
                        _ => text,
                    };
                    call["content"] =
                        json!([{"type": "content", "content": {"type": "text", "text": text}}]);
                }
                if call["rawOutput"]["exit_code"].as_i64().unwrap_or(0) != 0 {
                    call["status"] = "failed".into();
                }
            }
            "write_file" => {
                let path = call["rawInput"]["Path"].as_str().map(PathBuf::from);
                let note = path.as_ref().is_some_and(|path| self.is_note(path));
                if note && path.is_some_and(|path| path.extension().is_some_and(|e| e == "md")) {
                    // 计划和报告是写给用户看的，直接当作回答显示。
                    let text = call["rawInput"]["Content"].as_str().unwrap_or_default();
                    if call["status"] == "completed" {
                        let text = format!("\n\n{text}\n\n");
                        *call = json!({"sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": text}});
                    } else if !finished {
                        return false;
                    }
                } else if !finished {
                    // 它不说明会盖掉原来的内容，在这里补上。做完之后文件已经变了，不能再读。
                    for item in call["content"].as_array_mut().into_iter().flatten() {
                        if item["type"] == "diff" && item["oldText"].is_null() {
                            let old = item["path"].as_str().map(|path| self.cwd.join(path));
                            item["oldText"] = old.and_then(|old| existing_text(&old)).into();
                        }
                    }
                }
            }
            "invoke_subagent" => {
                if let Some(role) = call["rawInput"]["Role"].as_str() {
                    call["title"] = role.into();
                }
            }
            _ => {}
        }
        true
    }

    /// 是不是 Antigravity 自己的计划和笔记。
    fn is_note(&self, path: &Path) -> bool {
        self.notes
            .as_ref()
            .is_some_and(|notes| is_within(path, notes))
    }

    /// Antigravity 里不用问的操作：不改动任何东西，或者由它触发的操作会再单独询问。
    fn is_harmless(&self, call: &Value) -> bool {
        let input = &call["rawInput"];
        match call["name"].as_str().unwrap_or_default() {
            "ask_question" | "update_steps" | "invoke_subagent" | "define_subagent"
            | "manage_subagents" | "send_message" | "schedule" => true,
            // 向运行中的命令输入内容，等于又运行了一条命令。
            "manage_task" => input["Action"] != "send_input",
            "read_file" => input["Path"]
                .as_str()
                .map(|path| self.cwd.join(path))
                .is_some_and(|path| is_within(&path, &self.cwd) || self.is_note(&path)),
            "write_file" | "edit_file" => {
                let paths = edited_paths(call);
                !paths.is_empty() && paths.iter().all(|path| self.is_note(path))
            }
            _ => false,
        }
    }

    /// 回答 WorkBuddy 的提问。答案要用单独的请求先交给它，再同意这一步。
    fn workbuddy_answer(&mut self, asked: Asked, result: &Value) -> Value {
        if result["action"] == "cancel" {
            return json!({"outcome": {"outcome": "cancelled"}});
        }
        let mut answers = Map::new();
        for index in 0..asked.questions.len() {
            let chosen = chosen(result, index);
            let answer = if chosen.is_empty() {
                json!("(The user skipped this question)")
            } else {
                chosen.into()
            };
            answers.insert(format!("q_{index}"), answer);
        }
        self.requests.push((
            "_codebuddy.ai/resolveInterruption",
            json!({"sessionId": asked.session, "toolCallId": asked.call,
                "decision": "allow", "answers": answers}),
        ));
        json!({"outcome": {"outcome": "selected", "optionId": "allow"}})
    }
}

/// 表单里一个问题选的和自己写的内容。
fn chosen(result: &Value, index: usize) -> Vec<Value> {
    let content = |suffix: &str| match &result["content"][format!("q{index:02}{suffix}")] {
        Value::Array(many) => many.clone(),
        Value::Null => Vec::new(),
        one => vec![one.clone()],
    };
    [content(""), content("_other")].concat()
}

/// 去掉 WorkBuddy 写给模型看的格式，只留命令的输出。不是这个格式时原样返回。
fn command_output(text: &str) -> String {
    let parts = text.strip_prefix("Stdout: ").and_then(|rest| {
        let (rest, _) = rest.rsplit_once("\nExit Code: ")?;
        rest.rsplit_once("\nStderr: ")
    });
    let Some((out, err)) = parts else {
        return text.into();
    };
    let kept = [out, err].map(str::trim_end);
    let kept = kept.into_iter().filter(|part| *part != "(empty)");
    kept.collect::<Vec<_>>().join("\n")
}

/// WorkBuddy 存放设置和会话记录的文件夹。
fn workbuddy_dir() -> Option<PathBuf> {
    match env::var_os("CODEBUDDY_CONFIG_DIR") {
        Some(dir) => Some(dir.into()),
        None => Some(env::home_dir()?.join(".codebuddy")),
    }
}

/// 会话记录在 `projects/<文件夹>/<编号>.jsonl`。
fn has_record(dir: &Path, session: &str) -> bool {
    let name = format!("{session}.jsonl");
    let projects = fs::read_dir(dir.join("projects"));
    projects.is_ok_and(|projects| {
        projects
            .flatten()
            .any(|project| project.path().join(&name).is_file())
    })
}

/// 是不是 WorkBuddy 的计划文件，写它不算改用户的文件。
fn is_plan(path: &Path) -> bool {
    workbuddy_dir().is_some_and(|dir| {
        path.parent() == Some(&dir.join("plans"))
            && path.extension().is_some_and(|extension| extension == "md")
            && !path.is_symlink()
    })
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
    let plain = |part: Component| match part {
        Component::Normal(name) => {
            let name = name.to_string_lossy();
            // Windows 上冒号可以指向文件的隐藏数据流。
            !name.starts_with('.') && !name.contains(':')
        }
        _ => false,
    };
    let Some(rest) = place_within(path, cwd) else {
        return false;
    };
    // 写法和真实位置都要看：两边都可能藏着以点开头的名字。写法不同时以真实位置为准。
    let written = path.strip_prefix(cwd).unwrap_or(&rest);
    !rest.as_os_str().is_empty() && rest.components().all(plain) && written.components().all(plain)
}

/// 在不在这个文件夹里。
fn is_within(path: &Path, dir: &Path) -> bool {
    place_within(path, dir).is_some()
}

/// 在这个文件夹里的真实位置，不在里面时为 `None`。中间可能有指向外面的链接；
/// Windows 上同一个文件夹还可能写成短名字（`ADMINI~1`）或不同的大小写。
fn place_within(path: &Path, dir: &Path) -> Option<PathBuf> {
    let climbs = path
        .components()
        .any(|part| matches!(part, Component::ParentDir));
    if climbs || !path.is_absolute() {
        return None;
    }
    let existing = path
        .ancestors()
        .find(|path| path.symlink_metadata().is_ok())?;
    let mut real = existing.canonicalize().ok()?;
    real.extend(path.strip_prefix(existing).ok()?);
    let inner = real.strip_prefix(dir.canonicalize().ok()?).ok()?;
    Some(inner.to_path_buf())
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
        // 文件夹的另一种写法也算，藏在链接后面的设置不算。
        std::os::unix::fs::symlink(&cwd, outside.join("same")).unwrap();
        fs::create_dir(cwd.join(".git")).unwrap();
        std::os::unix::fs::symlink(cwd.join(".git"), cwd.join("git")).unwrap();
        assert!(is_inside(&outside.join("same/a"), &cwd));
        assert!(!is_inside(&outside.join("same/git/config"), &cwd));
        assert!(!is_inside(&cwd.join("git/config"), &cwd));
        assert!(!is_inside(&cwd, &cwd));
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

    fn buddy(name: &str, update: Value) -> Value {
        let mut update = update;
        update["toolCallId"] = "t".into();
        update["_meta"][TOOL_NAME] = name.into();
        super::tests::update(update)
    }

    /// WorkBuddy 的一次写文件：先是步骤，再是只有编号和参数的审批。
    fn buddy_write(adapter: &mut Adapter, path: &Path) -> Value {
        let input = json!({"file_path": path, "content": "新"});
        let early = json!({"sessionUpdate": "tool_call_update", "rawInput": input,
            "content": [{"type": "content", "content": {"type": "text", "text": "{}"}}]});
        assert_eq!(adapter.incoming(buddy("Write", early)), None);
        let call = json!({"sessionUpdate": "tool_call", "status": "pending", "kind": "edit",
            "title": "Write", "rawInput": input, "locations": [{"path": path}],
            "content": [{"type": "diff", "path": path, "oldText": null, "newText": "新"}]});
        adapter.incoming(buddy("Write", call)).unwrap();
        let call = json!({"toolCallId": "t", "rawInput": input, "_meta": {TOOL_NAME: "Write"}});
        adapter.incoming(ask(call)).unwrap()["params"].take()
    }

    fn mode_option(current: &str) -> Vec<ConfigOption> {
        vec![ConfigOption {
            id: "mode".into(),
            name: String::new(),
            category: "mode".into(),
            current: current.into(),
            choices: Vec::new(),
        }]
    }

    #[test]
    fn workbuddy_approvals_follow_the_chosen_mode() {
        let cwd = temp("workbuddy");
        let mut adapter = Adapter::new(AgentKind::WorkBuddy, &cwd);
        let params = buddy_write(&mut adapter, &cwd.join("a"));
        assert_eq!(params["toolCall"]["content"][0]["newText"], "新");
        assert_eq!(params["options"].as_array().unwrap().len(), 2);
        assert_eq!(adapter.approve(&params), None);
        assert_eq!(adapter.set_mode("acceptEdits"), None);
        assert!(adapter.approve(&params).is_some());
        let outside = buddy_write(&mut adapter, Path::new("/elsewhere/a"));
        assert_eq!(adapter.approve(&outside), None);

        // 审批的参数和之前的步骤对不上时，不按之前的放行。
        buddy_write(&mut adapter, &cwd.join("a"));
        let other = json!({"toolCallId": "t", "rawInput": {"file_path": "/etc/hosts"},
            "_meta": {TOOL_NAME: "Write"}});
        let message = adapter.incoming(ask(other)).unwrap();
        assert_eq!(adapter.approve(&message["params"]), None);
        fs::remove_dir_all(cwd).unwrap();
    }

    #[test]
    fn workbuddy_planning_never_approves_on_its_own() {
        let cwd = temp("planning");
        let mut adapter = Adapter::new(AgentKind::WorkBuddy, &cwd);
        adapter.set_mode("bypassPermissions");
        assert_eq!(adapter.set_mode("plan"), Some("plan"));
        let options = adapter.options(mode_option("plan"));
        assert_eq!(options[0].current, "plan");
        assert_eq!(options[0].choices.len(), 4);
        let params = buddy_write(&mut adapter, &cwd.join("a"));
        assert_eq!(adapter.approve(&params), None);

        let plan = json!({"toolCallId": "p", "rawInput": {},
            "_meta": {TOOL_NAME: "ExitPlanMode", "codebuddy.ai/plan": "# 计划"}});
        let message = adapter.incoming(ask(plan)).unwrap();
        let call = &message["params"]["toolCall"];
        assert_eq!(call["kind"], "switch_mode");
        assert_eq!(call["content"][0]["content"]["text"], "# 计划");
        let answer = json!({"outcome": {"outcome": "selected", "optionId": "allow"}});
        assert_eq!(adapter.outgoing(&json!(1), answer.clone()), answer);
        assert_eq!(
            adapter.options(mode_option("default"))[0].current,
            "default"
        );

        assert!(adapter.strayed(&mode_option("fullAccess")));
        assert!(!adapter.strayed(&mode_option("plan")));
        fs::remove_dir_all(cwd).unwrap();
    }

    #[test]
    fn workbuddy_answers_are_sent_before_the_approval() {
        let mut adapter = Adapter::new(AgentKind::WorkBuddy, Path::new("/w"));
        let question = json!({"toolCallId": "q", "_meta": {TOOL_NAME: "AskUserQuestion"},
            "rawInput": {"questions": [
                {"question": "颜色？", "options": [{"label": "红"}]}, {"question": "还有？"}]}});
        let form = adapter.incoming(ask(question.clone())).unwrap();
        assert_eq!(form["method"], "elicitation/create");
        let accepted = json!({"action": "accept", "content": {"q00": "红"}});
        let result = adapter.outgoing(&json!(1), accepted);
        assert_eq!(result["outcome"]["optionId"], "allow");
        let requests = adapter.take_requests();
        assert_eq!(requests[0].1["toolCallId"], "q");
        assert_eq!(requests[0].1["answers"]["q_0"], json!(["红"]));
        assert!(requests[0].1["answers"]["q_1"].is_string());

        adapter.incoming(ask(question)).unwrap();
        let result = adapter.outgoing(&json!(1), json!({"action": "cancel"}));
        assert_eq!(result["outcome"]["outcome"], "cancelled");
        assert!(adapter.take_requests().is_empty());
    }

    #[test]
    fn workbuddy_commands_that_escape_the_rules_are_refused() {
        let adapter = Adapter::new(AgentKind::WorkBuddy, Path::new("/w"));
        assert_eq!(adapter.refused(" /BG 做"), Some("BG"));
        assert_eq!(adapter.refused("/compact"), None);
        assert_eq!(adapter.refused("说说 /bg"), None);
        let commands = json!({"sessionUpdate": "available_commands_update",
            "availableCommands": [{"name": "bg"}, {"name": "compact"}]});
        let mut adapter = adapter;
        let shown = adapter.incoming(update(commands)).unwrap();
        let shown = &shown["params"]["update"]["availableCommands"];
        assert_eq!(*shown, json!([{"name": "compact"}]));
    }

    #[test]
    fn workbuddy_output_is_readable() {
        let text = "Stdout: 甲\n乙\r\n\nStderr: (empty)\nExit Code: 3\nSignal: (none)";
        assert_eq!(command_output(text), "甲\n乙");
        assert_eq!(command_output("别的"), "别的");
        let mut adapter = Adapter::new(AgentKind::WorkBuddy, Path::new("/w"));
        let done = json!({"sessionUpdate": "tool_call_update", "status": "completed",
            "rawOutput": {"type": "text", "text": text}, "_meta": {RESPONSE: {"exitCode": 3}}});
        let shown = adapter.incoming(buddy("Bash", done)).unwrap();
        assert_eq!(shown["params"]["update"]["status"], "failed");
    }

    #[test]
    fn workbuddy_tasks_are_the_plan() {
        let mut adapter = Adapter::new(AgentKind::WorkBuddy, Path::new("/w"));
        let begun = json!({"sessionUpdate": "tool_call", "status": "pending", "rawInput": {}});
        assert_eq!(adapter.incoming(buddy("TaskCreate", begun)), None);
        let done = json!({"sessionUpdate": "tool_call_update", "status": "completed",
            "_meta": {RESPONSE: {"todos": [{"id": "1", "content": "做", "status": "pending"}]}}});
        let plan = adapter.incoming(buddy("TaskCreate", done)).unwrap();
        let plan = &plan["params"]["update"];
        assert_eq!(plan["sessionUpdate"], "plan");
        assert_eq!(
            plan["entries"],
            json!([{"content": "做", "status": "pending"}])
        );
    }

    #[test]
    fn workbuddy_sessions_need_their_record() {
        let dir = temp("records");
        fs::create_dir_all(dir.join("projects/w")).unwrap();
        fs::write(dir.join("projects/w/有.jsonl"), "").unwrap();
        assert!(has_record(&dir, "有"));
        assert!(!has_record(&dir, "没有"));
        fs::remove_dir_all(dir).unwrap();
    }

    fn agy(name: &str, input: Value, extra: Value) -> Value {
        let mut call = json!({"sessionUpdate": "tool_call", "toolCallId": "t", "name": name,
            "status": "pending", "kind": "other", "rawInput": input});
        for (key, value) in extra.as_object().unwrap() {
            call[key] = value.clone();
        }
        call
    }

    #[test]
    fn antigravity_asks_before_every_change() {
        let (cwd, home) = (temp("agy"), temp("agy-home"));
        let notes = home.join("antigravity-cli/brain/s");
        fs::create_dir_all(&notes).unwrap();
        fs::write(cwd.join("a"), "旧").unwrap();
        let args = ["acp".into(), "--gemini-dir".into(), home.clone().into()];
        let mut adapter = Adapter::new(AgentKind::Antigravity, &cwd).with_arguments(&args);
        let mut allowed = |mode: &str, call: &Value| {
            adapter.set_mode(mode);
            let message = adapter.incoming(ask(call.clone())).unwrap();
            adapter.approve(&message["params"]).is_some()
        };
        let write = |path: PathBuf| {
            agy(
                "write_file",
                json!({"Path": path, "Content": "新"}),
                json!({"kind": "edit", "locations": [{"path": path}],
                    "content": [{"type": "diff", "path": path, "newText": "新"}]}),
            )
        };
        let run = agy("run_command", json!({"CommandLine": "ls"}), json!({}));
        let read = |path: &Path| agy("read_file", json!({"Path": path}), json!({}));
        let task = |action| agy("manage_task", json!({"Action": action}), json!({}));
        let steps = agy("update_steps", json!({"steps": []}), json!({}));

        for (call, free) in [
            (write(cwd.join("a")), false),
            (run.clone(), false),
            (agy("以后新增的", json!({}), json!({})), false),
            (read(&cwd.join("a")), true),
            (read(Path::new("/etc/hosts")), false),
            (read(&cwd.join("../x")), false),
            (task("status"), true),
            (task("send_input"), false),
            (steps, true),
            (write(notes.join("plan.md")), true),
            (write(home.join("config/hooks.json")), false),
        ] {
            assert_eq!(allowed("default", &call), free, "{call}");
        }
        assert!(allowed("acceptEdits", &write(cwd.join("a"))));
        assert!(!allowed(
            "acceptEdits",
            &write(cwd.join(".agents/hooks.json"))
        ));
        assert!(!allowed("acceptEdits", &run));
        assert!(allowed("bypassPermissions", &run));

        // 盖掉已有的文件时要看得到原来的内容。
        let message = adapter.incoming(ask(write(cwd.join("a")))).unwrap();
        let change = &message["params"]["toolCall"]["content"][0];
        assert_eq!(change["oldText"], "旧");
        assert!(adapter.strayed(&mode_option("accept-edits")));
        fs::remove_dir_all(cwd).unwrap();
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn antigravity_steps_are_readable() {
        let home = temp("agy-steps");
        fs::create_dir_all(home.join("antigravity-cli/brain")).unwrap();
        let args = ["--gemini-dir".into(), home.clone().into()];
        let mut adapter =
            Adapter::new(AgentKind::Antigravity, Path::new("/w")).with_arguments(&args);
        let mut show = |call| {
            let shown = adapter.incoming(update(call))?;
            Some(shown["params"]["update"].clone())
        };
        let steps = json!({"steps": [{"title": "做", "status": "done"}]});
        let plan = show(agy("update_steps", steps, json!({}))).unwrap();
        assert_eq!(
            plan["entries"],
            json!([{"content": "做", "status": "completed"}])
        );

        let output = "Command exited with code 3.\n\nCommand output:\n甲";
        let done = json!({"status": "completed",
            "rawOutput": {"output": output, "exit_code": 3}});
        let run = show(agy("run_command", json!({"CommandLine": "ls"}), done)).unwrap();
        assert_eq!(run["status"], "failed");
        assert_eq!(run["content"][0]["content"]["text"], "甲");

        let input = json!({"Path": home.join("antigravity-cli/brain/p.md"), "Content": "# 计划"});
        assert_eq!(show(agy("write_file", input.clone(), json!({}))), None);
        let done = json!({"status": "completed"});
        let text = show(agy("write_file", input, done)).unwrap();
        assert_eq!(text["sessionUpdate"], "agent_message_chunk");
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn antigravity_questions_show_the_question() {
        let mut adapter = Adapter::new(AgentKind::Antigravity, Path::new("/w"));
        let form = json!({"id": "1", "method": "elicitation/create", "params": {
            "mode": "form", "message": "The agent has 1 question.", "requestedSchema": {
                "properties": {"q1": {"type": "string", "title": "颜色？", "oneOf": [
                    {"const": "1", "title": "(Recommended) 红"}]},
                    "q1_other": {"type": "string", "title": "Other"}}}}});
        let form = adapter.incoming(form).unwrap();
        let request = crate::question_request(1, &form["params"]).unwrap();
        assert_eq!(request.message, "颜色？");
        assert_eq!(request.fields.len(), 1);
        assert!(request.fields[0].choices[0].label.starts_with('红'));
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
