//! 用一个假的适配器进程测试客户端。

use std::{
    io::{BufRead as _, Write as _},
    time::Duration,
};

use futures_channel::mpsc::UnboundedReceiver;
use futures_util::StreamExt as _;
use nova_agents::{
    AgentCommand, AgentEvent, AgentHandle, AgentKind, ChoiceKind, Gateway, ToolStatus, TurnEnd,
    connect,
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
            "currentValue": current, "options": [{"value": "default", "name": "Manual"}]}])
    };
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
                assert_eq!(message["params"]["value"], "default");
                reply(json!({"configOptions": mode("default")}));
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
    start_with(scenario, resume, None)
}

fn start_routed(scenario: &str) -> (AgentHandle, UnboundedReceiver<AgentEvent>) {
    let gateway = Gateway {
        url: "https://service.invalid".into(),
        key: "test-key".into(),
    };
    start_with(scenario, None, Some(gateway))
}

fn start_with(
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
    connect(
        AgentKind::Claude,
        command,
        std::env::temp_dir(),
        resume.map(Into::into),
        gateway,
    )
}

fn next(events: &mut UnboundedReceiver<AgentEvent>) -> AgentEvent {
    futures_executor::block_on(events.next()).expect("事件流提前结束")
}

#[test]
fn asks_before_acting_and_reports_the_turn() {
    let (agent, mut events) = start("ok", None);
    agent.prompt("你好".into());
    let AgentEvent::Ready {
        id,
        options,
        context_lost,
    } = next(&mut events)
    else {
        panic!("应先就绪");
    };
    assert_eq!((id.as_str(), context_lost), ("new", false));
    assert_eq!(
        options[0].current, "default",
        "默认的自动模式要改成逐项审批"
    );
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

#[test]
fn cancel_rejects_waiting_approvals() {
    let (agent, mut events) = start("ok", None);
    agent.prompt("一".into());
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
    agent.prompt("一".into());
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

/// 用设置里的密钥时先设好服务再开会话；密钥被拒绝时说明原因，不叫用户登录。
#[test]
fn uses_the_gateway_instead_of_an_account() {
    let (agent, mut events) = start_routed("routed");
    agent.prompt("一".into());
    assert!(matches!(next(&mut events), AgentEvent::Ready { .. }));
    let AgentEvent::Error(reason) = next(&mut events) else {
        panic!("应说明密钥无效");
    };
    assert!(reason.contains("密钥"), "{reason}");
    assert_eq!(next(&mut events), AgentEvent::TurnEnded(TurnEnd::Failed));

    let (_agent, mut events) = start_routed("login");
    assert!(matches!(next(&mut events), AgentEvent::Closed(r) if r.contains("密钥")));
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
    agent.prompt("一".into());
    next(&mut events);
    std::thread::sleep(Duration::from_millis(200));
    agent.cancel();
    assert!(matches!(next(&mut events), AgentEvent::Closed(_)));
}
