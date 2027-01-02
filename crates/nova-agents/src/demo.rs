use std::{fs, path::PathBuf, thread, time::Duration};

use futures_channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use nova_core::tr;

use crate::{
    AgentEvent, AgentHandle, AgentRequest, ChoiceKind, ConfigChoice, ConfigOption, FileChange,
    PermissionChoice, PermissionRequest, PlanStep, PlanStepStatus, Prompt, SlashCommand, ToolKind,
    ToolStatus, ToolUpdate, TurnEnd, failure::explain, protocol::question_request,
};
use serde_json::json;

const FILE: &str = "nova-demo.txt";

/// 演示用的假智能体：不联网，也不需要安装。同意后会真的在工作文件夹里改
/// `nova-demo.txt`，命令只是假装运行。消息里有“提问”会先问一个问题，有“额度”会演示额度用完。
/// 分工协作里，它会分成两件故意改同一处的活，这样能看到怎么处理冲突。
pub fn connect_demo(cwd: PathBuf) -> (AgentHandle, UnboundedReceiver<AgentEvent>) {
    let (handle, mut inbox) = AgentHandle::channel();
    let (events, stream) = unbounded();
    thread::spawn(move || {
        let mut demo = Demo {
            cwd,
            events,
            next: 0,
            chosen: ["default", "large", "medium", "off"].map(Into::into),
        };
        demo.emit(AgentEvent::Ready {
            id: "demo".into(),
            options: demo.options(),
            context_lost: false,
            steering: true,
        });
        demo.emit(AgentEvent::Commands(demo.commands()));
        while let Some(request) = inbox.blocking_recv() {
            match request {
                AgentRequest::Prompt(prompt) => {
                    demo.emit(AgentEvent::TurnStarted);
                    let end = demo.turn(&prompt, &mut inbox);
                    demo.emit(AgentEvent::TurnEnded(end));
                }
                AgentRequest::SetOption { id, value } => demo.set_option(&id, value),
                _ => {}
            }
        }
    });
    (handle, stream)
}

struct Demo {
    cwd: PathBuf,
    events: UnboundedSender<AgentEvent>,
    next: u64,
    /// 权限、模型和思考强度现在的值。
    chosen: [String; 4],
}

impl Demo {
    fn emit(&self, event: AgentEvent) {
        let _ = self.events.unbounded_send(event);
    }

    fn options(&self) -> Vec<ConfigOption> {
        let option = |index: usize, id: &str, category: &str, choices: &[(&str, &str)]| {
            let choices = choices.iter().map(|(value, name)| ConfigChoice {
                value: (*value).into(),
                name: (*name).into(),
                description: String::new(),
            });
            ConfigOption {
                id: id.into(),
                name: id.into(),
                category: category.into(),
                current: self.chosen[index].clone(),
                choices: choices.collect(),
            }
        };
        vec![
            option(
                0,
                "mode",
                "mode",
                &[
                    ("default", "Manual"),
                    ("acceptEdits", "Accept edits"),
                    ("plan", "Plan"),
                    ("bypassPermissions", "Bypass permissions"),
                ],
            ),
            option(
                1,
                "model",
                "model",
                &[("large", "Demo Large"), ("small", "Demo Small")],
            ),
            option(
                2,
                "effort",
                "thought_level",
                &[("medium", "Medium"), ("high", "High")],
            ),
            option(3, "fast-mode", "speed", &[("off", "Off"), ("fast", "Fast")]),
        ]
    }

    fn commands(&self) -> Vec<SlashCommand> {
        let list = [
            ("compact", "Summarize the conversation"),
            ("review", "Review changes"),
            ("goal", "Set a goal"),
            ("$pdf", "演示技能 / Demo skill"),
        ];
        let command = |(name, description): (&str, &str)| SlashCommand {
            name: name.into(),
            description: description.into(),
            hint: String::new(),
        };
        list.map(command).into()
    }

    fn set_option(&mut self, id: &str, value: String) {
        let index = ["mode", "model", "effort", "fast-mode"]
            .iter()
            .position(|o| *o == id);
        self.chosen[index.unwrap_or(0)] = value;
        self.emit(AgentEvent::Options(self.options()));
    }

    fn step(&self, id: &str, kind: ToolKind, path: Option<String>, target: Option<&str>) {
        let step = ToolUpdate {
            id: format!("{id}-{}", self.next),
            title: Some(id.into()),
            kind: Some(kind),
            paths: path.map(|path| vec![path]),
            target: target.map(Into::into),
            ..Default::default()
        };
        for status in [ToolStatus::InProgress, ToolStatus::Completed] {
            self.emit(AgentEvent::Tool(ToolUpdate {
                status: Some(status),
                ..step.clone()
            }));
            thread::sleep(Duration::from_millis(300));
        }
    }

