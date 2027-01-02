//! 把智能体报告的错误说成看得懂的话，并告诉用户下一步怎么办。

use jiff::Timestamp;
use nova_core::tr;
use serde_json::Value;

/// 额度用完时的错误码。
const QUOTA_EXCEEDED: i64 = -32003;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
    /// 没有填服务的密钥。
    Key,
    Quota,
    /// 按量计费的账号没钱了，等也不会恢复。
    Balance,
    /// 只知道被拒绝，不知道原因。
    Refused,
    Busy,
    TooLong,
    Login,
    Model,
    Network,
    Other,
}

/// 第一行是说明和下一步，后面是原文。
pub(crate) fn explain(error: &Value) -> String {
    let message = error["message"].as_str().unwrap_or("?");
    let detail = match error["data"]["details"].as_str() {
        Some(details) => format!("{message}: {details}"),
        None => message.to_string(),
    };
    let reason = match classify(error) {
        Failure::Key => tr(
            "还没有 DeepSeek 的密钥。请打开设置，在“模型”里选 DeepSeek 并填好密钥，再发一条消息。",
            "There is no DeepSeek key yet. Open Settings, choose DeepSeek under Model and enter your key, then send a message.",
        )
        .into(),
        Failure::Quota => {
            let wait = error["data"]["resetsAt"].as_str().and_then(wait);
            format!(
                "{}{}{}",
                tr("账号的额度用完了", "Your plan limit has been reached"),
                wait.unwrap_or_default(),
                tr(
                    "。可以等恢复后点“继续”，或者先换另一个工具。",
                    ". Continue after it resets, or switch to another tool for now."
                )
            )
        }
        Failure::Balance => tr(
            "账号的余额不够了。请充值后再点“继续”，或者先换一个工具或账号。",
            "The account balance is too low. Top up and continue, or switch to another tool or account.",
        )
        .into(),
        Failure::Refused => tr(
            "模型服务拒绝了这次请求，可能是余额不够，或者账号没有权限。请检查账号，再点“继续”。",
            "The model service refused this request. The balance may be too low, or the account may lack access. Check the account, then continue.",
        )
        .into(),
        Failure::Busy => tr(
            "对方的服务现在太忙，请等一会儿再点“继续”。",
            "The service is busy. Wait a moment, then continue.",
        )
        .into(),
        Failure::TooLong => tr(
            "这个对话太长，放不下了。请新建一个任务，把还要做的事说一下。",
            "This conversation is too long. Start a new task and describe what is left to do.",
        )
        .into(),
        Failure::Login => tr(
            "登录已失效或账号没有使用权限。请重新登录，或换一个账号。",
            "You are signed out or this account has no access. Sign in again or use another account.",
        )
        .into(),
        Failure::Model => tr(
            "这个账号用不了现在选的模型。请在输入框旁换一个模型，再点“继续”。",
            "This account cannot use the selected model. Choose another model next to the input, then continue.",
        )
        .into(),
        Failure::Network => tr(
            "网络连不上。请检查网络或代理，再点“继续”。",
            "The network connection failed. Check your network or proxy, then continue.",
        )
        .into(),
        Failure::Other => return detail,
    };
    format!("{reason}\n{detail}")
}

pub(crate) fn missing_key(error: &Value) -> bool {
    classify(error) == Failure::Key
}

