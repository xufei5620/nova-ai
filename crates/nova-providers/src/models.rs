//! 查询一个密钥可以使用的模型。

use std::{cmp::Reverse, collections::HashSet, time::Duration};

use nova_core::tr;
use reqwest::StatusCode;
use serde::Deserialize;

use crate::{
    anthropic,
    http::{
        ConfigError, Protocol, client, describe_network, describe_status, endpoint, runtime,
        unreadable,
    },
};

const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Deserialize)]
struct ModelList {
    data: Vec<Model>,
}

#[derive(Deserialize)]
struct Model {
    id: String,
    /// OpenAI 兼容接口的创建时间。Anthropic 本来就按新旧排列，没有这一项。
    #[serde(default)]
    created: Option<f64>,
    #[serde(default)]
    output_modalities: Option<Vec<String>>,
    /// 有的聚合服务会说明每个模型支持哪些接口。
    #[serde(default)]
    supported_endpoint_types: Option<Vec<String>>,
}

/// 向接口查询模型，去掉不能聊天的，新的在前。可以在任何线程上等待。
pub async fn list_models(
    protocol: Protocol,
    base_url: &str,
    api_key: &str,
) -> Result<Vec<String>, String> {
    let path = match protocol {
        Protocol::OpenAi => "/models",
        Protocol::Anthropic => "/models?limit=1000",
    };
    let url = endpoint(protocol, base_url, path).map_err(|e| e.to_string())?;
    let api_key = api_key.trim().to_string();
    if api_key.is_empty() {
        return Err(ConfigError::EmptyKey.to_string());
    }
    let official_openai = url.host_str() == Some("api.openai.com");
    let request = async move {
        let request = client()?.get(url).timeout(TIMEOUT);
        let request = match protocol {
            Protocol::OpenAi => request.bearer_auth(api_key),
            Protocol::Anthropic => request
                .header("x-api-key", api_key)
                .header("anthropic-version", anthropic::VERSION),
        };
        let response = request.send().await.map_err(describe_network)?;
        match response.status() {
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => Err(tr(
                "这个接口不提供模型列表",
                "This service does not list its models",
            )
            .into()),
            status if !status.is_success() => Err(describe_status(response).await),
            _ => {
                let body = response.bytes().await.map_err(describe_network)?;
                let list: ModelList = serde_json::from_slice(&body).map_err(|_| unreadable())?;
                Ok(chat_models(list.data, official_openai))
            }
        }
    };
    runtime()
        .spawn(request)
        .await
        .unwrap_or_else(|_| Err(unreadable()))
}

fn chat_models(mut models: Vec<Model>, official_openai: bool) -> Vec<String> {
    models.sort_by_key(|model| Reverse(model.created.unwrap_or_default() as i64));
    let all: HashSet<String> = models.iter().map(|model| model.id.clone()).collect();
    let mut seen = HashSet::new();
    models
        .into_iter()
        .filter(|model| match &model.output_modalities {
            Some(output) => output.iter().any(|kind| kind == "text"),
            None => true,
        })
        .filter(|model| match &model.supported_endpoint_types {
            Some(kinds) if !kinds.is_empty() => {
                let has = |name| kinds.iter().any(|kind| kind == name);
                has("openai") && !has("image-generation")
            }
            _ => true,
        })
        .map(|model| model.id)
        .filter(|id| can_chat(id, official_openai))
        // 带日期的固定版本和不带日期的是同一个模型，只留后者。
        .filter(|id| without_date(id).is_none_or(|base| !all.contains(base)))
        .filter(|id| seen.insert(id.clone()))
        .collect()
}

/// 接口不说明模型的用途，只能按名称判断。认不出的都保留。
fn can_chat(id: &str, official_openai: bool) -> bool {
    /// 各家通用的非聊天类型。
    const OTHER_KINDS: [&str; 8] = [
        "embedding",
        "rerank",
        "moderation",
        "whisper",
        "transcribe",
        "dall-e",
        "gpt-image",
        "realtime",
    ];
    /// OpenAI 自家的其他类型，以及只支持 Responses 接口的型号。
    const OPENAI_OTHER: [&str; 15] = [
        "audio",
        "babbage",
        "codex",
        "computer",
        "cyber",
        "davinci",
        "daybreak",
        "image",
        "instruct",
        "live",
        "pro",
        "research",
        "sora",
        "translate",
        "tts",
    ];
    let id = id.to_lowercase();
    if OTHER_KINDS.iter().any(|kind| id.contains(kind)) {
        return false;
    }
    let mut words = id.split(|c: char| !c.is_ascii_alphanumeric());
    // 微调模型的名称里有用户自己起的词，不按词判断。
    if !official_openai || id.starts_with("ft:") {
        return !words.any(|word| word == "tts");
    }
    !words.any(|word| OPENAI_OTHER.contains(&word))
}