    /// 返回 `None` 表示用户停止了这一轮。
    fn question(&mut self, inbox: &mut Inbox) -> Option<()> {
        self.next += 1;
        let choice = |name: &str| json!({"const": name, "title": name});
        let form = json!({
            "mode": "form",
            "message": tr("演示提问：文件里写什么语气？", "Demo question: which tone should the file use?"),
            "requestedSchema": {"properties": {
                "tone": {"type": "string", "oneOf": [
                    choice(tr("正式", "Formal")), choice(tr("轻松", "Casual")),
                ]},
                "tone_custom": {"type": "string"},
            }},
        });
        self.emit(AgentEvent::Question(question_request(self.next, &form)?));
        loop {
            match inbox.blocking_recv()? {
                AgentRequest::Reply { key, .. } if key == self.next => return Some(()),
                AgentRequest::Cancel => return None,
                AgentRequest::SetOption { id, value } => self.set_option(&id, value),
                _ => {}
            }
        }
    }

    fn say(&self, text: &str) {
        for part in text.chars().collect::<Vec<_>>().chunks(4) {
            self.emit(AgentEvent::Text {
                message: Some(self.next.to_string()),
                text: part.iter().collect(),
            });
            thread::sleep(Duration::from_millis(15));
        }
    }

    fn plan(&self, done: usize) {
        let steps = [
            tr("修改演示文件", "Edit the demo file"),
            tr("运行检查命令", "Run a check"),
        ];
        let status = |index: usize| match index.cmp(&done) {
            std::cmp::Ordering::Less => PlanStepStatus::Completed,
            std::cmp::Ordering::Equal => PlanStepStatus::InProgress,
            std::cmp::Ordering::Greater => PlanStepStatus::Pending,
        };
        self.emit(AgentEvent::Plan(
            steps
                .iter()
                .enumerate()
                .map(|(index, step)| PlanStep {
                    content: step.to_string(),
                    status: status(index),
                })
                .collect(),
        ));
    }

    fn turn(&mut self, prompt: &Prompt, inbox: &mut Inbox) -> TurnEnd {
        let text = prompt.text.as_str();
        let has = |words: [&str; 2]| words.iter().any(|word| text.contains(word));
        self.next += 1;
        if text.contains("\"jobs\"") {
            let job = |who: &str, title: &str, task: &str| json!({"who": who, "title": title, "task": task});
            let jobs = [
                job(
                    "claude",
                    tr("写开头", "Write the opening"),
                    tr("写一句欢迎的话", "Write a welcome line"),
                ),
                job(
                    "codex",
                    tr("写结尾", "Write the ending"),
                    tr("写一句告别的话", "Write a goodbye line"),
                ),
            ];
            self.say(&json!({"jobs": jobs}).to_string());
            return TurnEnd::Done;
        }
        if text.contains("\"problems\"") {
            let summary = tr(
                "演示检查：两句话都在，没有冲突标记。",
                "Demo check: both lines are there and no conflict markers are left.",
            );
            self.say(&json!({"ok": true, "summary": summary, "problems": []}).to_string());
            return TurnEnd::Done;
        }
        // 派来的活很长，第二行才是要做的事。
        let merging = text.contains("<<<<<<< nova");
        let text = match text.contains(".gitignore") {
            true => text.lines().nth(1).unwrap_or(text),
            false => text,
        };
        if has(["额度", "quota"]) {
            self.emit(AgentEvent::Error(explain(
                &json!({"code": -32003, "message": "Demo: usage limit reached"}),
            )));
            return TurnEnd::Failed;
        }
        if has(["提问", "question"]) && self.question(inbox).is_none() {
            return TurnEnd::Cancelled;
        }
        self.plan(0);
        self.emit(AgentEvent::Thought(
            tr("先看看文件夹里有什么。", "Look at the folder first.").into(),
        ));
        let file = self.cwd.join(FILE).to_string_lossy().into_owned();
        self.step("search", ToolKind::Search, None, Some("nova-demo"));
        self.step("read", ToolKind::Read, Some(file), None);
        self.say(&format!(
            "{} {}\n\n{}",
            tr("收到：", "Received:"),
            if merging {
                tr("处理冲突", "Resolve the conflict")
            } else {
                text
            },
            tr(
                "这是**演示**，没有连接 Claude Code 或 Codex。",
                "This is a **demo**. Claude Code and Codex are not connected."
            )
        ));

        let path = self.cwd.join(FILE);
        let old = fs::read_to_string(&path).ok();
        let files = prompt.files.iter().filter_map(|file| file.file_name());
        let names = files.map(|name| name.to_string_lossy().into_owned());
        let names = names.chain(prompt.attachments.iter().map(|a| a.name.clone()));
        let added: String = [text.to_string()]
            .into_iter()
            .chain(names)
            .map(|line| line + "\n")
            .collect();
        let old_text = old.as_deref().unwrap_or_default();
        let new = if merging {
            let marker = |line: &&str| {
                line.contains("<<<<<<< nova")
                    || line.contains(">>>>>>> nova")
                    || line.contains("======= nova")
            };
            let kept = old_text.lines().filter(|line| !marker(line));
            kept.map(|line| format!("{line}\n")).collect()
        } else {
            format!("{old_text}{added}")
        };
        let edit = ToolUpdate {
            id: format!("edit-{}", self.next),
            title: Some(format!("Write {FILE}")),
            kind: Some(ToolKind::Edit),
            changes: Some(vec![FileChange {
                path: path.to_string_lossy().into_owned(),
                old,
                new: new.clone(),
            }]),
            ..Default::default()
        };
        let free = ["acceptEdits", "bypassPermissions"];
        let allowed = free.contains(&self.chosen[0].as_str()) || {
            let Some(allowed) = self.ask(edit.clone(), inbox) else {
                return TurnEnd::Cancelled;
            };
            allowed
        };
        let result = if allowed {
            fs::write(&path, new).map_err(|error| error.to_string())
        } else {
            Err(tr("用户拒绝", "Rejected by the user").into())
        };
        self.emit(AgentEvent::Tool(ToolUpdate {
            status: Some(if result.is_ok() {
                ToolStatus::Completed
            } else {
                ToolStatus::Failed
            }),
            output: result.err(),
            ..edit
        }));

        self.plan(1);
        let run = ToolUpdate {
            id: format!("run-{}", self.next),
            title: Some("echo nova-demo".into()),
            kind: Some(ToolKind::Execute),
            command: Some("echo nova-demo".into()),
            note: Some(tr("检查演示文件", "Check the demo file").into()),
            ..Default::default()
        };
        let Some(allowed) = self.ask(run.clone(), inbox) else {
            return TurnEnd::Cancelled;
        };
        self.emit(AgentEvent::Tool(ToolUpdate {
            status: Some(if allowed {
                ToolStatus::Completed
            } else {
                ToolStatus::Failed
            }),
            output: allowed.then(|| "nova-demo".into()),
            ..run
        }));
        self.plan(2);
        self.emit(AgentEvent::Usage {
            used: (self.next * 2_000).min(200_000),
            size: 200_000,
        });
        self.next += 1;
        self.say(tr("演示完成。", "Demo finished."));
        TurnEnd::Done
    }