fn classify(error: &Value) -> Failure {
    if error["code"] == QUOTA_EXCEEDED {
        return Failure::Quota;
    }
    // 两个适配器各有一套分类，没有分类时只能看文字。
    let data = &error["data"];
    let kind = ["errorKind", "codexErrorInfo"]
        .into_iter()
        .map(|key| &data[key])
        .find(|kind| !kind.is_null())
        .map(Value::to_string)
        .unwrap_or_default();
    let text = format!("{kind} {} {}", error["message"], data["details"]).to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| text.contains(word));
    if has(&["no api key"]) {
        Failure::Key
    } else if has(&["余额", "剩余额度", "额度不足", "insufficient_user_quota"]) {
        Failure::Balance
    } else if has(&["\"httpstatuscode\":402", "\"httpstatuscode\":403"]) {
        Failure::Refused
    } else if has(&["\"httpstatuscode\":401"]) {
        Failure::Login
    } else if has(&[
        "billing",
        "limitexceeded",
        "usage limit",
        "credit balance",
        "insufficient_quota",
    ]) {
        Failure::Quota
    } else if has(&[
        "contextwindowexceeded",
        "prompt is too long",
        "context window",
        "context_length",
    ]) {
        Failure::TooLong
    } else if has(&[
        "authentication",
        "unauthorized",
        "oauth",
        "invalid api key",
        "forbidden",
    ]) {
        Failure::Login
    } else if has(&[
        "model_not_found",
        "model not found",
        "does not have access to model",
    ]) {
        Failure::Model
    } else if has(&[
        "overloaded",
        "rate_limit",
        "rate limit",
        "too many requests",
        "server_error",
    ]) {
        Failure::Busy
    } else if has(&[
        "connection",
        "disconnected",
        "enotfound",
        "etimedout",
        "econn",
        "fetch failed",
        "network",
        "transport_lost",
    ]) {
        Failure::Network
    } else {
        Failure::Other
    }
}

/// 离恢复还有多久。已经过了就不说。
fn wait(reset: &str) -> Option<String> {
    let reset: Timestamp = reset.parse().ok()?;
    let minutes = (reset.as_second() - Timestamp::now().as_second()) / 60 + 1;
    let (count, unit) = match minutes {
        ..1 => return None,
        1..90 => (minutes, tr("分钟", "minutes")),
        90..2880 => ((minutes + 30) / 60, tr("小时", "hours")),
        _ => ((minutes + 720) / 1440, tr("天", "days")),
    };
    Some(format!(
        "{}{count} {unit}{}",
        tr("，大约 ", ". It resets in about "),
        tr("后恢复", "")
    ))
}

#[cfg(test)]
mod tests {
    use jiff::{SignedDuration, Timestamp};
    use serde_json::json;

    use super::{Failure, classify, explain, wait};

    #[test]
    fn recognises_common_errors() {
        let kind = |error| classify(&error);
        assert_eq!(kind(json!({"code": -32003})), Failure::Quota);
        assert_eq!(
            kind(json!({"code": -32603, "data": {"errorKind": "overloaded"}})),
            Failure::Busy
        );
        assert_eq!(
            kind(json!({"data": {"codexErrorInfo": "contextWindowExceeded"}})),
            Failure::TooLong
        );
        assert_eq!(
            kind(
                json!({"data": {"codexErrorInfo": {"httpConnectionFailed": {"httpStatusCode": null}}}})
            ),
            Failure::Network
        );
        assert_eq!(
            kind(json!({"message": "API Error: fetch failed"})),
            Failure::Network
        );
        assert_eq!(
            kind(json!({"code": -32603, "message": "no API key for provider route \"x\""})),
            Failure::Key
        );
        // Claude Code 把余额不足归为登录失效，Codex 只给出状态码。
        assert_eq!(
            kind(
                json!({"message": "API Error: 403 预扣费额度失败, 用户剩余额度: ＄0.01",
                "data": {"errorKind": "authentication_failed"}})
            ),
            Failure::Balance
        );
        let status = |status: u32| {
            kind(json!({"message": "Internal error",
                "data": {"codexErrorInfo": {"httpConnectionFailed": {"httpStatusCode": status}}}}))
        };
        assert_eq!(status(403), Failure::Refused);
        assert_eq!(status(401), Failure::Login);
        assert_eq!(status(502), Failure::Network);
        assert_eq!(kind(json!({"message": "坏了"})), Failure::Other);
    }

    #[test]
    fn keeps_the_original_text_and_says_when_it_resets() {
        let after = |hours| (Timestamp::now() + SignedDuration::from_hours(hours)).to_string();
        let reset = after(3);
        let text =
            explain(&json!({"code": -32003, "message": "limit", "data": {"resetsAt": reset}}));
        assert!(text.contains('3') && text.ends_with("\nlimit"), "{text}");
        assert_eq!(wait("2020-01-01T00:00:00Z"), None);
        assert!(wait(&after(72)).unwrap().contains('3'));
        assert_eq!(explain(&json!({"message": "坏了"})), "坏了");
    }
}
