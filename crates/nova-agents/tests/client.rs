//! 用一个假的适配器进程测试客户端。

use std::{
    io::{BufRead as _, Write as _},
    time::Duration,
};

use futures_channel::mpsc::UnboundedReceiver;
use futures_util::StreamExt as _;
use nova_agents::{
    AgentCommand, AgentEvent, AgentHandle, AgentKind, ChoiceKind, FieldAnswer, Gateway,
    SessionStart, ToolStatus, TurnEnd, connect,
};
use serde_json::{Value, json};

const SCENARIO: &str = "NOVA_FAKE_AGENT";

/// 不是测试：被其他测试作为子进程启动，扮演适配器。
#[test]
#[ignore]
fn fake_agent() {
    let Ok(scenario) = std::env::var(SCENARIO) else {
        return;
    };
    // 测试框架会先打印一行没有换行的文字。
    println!("\n这一行不是消息");
    let send = |message: Value| {
        println!("{message}");
        std::io::stdout().flush().unwrap();
    };
    let update = |update: Value| {
        send(json!({"jsonrpc": "2.0", "method": "session/update",
            "params": {"sessionId": "new", "update": update}}));
    };
    let mode = |current: &str| {
        json!([{"id": "mode", "name": "Mode", "category": "mode", "type": "select",
            "currentValue": if current == "auto" { "auto" } else { "default" },
            "options": [{"value": "default", "name": "Manual"}]},
            {"id": "model", "name": "Model", "category": "model", "type": "select",
            "currentValue": if current == "big" { "big" } else { "small" },
            "options": [{"value": "small", "name": "S"}, {"value": "big", "name": "B"}]}])
    };
    let mut steering = Value::Null;
    let mut prompt = Value::Null;
    let mut routed = false;
    for line in std::io::stdin().lock().lines() {
        let message: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let id = message["id"].clone();
        let reply = |result: Value| send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
        let fail = |code: i64, text: &str| {
            send(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": text}}))
        };
        match message["method"].as_str() {
            Some("initialize") => reply(json!({
                "protocolVersion": 1,
                "agentCapabilities": {
                    "sessionCapabilities": {"resume": {}},
                    "providers": if scenario == "old" { Value::Null } else { json!({}) },
                },
                "authMethods": [{"id": "browser", "name": "浏览器"}],
                "_meta": {"steering": {"supported": true}},
            })),
            Some("providers/set") => {
                assert_eq!(message["params"]["baseUrl"], "https://service.invalid");
                assert_eq!(message["params"]["headers"]["x-api-key"], "test-key");
                routed = true;
                reply(json!({}));
            }
            Some("session/new") if scenario == "routed" && !routed => {
                fail(-32602, "没有先设置服务")
            }
            Some("session/resume") => fail(-32602, "没有这个会话"),
            Some("session/new") if scenario == "login" => fail(-32000, "Authentication required"),
            Some("authenticate") => reply(json!({})),
            Some("session/new") if scenario == "crash" => {
                eprintln!("缺少依赖");
                std::process::exit(3);
            }
            Some("session/new") => {
                reply(json!({"sessionId": "new", "configOptions": mode("auto")}));
            }
            Some("session/set_config_option") if scenario == "locked" => fail(-32602, "不允许"),
            Some("session/set_config_option") => {
                let value = message["params"]["value"].as_str().unwrap();
                assert!(["default", "big"].contains(&value));
                reply(json!({"configOptions": mode(value)}));
            }
            Some("session/prompt") if scenario == "steer" && prompt.is_null() => {
                prompt = id.clone();
                send(
                    json!({"jsonrpc": "2.0", "id": "ask", "method": "elicitation/create",
                    "params": {"mode": "form", "message": "？", "requestedSchema": {
                        "properties": {"a": {"type": "string"}}}}}),
                );
            }
            _ if id == "ask" => assert_eq!(message["result"]["content"]["a"], "答"),
            Some("_session/steering") if steering.is_null() => {
                steering = id.clone();
                reply(json!({"outcome": "injected"}));
                send(
                    json!({"jsonrpc": "2.0", "id": "late", "method": "elicitation/create",
                    "params": {"mode": "form", "requestedSchema": {
                        "properties": {"a": {"type": "string"}}}}}),
                );
                send(json!({"jsonrpc": "2.0", "method": "$/cancel_request",
                    "params": {"requestId": "late"}}));
            }
            // 第二次补充时刚好做完。
            Some("_session/steering") => {
                send(json!({"jsonrpc": "2.0", "id": prompt, "result": {"stopReason": "end_turn"}}));
                reply(json!({"outcome": "promptRequired"}));
            }
            Some("session/prompt") if scenario == "stubborn" => {}
            Some("session/prompt") if scenario == "routed" => {
                fail(-32000, "Authentication required")
            }
            Some("session/prompt") => {
                prompt = id.clone();
                send(json!({"jsonrpc": "2.0", "method": "session/update",
                    "params": {"sessionId": "other", "update": {"sessionUpdate":
                    "agent_message_chunk", "content": {"type": "text", "text": "别人的"}}}}));
                update(json!({"sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": message["params"]["prompt"][0]["text"]}}));
                send(
                    json!({"jsonrpc": "2.0", "id": "perm", "method": "session/request_permission",
                    "params": {"sessionId": "new", "toolCall": {"toolCallId": "t", "title": "改"},
                    "options": [{"optionId": "yes", "name": "Yes", "kind": "allow_once"}]}}),
                );
            }
            Some("session/cancel") => {}
            _ if id == "perm" => {
                let outcome = &message["result"]["outcome"];
                let allowed = outcome["optionId"] == "yes";
                let status = if allowed { "completed" } else { "failed" };
                update(
                    json!({"sessionUpdate": "tool_call_update", "toolCallId": "t",
                    "status": status}),
                );
                let reason = if allowed { "end_turn" } else { "cancelled" };
                send(json!({"jsonrpc": "2.0", "id": prompt, "result": {"stopReason": reason}}));
            }
            other => panic!("意外的消息 {other:?}"),
        }
    }
}

