//! 在普通聊天之外再加的东西：规则，以及除了查附件以外的工具。bot 用。

use std::{future::Future, pin::Pin, sync::Arc};

use nova_core::{EventSender, Message};
use serde_json::Value;

use crate::{ProviderConfig, RequestError};

/// 提供给模型的一个工具：名称、用途和参数。
pub type Tool = (&'static str, &'static str, Value);

/// 工具的结果。做不成也是文字，模型看了会换个办法或者告诉用户。
pub type Answer<'a> = Pin<Box<dyn Future<Output = String> + Send + 'a>>;

pub trait Tools: Send + Sync {
    fn definitions(&self) -> Vec<Tool>;
    /// 在思考过程里显示的一行，让用户知道正在做什么。为空时不显示。
    fn describe(&self, name: &str, arguments: &Value) -> String;
    /// 同一轮里的几个要求会同时进行。
    fn call<'a>(&'a self, name: &'a str, arguments: &'a Value) -> Answer<'a>;
}

#[derive(Clone, Default)]
pub struct Extras {
    /// 放在对话最前面的规则，用户看不到。
    pub system: String,
    pub tools: Option<Arc<dyn Tools>>,
}

impl Extras {
    pub(crate) fn definitions(&self) -> Vec<Tool> {
        self.tools
            .as_ref()
            .map_or_else(Vec::new, |t| t.definitions())
    }
}

/// 请求一条回复，内容从 `tx` 发出，但不发“完成”和“失败”。一定要在 [`crate::stream`] 里用。
pub async fn reply(
    config: &ProviderConfig,
    history: &[Message],
    extras: &Extras,
    tx: &EventSender,
) -> Result<(), RequestError> {
    crate::http::run(config, history, extras, tx).await
}
