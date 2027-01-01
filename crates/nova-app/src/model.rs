use std::{cell::RefCell, rc::Rc};

use nova_core::{Backend, EventStream, Message, SessionEvent, event_channel};
use nova_providers::{OpenAiCompatible, ProviderConfig};

/// 当前模型配置，设置界面写入，所有会话共用。
pub type SharedConfig = Rc<RefCell<Option<ProviderConfig>>>;

pub struct ModelBackend {
    config: SharedConfig,
}

impl ModelBackend {
    pub fn new(config: SharedConfig) -> Self {
        Self { config }
    }
}

impl Backend for ModelBackend {
    fn start(&self, history: &[Message]) -> EventStream {
        if let Some(config) = self.config.borrow().clone() {
            return OpenAiCompatible::new(config).start(history);
        }
        let (tx, rx) = event_channel();
        let _ = tx.unbounded_send(SessionEvent::Failed("请先在设置里填写 API 密钥".into()));
        rx
    }
}
