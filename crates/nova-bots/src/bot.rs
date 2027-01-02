use nova_core::tr;
use serde::{Deserialize, Serialize};

/// bot 除了聊天还能做什么。没有打开的，代码里就不给它对应的工具。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ability {
    /// 搜新闻、读网页和订阅源。
    Web,
    /// 读邮箱、写回信草稿。发送要用户点。
    Mail,
    /// 替用户起草新的 bot。存不存由用户定。
    Design,
}

impl Ability {
    /// 用户可以自己开关的。
    pub const ALL: [Self; 2] = [Self::Web, Self::Mail];

    pub fn key(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Mail => "mail",
            Self::Design => "design",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        [Self::Web, Self::Mail, Self::Design]
            .into_iter()
            .find(|ability| ability.key() == key)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Web => tr("上网找资料", "Look things up online"),
            Self::Mail => tr("看邮箱、写回信草稿", "Read mail and draft replies"),
            Self::Design => tr("帮你做新的 bot", "Make new bots for you"),
        }
    }
}

/// 可以给哪些 bot 传话。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Friends {
    /// 自己一个人做。
    #[default]
    Nobody,
    Everyone,
    /// 只找这些，里面是 bot 编号。
    Some(Vec<String>),
}

/// 固定用某一个模型。没指定时跟着聊天用的走。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelChoice {
    pub provider: String,
    pub model: String,
}

/// 一份说明书。以后的版本可能加内容，旧数据里没有的用默认值。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Bot {
    pub id: String,
    pub name: String,
    /// 一句话说明能帮什么忙。别的 bot 也靠它决定要不要来找。
    pub purpose: String,
    /// 怎么做。发给模型的规则。
    pub instructions: String,
    /// 打开时给用户点的例子。
    pub starters: Vec<String>,
    pub abilities: Vec<Ability>,
    pub friends: Friends,
    pub model: Option<ModelChoice>,
    /// 可以直接读的网址，例如常看的网站和订阅源。
    pub sources: Vec<String>,
    /// 写完以后再独立查一遍。
    pub check: bool,
    /// 由谁来查。没指定时用回答的那个模型。
    pub checker: Option<ModelChoice>,
    /// 从别人那里导入的。
    pub imported: bool,
}

/// 名字太长，卡片和侧边栏放不下。
pub const MAX_NAME: usize = 30;

impl Bot {
    pub fn can(&self, ability: Ability) -> bool {
        self.abilities.contains(&ability)
    }

    pub fn may_ask(&self, other: &str) -> bool {
        other != self.id
            && match &self.friends {
                Friends::Nobody => false,
                Friends::Everyone => true,
                Friends::Some(ids) => ids.iter().any(|id| id == other),
            }
    }

    /// 保存前整理：去掉空白和空行，名字不过长。
    pub fn tidy(mut self) -> Self {
        let line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        self.name = line(&self.name).chars().take(MAX_NAME).collect();
        self.purpose = line(&self.purpose);
        self.instructions = self.instructions.trim().into();
        for list in [&mut self.starters, &mut self.sources] {
            *list = list.iter().map(|text| line(text)).collect();
            list.retain(|text| !text.is_empty());
        }
        self
    }

    pub fn encode(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn decode(data: &str) -> Option<Self> {
        serde_json::from_str(data).ok()
    }
}

/// 在 `names` 里不重复的名字，重复时加上编号。传话靠名字认人。
pub fn unique_name(name: &str, names: &[&str]) -> String {
    if !names.contains(&name) {
        return name.into();
    }
    let numbered = (2..).map(|number| format!("{name} {number}"));
    numbered
        .into_iter()
        .find(|name| !names.contains(&name.as_str()))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_data_still_opens() {
        let bot = Bot::decode(r#"{"id":"a","name":"甲","later":1}"#).unwrap();
        assert_eq!((bot.name.as_str(), &bot.friends), ("甲", &Friends::Nobody));
        assert_eq!(Bot::decode(&bot.encode()), Some(bot));
    }

    #[test]
    fn keeps_names_apart() {
        assert_eq!(unique_name("甲", &["乙"]), "甲");
        assert_eq!(unique_name("甲", &["甲", "甲 2"]), "甲 3");
    }

    #[test]
    fn only_talks_to_friends() {
        let bot = |friends| Bot {
            id: "a".into(),
            friends,
            ..Bot::default()
        };
        assert!(bot(Friends::Everyone).may_ask("b"));
        assert!(!bot(Friends::Everyone).may_ask("a"), "不能找自己");
        assert!(!bot(Friends::Some(vec!["c".into()])).may_ask("b"));
    }
}