fn start(scenario: &str, resume: Option<&str>) -> (AgentHandle, UnboundedReceiver<AgentEvent>) {
    start_with(AgentKind::Claude, scenario, resume, None)
}

fn start_kind(
    kind: AgentKind,
    scenario: &str,
    resume: Option<&str>,
) -> (AgentHandle, UnboundedReceiver<AgentEvent>) {
    start_with(kind, scenario, resume, None)
}

fn start_routed(scenario: &str) -> (AgentHandle, UnboundedReceiver<AgentEvent>) {
    let gateway = Gateway {
        url: "https://service.invalid".into(),
        key: "test-key".into(),
    };
    start_with(AgentKind::Claude, scenario, None, Some(gateway))
}

fn start_with(
    kind: AgentKind,
    scenario: &str,
    resume: Option<&str>,
    gateway: Option<Gateway>,
) -> (AgentHandle, UnboundedReceiver<AgentEvent>) {
    let command = AgentCommand {
        program: std::env::current_exe().unwrap(),
        args: ["fake_agent", "--exact", "--ignored", "--nocapture"]
            .map(Into::into)
            .to_vec(),
        env: vec![(SCENARIO.into(), scenario.into())],
    };
    let start = SessionStart {
        resume: resume.map(Into::into),
        options: [("model", "big"), ("mode", "acceptEdits"), ("model", "没有")]
            .map(|(category, value)| (category.into(), value.into()))
            .to_vec(),
        gateway,
    };
    connect(kind, command, std::env::temp_dir(), start)
}

fn next(events: &mut UnboundedReceiver<AgentEvent>) -> AgentEvent {
    futures_executor::block_on(events.next()).expect("事件流提前结束")
}

#[test]
fn asks_before_acting_and_reports_the_turn() {
    let (agent, mut events) = start("ok", None);
    agent.prompt("你好".to_string());
    let AgentEvent::Ready {
        id,
        options,
        context_lost,
        steering,
    } = next(&mut events)
    else {
        panic!("应先就绪");
    };
    assert_eq!((id.as_str(), context_lost, steering), ("new", false, true));
    assert_eq!(
        options[0].current, "default",
        "默认的自动模式要改成逐项审批"
    );
    assert_eq!(next(&mut events), AgentEvent::TurnStarted);
    assert_eq!(
        next(&mut events),
        AgentEvent::Text {
            message: None,
            text: "你好".into()
        }
    );
    let AgentEvent::Permission(request) = next(&mut events) else {
        panic!("应请求审批");
    };
    assert_eq!(request.choices[0].kind, ChoiceKind::AllowOnce);
    agent.answer(request.key, Some(request.choices[0].id.clone()));
    let AgentEvent::Tool(tool) = next(&mut events) else {
        panic!("应更新工具");
    };
    assert_eq!(tool.status, Some(ToolStatus::Completed));
    assert_eq!(next(&mut events), AgentEvent::TurnEnded(TurnEnd::Done));
}

/// 没有权限方式的工具由 Nova 代管，设置不发给对方，默认每次都问。
#[test]
fn nova_decides_for_tools_without_modes() {
    let (agent, mut events) = start_kind(AgentKind::Grok, "locked", None);
    agent.prompt("一".to_string());
    let AgentEvent::Ready { options, .. } = next(&mut events) else {
        panic!("应先就绪");
    };
    assert_eq!(options[0].category, "mode");
    assert_eq!(options[0].current, "acceptEdits");
    assert_eq!(next(&mut events), AgentEvent::TurnStarted);
    next(&mut events);
    let AgentEvent::Permission(request) = next(&mut events) else {
        panic!("说不清改什么文件时仍要询问");
    };
    agent.answer(request.key, Some("yes".into()));
    next(&mut events);
    assert_eq!(next(&mut events), AgentEvent::TurnEnded(TurnEnd::Done));

    agent.set_option("mode".into(), "bypassPermissions".into());
    let AgentEvent::Options(options) = next(&mut events) else {
        panic!("应更新选项");
    };
    assert_eq!(options[0].current, "bypassPermissions");
    agent.prompt("二".to_string());
    assert_eq!(next(&mut events), AgentEvent::TurnStarted);
    next(&mut events);
    assert!(matches!(next(&mut events), AgentEvent::Tool(_)));
    assert_eq!(next(&mut events), AgentEvent::TurnEnded(TurnEnd::Done));
}

