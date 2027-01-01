use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

use gpui_kit::component::{Icon, IconName};
use nova_core::{Backend, EventStream, Message, SessionEvent, event_channel, tr};
use nova_providers::{HttpBackend, Protocol, ProviderConfig};

use crate::brand::Brand;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Provider {
    #[default]
    DeepSeek,
    OpenAi,
    Anthropic,
    /// 其他 OpenAI 兼容接口。
    Custom,
}

impl Provider {
    pub const ALL: [Self; 4] = [Self::DeepSeek, Self::OpenAi, Self::Anthropic, Self::Custom];

    pub fn key(self) -> &'static str {
        match self {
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
            Self::DeepSeek => "DeepSeek",
            Self::OpenAi => "OpenAI",
            Self::Anthropic => "Anthropic",
            Self::Custom => tr("自定义", "Custom"),
        }
    }

    pub fn icon(self) -> Icon {
        match self {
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
            Self::Custom => "",
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            Self::DeepSeek => "deepseek-flash",
            Self::OpenAi => "gpt-6.2-sol",
            Self::Anthropic => "claude-opus-5-6",
            Self::Custom => "",
        }
    }
}

/// 已经可以使用的模型，设置界面写入，所有会话共用。
#[derive(Default)]
pub struct Models {
    pub active: Provider,
    pub ready: BTreeMap<Provider, ProviderConfig>,
    /// 各家已存的密钥可以使用的模型。没有查到的不在里面。
    pub available: BTreeMap<Provider, Vec<String>>,
}

impl Models {
    /// 当前选中的模型，例如“OpenAI · gpt-6.2-sol”。
    pub fn active_label(&self) -> Option<String> {
        let config = self.ready.get(&self.active)?;
        Some(format!("{} · {}", self.active.label(), config.model()))
    }
}

pub type SharedModels = Rc<RefCell<Models>>;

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

    fn start(&self, history: &[Message]) -> EventStream {
        let models = self.models.borrow();
        if let Some(config) = models.ready.get(&models.active) {
            return HttpBackend::new(config.clone()).start(history);
        }
        let (tx, rx) = event_channel();
        let _ = tx.unbounded_send(SessionEvent::Failed(
            tr(
                "请先在设置里填写 API 密钥",
                "Add an API key in Settings first",
            )
            .into(),
        ));
        rx
    }
}