    /// 等用户审批。返回 `None` 表示用户停止了这一轮。
    fn ask(&mut self, tool: ToolUpdate, inbox: &mut Inbox) -> Option<bool> {
        self.next += 1;
        let choice = |id: &str, name: &str, kind| PermissionChoice {
            id: id.into(),
            name: name.into(),
            kind,
        };
        let mut choices = vec![choice("yes", "Yes", ChoiceKind::AllowOnce)];
        if tool.kind == Some(ToolKind::Edit) {
            choices.push(choice(
                "always",
                "Yes, allow all edits during this session",
                ChoiceKind::AllowAlways,
            ));
        }
        choices.push(choice("no", "No", ChoiceKind::RejectOnce));
        self.emit(AgentEvent::Permission(PermissionRequest {
            key: self.next,
            tool,
            choices,
        }));
        loop {
            match inbox.blocking_recv()? {
                AgentRequest::Answer { key, choice } if key == self.next => {
                    let choice = choice?;
                    if choice == "always" {
                        self.set_option("mode", "acceptEdits".into());
                    }
                    return Some(choice != "no");
                }
                AgentRequest::Cancel => return None,
                AgentRequest::SetOption { id, value } => self.set_option(&id, value),
                AgentRequest::Prompt(added) => {
                    self.say(&format!("{} {}", tr("收到补充：", "Noted:"), added.text))
                }
                _ => {}
            }
        }
    }
}

type Inbox = tokio::sync::mpsc::UnboundedReceiver<AgentRequest>;

#[cfg(test)]
mod tests {
    use futures_util::StreamExt as _;

    use super::*;

    #[test]
    fn edits_only_after_approval() {
        let dir = std::env::temp_dir().join(format!("nova-demo-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (agent, mut events) = connect_demo(dir.clone());
        let mut until = |wanted: fn(&AgentEvent) -> bool| loop {
            let event = futures_executor::block_on(events.next()).unwrap();
            if wanted(&event) {
                return event;
            }
        };
        let permission = |event: &AgentEvent| matches!(event, AgentEvent::Permission(_));
        agent.prompt("一".to_string());
        let AgentEvent::Permission(request) = until(permission) else {
            unreachable!()
        };
        assert!(!dir.join(FILE).exists());
        agent.answer(request.key, Some("yes".into()));
        until(permission);
        assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), "一\n");
        agent.cancel();
        let end = until(|event| matches!(event, AgentEvent::TurnEnded(_)));
        assert_eq!(end, AgentEvent::TurnEnded(TurnEnd::Cancelled));
        fs::remove_dir_all(&dir).unwrap();
    }
}
