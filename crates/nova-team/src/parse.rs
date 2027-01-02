//! 从回复里读出分工和检查结果。模型常在前后加别的话，所以找里面的 JSON。

use serde::Deserialize;
use serde_json::{Deserializer, Value};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Job {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub who: String,
    pub task: String,
    /// 要等哪几件做完，从 1 开始数。
    #[serde(default)]
    pub after: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Findings {
    pub ok: bool,
    #[serde(default)]
    pub summary: String,
    pub problems: Vec<String>,
}

/// 最后一个带有 `key` 的 JSON 对象。
fn object(text: &str, key: &str) -> Option<Value> {
    let (mut found, mut from) = (None, 0);
    while let Some(start) = text[from..].find('{').map(|at| from + at) {
        let mut values = Deserializer::from_str(&text[start..]).into_iter::<Value>();
        from = match values.next() {
            Some(Ok(value)) => {
                let end = start + values.byte_offset();
                if value.get(key).is_some() {
                    found = Some(value);
                }
                end
            }
            _ => start + 1,
        };
    }
    found
}

pub fn jobs(text: &str) -> Option<Vec<Job>> {
    let jobs = object(text, "jobs")?["jobs"].take();
    let jobs: Vec<Job> = serde_json::from_value(jobs).ok()?;
    let usable = !jobs.is_empty() && jobs.iter().all(|job| !job.task.trim().is_empty());
    usable.then_some(jobs)
}

pub fn findings(text: &str) -> Option<Findings> {
    let mut findings: Findings = serde_json::from_value(object(text, "problems")?).ok()?;
    findings
        .problems
        .retain(|problem| !problem.trim().is_empty());
    // 说没问题却列了问题，或者反过来，都不能当成通过。
    (findings.ok == findings.problems.is_empty()).then_some(findings)
}

/// 结论自相矛盾时给用户看的话，不带 JSON 格式。
pub fn unclear(text: &str) -> Option<String> {
    let found = object(text, "problems")?;
    let problems = found["problems"].as_array().into_iter().flatten();
    let lines: Vec<_> = std::iter::once(&found["summary"])
        .chain(problems)
        .filter_map(|line| line.as_str().map(str::trim))
        .filter(|line| !line.is_empty())
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_last_answer_between_other_text() {
        let text = r#"先看 {a} 和 {"jobs": []}。
            ```json
            {"jobs": [{"title": "页面", "who": "codex", "task": "写 {页面}", "after": []}, {"task": "二", "after": [1]}]}
            ```
            就这样 {"#;
        let found = jobs(text).unwrap();
        assert_eq!((found[0].who.as_str(), found[1].after[0]), ("codex", 1));
        assert!(jobs("没有").is_none());
        assert!(jobs(r#"{"jobs": []}"#).is_none());
        assert!(jobs(r#"{"jobs": [{"task": " "}]}"#).is_none());

        let good = findings(r#"{"ok": true, "summary": "好", "problems": []}"#).unwrap();
        assert!(good.ok);
        assert!(findings(r#"{"ok": true, "problems": ["坏了"]}"#).is_none());
        let unsure = r#"{"ok": false, "summary": "没法检查", "problems": []}"#;
        assert!(findings(unsure).is_none());
        assert_eq!(unclear(unsure).as_deref(), Some("没法检查"));
        assert!(unclear("没有").is_none());
        assert!(findings(r#"{"problems": []}"#).is_none());
    }
}
