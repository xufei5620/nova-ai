use nova_providers::{ProviderConfig, Usage, complete};

use crate::Price;

/// 一次回答。出错时 `text` 可能是写了一半的内容。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
    pub usage: Option<Usage>,
    pub error: Option<String>,
}

/// 能回答问题的一家 AI。以后也可以是 Claude Code 或 Codex。
pub trait Worker {
    /// 给用户看的名字。
    fn name(&self) -> &str;
    /// 哪一家。写和查是同一家时，验收单会说明。
    fn vendor(&self) -> &str;
    fn price(&self) -> Price;
    fn ask(&self, prompt: &str, max_output: u32) -> Reply;
}

/// 直接调用模型接口。
pub struct HttpWorker {
    pub config: ProviderConfig,
    pub vendor: String,
    pub price: Price,
}

impl Worker for HttpWorker {
    fn name(&self) -> &str {
        self.config.model()
    }

    fn vendor(&self) -> &str {
        &self.vendor
    }

    fn price(&self) -> Price {
        self.price
    }

    fn ask(&self, prompt: &str, max_output: u32) -> Reply {
        let completion = complete(&self.config, prompt, max_output);
        Reply {
            text: completion.text,
            usage: completion.usage,
            error: completion.error,
        }
    }
}
