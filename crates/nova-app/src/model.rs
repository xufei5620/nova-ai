use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

use gpui_kit::component::{Icon, IconName};
use nova_agents::Gateway;
use nova_core::{Backend, EventStream, Message, SessionEvent, event_channel, tr};
use nova_providers::{HttpBackend, Protocol, ProviderConfig};

use crate::brand::Brand;

/// 自有模型服务的名称和根地址，编译时用环境变量填入，代码里不写具体地址。
/// 没填地址时由用户在设置里填写。
const SERVICE_NAME: Option<&str> = option_env!("NOVA_SERVICE_NAME");
const SERVICE_URL: Option<&str> = option_env!("NOVA_SERVICE_URL");

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Provider {
    /// 自有的模型服务，一个密钥可以用各家模型，编程也走它。
    Nova,
    DeepSeek,
    OpenAi,
    Anthropic,
    /// 其他 OpenAI 兼容接口。
    Custom,
}

impl Default for Provider {
    /// 带了服务地址的版本，新用户从自有服务开始。
    fn default() -> Self {
        if Self::Nova.default_url().is_empty() {
            Self::DeepSeek
        } else {
            Self::Nova
        }
    }
}

/// 服务的根地址：去掉末尾的 `/` 和 `/v1`，用户从别处复制来的地址常带着它们。
pub fn service_root(url: &str) -> &str {
    let url = url.trim().trim_end_matches('/');
    url.strip_suffix("/v1").unwrap_or(url).trim_end_matches('/')
}

impl Provider {
    pub const ALL: [Self; 5] = [
        Self::Nova,
        Self::DeepSeek,
        Self::OpenAi,
        Self::Anthropic,
        Self::Custom,
    ];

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
            Self::Nova => SERVICE_NAME
                .filter(|name| !name.is_empty())
                .unwrap_or("Nova"),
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
            Self::Nova => service_root(SERVICE_URL.unwrap_or_default()),
            Self::DeepSeek => "https://api.deepseek.com",
            Self::OpenAi => "https://api.openai.com/v1",
            Self::Anthropic => "https://api.anthropic.com",
            Self::Custom => "",
        }
    }

    /// 程序自带地址，用户不用填写也不能改。
    pub fn has_fixed_url(self) -> bool {
        self == Self::Nova && !self.default_url().is_empty()
    }

    /// 设置里的地址对应的接口地址。自有服务只填根地址。
    pub fn api_url(self, url: &str) -> String {
        match self {
            Self::Nova if !url.is_empty() => format!("{}/v1", service_root(url)),
            _ => url.into(),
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

/// 已经可以使用的模型，设置界面写入，所有会话共用。
pub struct Models {
    pub active: Provider,
    pub ready: BTreeMap<Provider, ProviderConfig>,
    /// 各家已存的密钥可以使用的模型。没有查到的不在里面。
    pub available: BTreeMap<Provider, Vec<String>>,
    /// 已经配置好的自有服务。
    pub service: Option<Gateway>,
    /// 编程是否走自有服务。关掉后用 Claude Code 和 Codex 自己登录的账号。
    pub service_for_agents: bool,
}

impl Default for Models {
    fn default() -> Self {
        Self {
            active: Provider::default(),
            ready: BTreeMap::new(),
            available: BTreeMap::new(),
            service: None,
            service_for_agents: true,
        }
    }
}

impl Models {
    /// 编程任务要用的服务。`None` 表示用智能体自己的账号。
    pub fn agent_gateway(&self) -> Option<Gateway> {
        self.service.clone().filter(|_| self.service_for_agents)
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

#[cfg(test)]
mod tests {
    use super::{Provider, service_root};

    #[test]
    fn accepts_a_service_address_in_any_common_form() {
        for url in [
            "https://service.invalid",
            " https://service.invalid/ ",
            "https://service.invalid/v1",
            "https://service.invalid/v1/",
        ] {
            assert_eq!(service_root(url), "https://service.invalid");
            assert_eq!(Provider::Nova.api_url(url), "https://service.invalid/v1");
        }
        assert_eq!(Provider::Nova.api_url(""), "");
        assert_eq!(
            Provider::Custom.api_url("https://a.invalid"),
            "https://a.invalid"
        );
    }
}
