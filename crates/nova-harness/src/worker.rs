use nova_providers::{ProviderConfig, Usage, complete};

use crate::Price;

/// 一次回答。出错时 `text` 可能是写了一半的内容。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
    pub usage: Option<Usage>,
    /// 实际回答的模型，由接口报告。
    pub model: Option<String>,
    pub error: Option<String>,
}

/// 能回答问题的一家 AI。以后也可以是 Claude Code 或 Codex。
pub trait Worker {
    /// 请求的模型名，也给用户看。
    fn name(&self) -> &str;
    fn price(&self) -> Price;
    fn ask(&self, prompt: &str, max_output: u32) -> Reply;
}

/// 直接调用模型接口。
pub struct HttpWorker {
    pub config: ProviderConfig,
    pub price: Price,
}

impl Worker for HttpWorker {
    fn name(&self) -> &str {
        self.config.model()
    }

    fn price(&self) -> Price {
        self.price
    }

    fn ask(&self, prompt: &str, max_output: u32) -> Reply {
        let completion = complete(&self.config, prompt, max_output);
        Reply {
            text: completion.text,
            usage: completion.usage,
            model: completion.model,
            error: completion.error,
        }
    }
}