#[test]
fn additions_reach_the_running_turn_or_start_the_next() {
    let (agent, mut events) = start("steer", None);
    agent.prompt("一".to_string());
    assert!(
        matches!(next(&mut events), AgentEvent::Ready { options, .. }
        if options[1].current == "big")
    );
    assert_eq!(next(&mut events), AgentEvent::TurnStarted);
    let AgentEvent::Question(question) = next(&mut events) else {
        panic!("应提问");
    };
    let answer = FieldAnswer {
        text: "答".into(),
        ..Default::default()
    };
    agent.reply(question.key, Some(vec![answer]));
    agent.prompt("二".to_string());
    let AgentEvent::Question(late) = next(&mut events) else {
        panic!("应再次提问");
    };
    assert_eq!(next(&mut events), AgentEvent::Withdrawn(late.key));
    agent.prompt("三".to_string());
    assert_eq!(next(&mut events), AgentEvent::TurnEnded(TurnEnd::Done));
    assert_eq!(next(&mut events), AgentEvent::TurnStarted);
    assert_eq!(
        next(&mut events),
        AgentEvent::Text {
            message: None,
            text: "三".into()
        }
    );
}

#[test]
fn cancel_rejects_waiting_approvals() {
    let (agent, mut events) = start("ok", None);
    agent.prompt("一".to_string());
    while !matches!(next(&mut events), AgentEvent::Permission(_)) {}
    agent.cancel();
    assert!(
        matches!(next(&mut events), AgentEvent::Tool(t) if t.status == Some(ToolStatus::Failed))
    );
    assert_eq!(next(&mut events), AgentEvent::TurnEnded(TurnEnd::Cancelled));
}

#[test]
fn lost_sessions_start_over_and_say_so() {
    let (_agent, mut events) = start("ok", Some("旧"));
    assert!(matches!(
        next(&mut events),
        AgentEvent::Ready {
            context_lost: true,
            ..
        }
    ));
}

#[test]
fn stops_when_approval_mode_is_refused() {
    let (agent, mut events) = start("locked", None);
    agent.prompt("一".to_string());
    let AgentEvent::Closed(reason) = next(&mut events) else {
        panic!("不能继续");
    };
    assert!(reason.contains("不允许"), "{reason}");
    assert!(futures_executor::block_on(events.next()).is_none());
}

#[test]
fn asks_to_log_in() {
    let (agent, mut events) = start("login", None);
    let AgentEvent::LoginRequired(methods) = next(&mut events) else {
        panic!("应要求登录");
    };
    agent.login(methods[0].id.clone());
    assert_eq!(next(&mut events), AgentEvent::LoggedIn);
}

/// 用 Nova 账号时先设好服务再开会话；被拒绝时说明原因，不叫用户登录。
#[test]
fn uses_the_gateway_instead_of_an_account() {
    let (agent, mut events) = start_routed("routed");
    agent.prompt("一".to_string());
    assert!(matches!(next(&mut events), AgentEvent::Ready { .. }));
    assert_eq!(next(&mut events), AgentEvent::TurnStarted);
    let AgentEvent::Error(reason) = next(&mut events) else {
        panic!("应说明账号失效");
    };
    assert!(reason.contains("Nova 账号"), "{reason}");
    assert_eq!(next(&mut events), AgentEvent::TurnEnded(TurnEnd::Failed));

    let (_agent, mut events) = start_routed("login");
    assert!(matches!(next(&mut events), AgentEvent::Closed(r) if r.contains("Nova 账号")));
}

/// 适配器不支持换服务时停下，不能转而使用用户自己的账号。
#[test]
fn never_falls_back_to_the_account() {
    let (_agent, mut events) = start_routed("old");
    assert!(matches!(next(&mut events), AgentEvent::Closed(_)));
}

#[test]
fn explains_a_crash() {
    let (_agent, mut events) = start("crash", None);
    let AgentEvent::Closed(reason) = next(&mut events) else {
        panic!("应断开");
    };
    assert!(reason.contains("缺少依赖"), "{reason}");
}

#[test]
fn ends_an_agent_that_ignores_stop() {
    let (agent, mut events) = start("stubborn", None);
    agent.prompt("一".to_string());
    while next(&mut events) != AgentEvent::TurnStarted {}
    std::thread::sleep(Duration::from_millis(200));
    agent.cancel();
    assert!(matches!(next(&mut events), AgentEvent::Closed(_)));
}
