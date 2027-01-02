use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

use gpui_kit::component::{Icon, IconName};
use nova_agents::{AgentKind, Gateway};
use nova_core::{Backend, Drawing, EventStream, Message, SessionEvent, event_channel, tr};
use nova_providers::{DrawingOptions, HttpBackend, ModelList, Protocol, ProviderConfig, draw_with};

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
    pub available: BTreeMap<Provider, ModelList>,
    /// 用户选的画图模型。没选过或已经不能用时，由 [`drawing`](Self::drawing) 选一个。
    pub drawing_choice: Option<(Provider, String)>,
    /// 已经登录的 Nova 账号。
    pub service: Option<Gateway>,
    /// Claude Code 和 Codex 用它们自己登录的账号，不用 Nova 账号。
    pub own_agent_login: bool,
}

impl Models {
    /// 这个工具要用的服务。`None` 表示用它自己登录的账号。
    pub fn agent_gateway(&self, kind: AgentKind) -> Option<Gateway> {
        let routed = kind.takes_gateway() && !self.own_agent_login;
        self.service.clone().filter(|_| routed)
    }

    /// 当前选中的模型，例如“OpenAI · gpt-6.2-sol”。
    pub fn active_label(&self) -> Option<String> {
        let config = self.ready.get(&self.active)?;
        Some(label(self.active, config.model()))
    }

    /// 可以画图的提供商和它们的模型，正在聊天用的那家在前。
    pub fn drawing_models(&self) -> Vec<(Provider, Vec<String>)> {
        self.models_for(|list| &list.images)
    }

    /// 可以做视频的，排列方法相同。
    pub fn film_models(&self) -> Vec<(Provider, Vec<String>)> {
        self.models_for(|list| &list.videos)
    }

    fn models_for(&self, kind: fn(&ModelList) -> &Vec<String>) -> Vec<(Provider, Vec<String>)> {
        let mut found: Vec<_> = self
            .available
            .iter()
            .filter(|(provider, list)| self.ready.contains_key(provider) && !kind(list).is_empty())
            .map(|(provider, list)| (*provider, kind(list).clone()))
            .collect();
        found.sort_by_key(|(provider, _)| *provider != self.active);
        found
    }

    /// 画图用的模型。
    pub fn drawing(&self) -> Option<(Provider, String)> {
        let models = self.drawing_models();
        let chosen = self.drawing_choice.as_ref().filter(|(provider, model)| {
            models
                .iter()
                .any(|(known, names)| known == provider && names.contains(model))
        });
        chosen.cloned().or_else(|| {
            // 先选功能全的：能圈选修改的，再是能改图的，都没有就用最新的。
            let all = models
                .into_iter()
                .flat_map(|(provider, names)| names.into_iter().map(move |name| (provider, name)));
            all.min_by_key(|(_, name)| {
                let options = DrawingOptions::of(name);
                (!options.area, options.pictures == 0)
            })
        })
    }
}

/// 显示在回复旁边的模型名称。
fn label(provider: Provider, model: &str) -> String {
    format!("{} · {model}", provider.label())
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

    fn drawing_model(&self) -> Option<String> {
        let (provider, model) = self.models.borrow().drawing()?;
        Some(label(provider, &model))
    }

    fn can_draw(&self, model: &str) -> bool {
        let models = self.models.borrow().drawing_models();
        models
            .iter()
            .any(|(provider, names)| names.iter().any(|name| label(*provider, name) == model))
    }

    fn can_rework(&self) -> bool {
        let model = self.models.borrow().drawing();
        model.is_some_and(|(_, model)| DrawingOptions::of(&model).pictures > 0)
    }

    fn draw(&self, drawing: Drawing) -> Option<EventStream> {
        let models = self.models.borrow();
        let (provider, model) = models.drawing()?;
        let config = models.ready.get(&provider)?.with_model(&model);
        Some(draw_with(config, drawing))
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