/// 去掉名称末尾的 `-2026-01-31` 或 `-20260131`。
fn without_date(id: &str) -> Option<&str> {
    ["-____-__-__", "-________"].iter().find_map(|shape| {
        let base = id.len().checked_sub(shape.len())?;
        let tail = id.get(base..)?;
        tail.chars()
            .zip(shape.chars())
            .all(|(c, s)| if s == '_' { c.is_ascii_digit() } else { c == s })
            .then(|| &id[..base])
    })
}

#[cfg(test)]
mod tests {
    use futures_executor::block_on;

    use super::*;
    use crate::http::tests::serve_once;

    fn model(id: &str, created: f64) -> Model {
        Model {
            id: id.into(),
            created: Some(created),
            output_modalities: None,
            supported_endpoint_types: None,
        }
    }

    #[test]
    fn keeps_only_chat_models_newest_first() {
        let list = [
            "gpt-4.1",
            "gpt-6.2-sol",
            "gpt-6.2-sol-2026-11-17",
            "gpt-5.5-pro",
            "gpt-5.1-codex-mini",
            "gpt-live-1.2",
            "gpt-image-2.6-flare",
            "text-embedding-3-large",
            "omni-moderation-latest",
            "gpt-4o-mini-tts",
            "ft:gpt-4.1:my-live-shop::abc",
            "o3-2025-04-16",
        ];
        let models = |official| {
            let list = list
                .iter()
                .zip(1u8..)
                .map(|(id, n)| model(id, n.into()))
                .collect();
            chat_models(list, official)
        };
        assert_eq!(
            models(true),
            [
                "o3-2025-04-16",
                "ft:gpt-4.1:my-live-shop::abc",
                "gpt-6.2-sol",
                "gpt-4.1"
            ]
        );
        assert!(
            models(false).contains(&"gpt-5.5-pro".into()),
            "其他接口的 pro 型号可以聊天"
        );
        let mut drawing = model("draws", 1.);
        drawing.output_modalities = Some(vec!["image".into()]);
        assert!(chat_models(vec![drawing], false).is_empty());
        let with_endpoints = |kinds: &[&str]| {
            let mut model = model("m", 1.);
            model.supported_endpoint_types = Some(kinds.iter().map(|k| k.to_string()).collect());
            chat_models(vec![model], false).len()
        };
        assert_eq!(with_endpoints(&["anthropic", "openai"]), 1);
        assert_eq!(with_endpoints(&[]), 1);
        assert_eq!(with_endpoints(&["openai-response"]), 0);
        assert_eq!(with_endpoints(&["image-generation", "openai"]), 0);
    }

    #[test]
    fn asks_each_protocol_for_its_models() {
        let body = r#"{"data":[{"type":"model","id":"claude-opus-5-6","created_at":"2026-12-01T00:00:00Z"},{"type":"model","id":"claude-haiku-4-5-20251001"}],"has_more":false}"#;
        let (url, requests) = serve_once("200 OK", body);
        assert_eq!(
            block_on(list_models(Protocol::Anthropic, &url, "test-key")),
            Ok(vec![
                "claude-opus-5-6".into(),
                "claude-haiku-4-5-20251001".into()
            ])
        );
        let request = requests.recv().unwrap().to_lowercase();
        assert!(
            request.starts_with("get /v1/models?limit=1000 "),
            "{request}"
        );
        assert!(request.contains("x-api-key: test-key"));

        let (url, requests) = serve_once("401 Unauthorized", "{}");
        assert_eq!(
            block_on(list_models(Protocol::OpenAi, &url, "test-key")),
            Err("API 密钥无效".into())
        );
        let request = requests.recv().unwrap().to_lowercase();
        assert!(request.starts_with("get /v1/models "));
        assert!(request.contains("authorization: bearer test-key"));

        let (url, _requests) = serve_once("404 Not Found", "");
        assert_eq!(
            block_on(list_models(Protocol::OpenAi, &url, "test-key")),
            Err("这个接口不提供模型列表".into())
        );
    }
}
