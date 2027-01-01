//! 从模型名判断是哪家公司的模型。
//!
//! 接口可以经过别的平台，Claude Code 也能接别家的模型，所以只看模型名，不看接在哪里。

/// 名字里的词以左边开头，就是右边这家。
const PREFIXES: [(&str, &str); 26] = [
    ("claude", "anthropic"),
    ("anthropic", "anthropic"),
    ("gpt", "openai"),
    ("chatgpt", "openai"),
    ("codex", "openai"),
    ("openai", "openai"),
    ("deepseek", "deepseek"),
    ("gemini", "google"),
    ("gemma", "google"),
    ("google", "google"),
    ("grok", "xai"),
    ("xai", "xai"),
    ("qwen", "alibaba"),
    ("qwq", "alibaba"),
    ("glm", "zhipu"),
    ("chatglm", "zhipu"),
    ("zhipu", "zhipu"),
    ("kimi", "moonshot"),
    ("moonshot", "moonshot"),
    ("doubao", "bytedance"),
    ("ernie", "baidu"),
    ("hunyuan", "tencent"),
    ("minimax", "minimax"),
    ("mistral", "mistral"),
    ("mixtral", "mistral"),
    ("llama", "meta"),
];

/// 哪家公司的模型，用小写英文编号。认不出，或名字里有两家（例如用一家的回答训练另一家的模型），都是 `None`。
pub fn vendor_of(model: &str) -> Option<&'static str> {
    let model = model.to_ascii_lowercase();
    let mut found = None;
    for word in model.split(|c: char| !c.is_ascii_alphanumeric()) {
        let vendor = PREFIXES
            .iter()
            .find(|(prefix, _)| word.starts_with(prefix))
            .map(|(_, vendor)| *vendor)
            .or(["o1", "o3", "o4"].contains(&word).then_some("openai"));
        match (vendor, found) {
            (Some(vendor), Some(other)) if vendor != other => return None,
            (Some(_), _) => found = vendor,
            _ => {}
        }
    }
    found
}

/// 写和查是不是两家。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Independence {
    Different,
    Same,
    /// 有一边认不出是哪家，不能当作两家。
    Unknown,
}

impl Independence {
    /// 每一边用过的全部模型。
    pub(crate) fn of(writers: &[Option<&str>], checkers: &[Option<&str>]) -> Self {
        if writers
            .iter()
            .flatten()
            .any(|writer| checkers.contains(&Some(writer)))
        {
            Self::Same
        } else if writers.is_empty()
            || checkers.is_empty()
            || writers.contains(&None)
            || checkers.contains(&None)
        {
            Self::Unknown
        } else {
            Self::Different
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goes_by_the_model_name() {
        for (model, vendor) in [
            ("claude-opus-5-6", Some("anthropic")),
            ("us.anthropic.claude-sonnet-5-6-v1:0", Some("anthropic")),
            ("openai/o3-mini", Some("openai")),
            ("Qwen3-Max", Some("alibaba")),
            ("deepseek-r1-distill-qwen-32b", None),
            ("my-model-o1x", None),
        ] {
            assert_eq!(vendor_of(model), vendor, "{model}");
        }
    }

    #[test]
    fn one_shared_or_unknown_model_is_enough_to_doubt() {
        let of = Independence::of;
        assert_eq!(of(&[Some("a")], &[Some("b")]), Independence::Different);
        assert_eq!(
            of(&[Some("a"), None], &[Some("b"), Some("a")]),
            Independence::Same
        );
        assert_eq!(of(&[Some("a")], &[Some("b"), None]), Independence::Unknown);
        assert_eq!(of(&[Some("a")], &[]), Independence::Unknown);
    }
}
