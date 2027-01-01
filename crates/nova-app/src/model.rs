use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

use gpui_kit::component::{Icon, IconName};
use nova_agents::Gateway;
use nova_core::{Backend, EventStream, Message, SessionEvent, event_channel, tr};
use nova_providers::{HttpBackend, Protocol, ProviderConfig};

use crate::{account, brand::Brand};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Provider {
    /// Nova 账号，登录后可以用各家模型。由 [`crate::account`] 配置，不在设置里填。
    Nova,
    #[default]
    DeepSeek,
    OpenAi,
    Anthropic,
    /// 其他 OpenAI 兼容接口。
    Custom,
}

impl Provider {
    pub const ALL: [Self; 5] = [
        Self::Nova,
        Self::DeepSeek,
        Self::OpenAi,
        Self::Anthropic,
        Self::Custom,
    ];
    /// 用户自己填地址和密钥的。
    pub const OWN_KEY: [Self; 4] = [Self::DeepSeek, Self::OpenAi, Self::Anthropic, Self::Custom];

    pub fn key(self) -> &'static str {
        match self {
            Self::Nova => "nova",
            Self::DeepSeek => "deepseek",
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::Custom => "custom",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.key() == key)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Nova => "Nova",
            Self::DeepSeek => "DeepSeek",
            Self::OpenAi => "OpenAI",
            Self::Anthropic => "Anthropic",
            Self::Custom => tr("自定义", "Custom"),
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Self::Nova => Icon::new(IconName::Bot),
            Self::DeepSeek => Brand::DeepSeek.icon(),
            Self::OpenAi => Brand::OpenAi.icon(),
            Self::Anthropic => Brand::Anthropic.icon(),
            Self::Custom => Icon::new(IconName::Globe),
        }
    }

    pub fn protocol(self) -> Protocol {
        match self {
            Self::Anthropic => Protocol::Anthropic,
            _ => Protocol::OpenAi,
        }
    }

    pub fn default_url(self) -> &'static str {
        match self {
            Self::DeepSeek => "https://api.deepseek.com",
            Self::OpenAi => "https://api.openai.com/v1",
            Self::Anthropic => "https://api.anthropic.com",
            Self::Nova | Self::Custom => "",
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            Self::DeepSeek => "deepseek-flash",
            Self::OpenAi => "gpt-6.2-sol",
            Self::Anthropic => "claude-opus-5-6",
            Self::Nova | Self::Custom => "",
        }
    }
}

/// 已经可以使用的模型，设置界面和 Nova 账号写入，所有会话共用。
#[derive(Default)]
pub struct Models {
    pub active: Provider,
    pub ready: BTreeMap<Provider, ProviderConfig>,
    /// 各家已存的密钥可以使用的模型。没有查到的不在里面。
    pub available: BTreeMap<Provider, Vec<String>>,
    /// 已经登录的 Nova 账号。
    pub service: Option<Gateway>,
    /// Claude Code 和 Codex 用它们自己登录的账号，不用 Nova 账号。
    pub own_agent_login: bool,
}

impl Models {
    /// Claude Code 和 Codex 要用的服务。`None` 表示用它们自己登录的账号。
    pub fn agent_gateway(&self) -> Option<Gateway> {
        self.service.clone().filter(|_| !self.own_agent_login)
    }

    /// 当前选中的模型，例如“OpenAI · gpt-6.2-sol”。
    pub fn active_label(&self) -> Option<String> {
        let config = self.ready.get(&self.active)?;
        Some(format!("{} · {}", self.active.label(), config.model()))
    }
}

pub type SharedModels = Rc<RefCell<Models>>;

/// 起标题时，每条消息最多给模型看这么多字。
const TITLE_EXCERPT: usize = 400;

pub struct ModelBackend {
    models: SharedModels,
}

impl ModelBackend {
    pub fn new(models: SharedModels) -> Self {
        Self { models }
    }
}

impl Backend for ModelBackend {
    fn model(&self) -> Option<String> {
        self.models.borrow().active_label()
    }

    fn title(&self, history: &[Message]) -> Option<EventStream> {
        let excerpt: Vec<String> = history
            .iter()
            .map(|message| message.text.chars().take(TITLE_EXCERPT).collect())
            .collect();
        let prompt = tr(
            "给下面的对话起一个标题，不超过 12 个字，让人一眼看出在谈什么。只回答标题，不加引号和句号。",
            "Write a title of at most 6 words for the conversation below, in its language. Reply with the title only.",
        );
        let prompt = format!("{prompt}\n\n{}", excerpt.join("\n\n"));
        Some(self.start(&[Message::user(prompt)]))
    }

    fn start(&self, history: &[Message]) -> EventStream {
        let models = self.models.borrow();
        if let Some(config) = models.ready.get(&models.active) {
            return HttpBackend::new(config.clone()).start(history);
        }
        let (tx, rx) = event_channel();
        let reason = if models.service.is_some() && models.active == Provider::Nova {
            tr(
                "Nova 账号正在准备，请过几秒再试，或者换一个模型",
                "Your Nova account is getting ready. Try again in a few seconds, or choose another model",
            )
        } else if account::is_offered() {
            tr(
                "请先在左下角登录 Nova，或在设置里填写自己的 API 密钥",
                "Sign in to Nova at the bottom left, or add your own API key in Settings",
            )
        } else {
            tr(
                "请先在设置里填写 API 密钥",
                "Add an API key in Settings first",
            )
        };
        let _ = tx.unbounded_send(SessionEvent::Failed(reason.into()));
        rx
    }
}
