//! 查询一个密钥可以使用的模型。

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    time::Duration,
};

use nova_core::tr;
use reqwest::StatusCode;
use serde::Deserialize;

use crate::{
    anthropic,
    http::{ConfigError, Protocol, describe_status, endpoint, runtime, unreadable},
    images::Family,
    route::{RequestError, Route},
};

const TIMEOUT: Duration = Duration::from_secs(20);

/// 一个密钥可以使用的模型，新的在前。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelList {
    pub chat: Vec<String>,
    /// 可以按描述画图的。
    pub images: Vec<String>,
    /// 可以做视频的。
    pub videos: Vec<String>,
}

#[derive(Deserialize)]
struct Response {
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
    /// 有的服务会注明模型支持哪些接口，主要的在前。
    #[serde(default)]
    supported_endpoint_types: Option<Vec<String>>,
}

/// 向接口查询可以聊天和画图的模型，新的在前。可以在任何线程上等待。
pub async fn list_models(
    protocol: Protocol,
    base_url: &str,
    api_key: &str,
    direct: bool,
) -> Result<ModelList, RequestError> {
    let path = match protocol {
        Protocol::OpenAi => "/models",
        Protocol::Anthropic => "/models?limit=1000",
    };
    let url = endpoint(protocol, base_url, path).map_err(|e| e.to_string())?;
    let api_key = api_key.trim().to_string();
    if api_key.is_empty() {
        return Err(ConfigError::EmptyKey.to_string().into());
    }
    let official_openai = url.host_str() == Some("api.openai.com");
    let official_anthropic = url.host_str() == Some("api.anthropic.com");
    let request = async move {
        let route = Route::to(&url, direct)?;
        let request = route.client.get(url).timeout(TIMEOUT);
        let request = match protocol {
            Protocol::OpenAi => request.bearer_auth(api_key),
            Protocol::Anthropic => request
                .header("x-api-key", api_key)
                .header("anthropic-version", anthropic::VERSION),
        };
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => return Err(route.explain(error).await),
        };
        match response.status() {
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => Err(tr(
                "这个接口不提供模型列表",
                "This service does not list its models",
            )
            .into()),
            status if !status.is_success() => Err(describe_status(response).await.into()),
            _ => {
                let body = match response.bytes().await {
                    Ok(body) => body,
                    Err(error) => return Err(route.explain(error).await),
                };
                let list: Response = serde_json::from_slice(&body).map_err(|_| unreadable())?;
                Ok(sort_out(list.data, official_openai, official_anthropic))
            }
        }
    };
    runtime()
        .spawn(request)
        .await
        .unwrap_or_else(|_| Err(unreadable().into()))
}

/// `sorted` 表示接口给的顺序已经是从新到旧。
fn sort_out(mut models: Vec<Model>, official_openai: bool, sorted: bool) -> ModelList {
    if !sorted {
        sort_newest_first(&mut models);
    }
    let all: HashSet<String> = models.iter().map(|model| model.id.clone()).collect();
    // 带日期的固定版本和不带日期的是同一个模型，只留后者。
    let mut seen = HashSet::new();
    models.retain(|model| {
        without_date(&model.id).is_none_or(|base| !all.contains(base))
            && seen.insert(model.id.clone())
    });
    let images: Vec<String> = models
        .iter()
        .filter(|model| draws(model))
        .map(|model| model.id.clone())
        .collect();
    let videos: Vec<String> = models
        .iter()
        .filter(|model| films(model))
        .map(|model| model.id.clone())
        .collect();
    let chat = models
        .into_iter()
        .filter(|model| !images.contains(&model.id) && !videos.contains(&model.id))
        .filter(|model| match &model.output_modalities {
            Some(output) => output.iter().any(|kind| kind == "text"),
            None => true,
        })
        .filter(|model| {
            let main = model
                .supported_endpoint_types
                .as_ref()
                .and_then(|t| t.first());
            main.is_none_or(|kind| !OTHER_ENDPOINTS.contains(&kind.as_str()))
        })
        .map(|model| model.id)
        .filter(|id| can_chat(id, official_openai))
        .collect();
    ModelList {
        chat,
        images,
        videos,
    }
}

/// 能不能按描述画图。接口注明了就按注明的，没有就看名称。
fn draws(model: &Model) -> bool {
    /// 名称里单独成词时，说明它是画图模型。
    const WORDS: [&str; 6] = ["banana", "dalle", "flux", "image", "imagen", "seedream"];
    /// 名称里有这些词的要先给一张图，或者处理的是别的东西。
    const NOT: [&str; 6] = ["edit", "edits", "embedding", "live", "video", "vision"];
    if let Some(output) = &model.output_modalities {
        // 既写字又画图的走聊天接口，这里不算。
        return output.iter().any(|kind| kind == "image") && output.len() == 1;
    }
    let id = model.id.to_lowercase();
    // 这几家的画图模型，服务常常只标成聊天接口，或者不标。
    let known = id.contains("dall-e") || Family::of(&id) != Family::Other;
    let kinds = model.supported_endpoint_types.as_deref().unwrap_or(&[]);
    if kinds.iter().any(|kind| kind == "image-generation") {
        return true;
    }
    // 只注明了别的接口，说明它要用别的办法画图。
    if !kinds.is_empty() && !known {
        return false;
    }
    if id.starts_with("ft:") {
        return false;
    }
    let has = |list: &[&str]| {
        id.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| list.contains(&word))
    };
    (known || has(&WORDS)) && !has(&NOT)
}

/// 能不能做视频。接口注明是视频就按注明的，不然看名称。
fn films(model: &Model) -> bool {
    /// 名称里单独成词时，说明它是视频模型。
    const WORDS: [&str; 7] = [
        "hailuo", "kling", "seedance", "sora", "veo", "video", "vidu",
    ];
    if let Some(output) = &model.output_modalities {
        return output.iter().any(|kind| kind == "video");
    }
    let kinds = model.supported_endpoint_types.as_deref().unwrap_or(&[]);
    if kinds.iter().any(|kind| kind == "openai-video") {
        return true;
    }
    // 有的服务把视频模型也标成聊天接口，所以这时还要看名称。
    if let Some(main) = kinds.first()
        && OTHER_ENDPOINTS.contains(&main.as_str())
    {
        return false;
    }
    let id = model.id.to_lowercase();
    !id.starts_with("ft:")
        && id
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| WORDS.contains(&word) || word == "h3" && id.contains("minimax"))
}

/// 服务标注的、不能聊天的接口类型。
const OTHER_ENDPOINTS: [&str; 6] = [
    "image-generation",
    "embeddings",
    "jina-rerank",
    "openai-video",
    "deepseek-tools-search",
    "deepseek-tools-fetch",
];

/// 官方接口的 `created` 是推出时间。有的服务给所有模型填同一个值，这时改按名称里的版本号排。
fn sort_newest_first(models: &mut [Model]) {
    let times: HashSet<i64> = models
        .iter()
        .filter_map(|model| model.created.map(|time| time as i64))
        .collect();
    if times.len() > 1 && times.len() * 2 > models.len() {
        models.sort_by_key(|model| Reverse(model.created.unwrap_or_default() as i64));
        return;
    }
    // 不同系列的版本号不能比较，同系列放在一起，型号多的系列在前。
    let mut sizes: HashMap<String, usize> = HashMap::new();
    for model in models.iter() {
        *sizes.entry(name_version(&model.id).0).or_default() += 1;
    }
    models.sort_by_cached_key(|model| {
        let (family, version) = name_version(&model.id);
        let size = sizes[&family];
        (Reverse(size), family, Reverse(version), model.id.clone())
    });
}

/// 从名称里认出系列和版本号，例如 `gpt-5.4-2026-03-05` 是 `gpt` 的 5.4。没有版本号的当作最旧。
fn name_version(id: &str) -> (String, (u32, u32)) {
    let id = id.to_lowercase();
    // 有的服务带上游的名字，例如 `openai/gpt-5`。
    let name = id.rsplit('/').next().unwrap_or(&id);
    let name = without_date(name).unwrap_or(name);
    let words: Vec<&str> = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let first = words.first().copied().unwrap_or_default();
    let letters = first.trim_end_matches(|c: char| c.is_ascii_digit());
    let family = match letters {
        // OpenAI 的 o1、o3 和 chatgpt-4o 与 gpt 是同一条产品线，推出时间在 gpt-4 和 gpt-5 之间。
        "o" => return ("gpt".into(), (4, first[1..].parse().unwrap_or(0) + 1)),
        "chatgpt" => "gpt",
        other => other,
    };
    let numbers: Vec<Option<u32>> = words.iter().map(|word| version_number(word)).collect();
    let version = numbers.iter().position(Option::is_some).map(|at| {
        let minor = words
            .get(at + 1)
            .filter(|next| next.bytes().all(|b| b.is_ascii_digit()));
        let minor = minor.and_then(|_| numbers[at + 1]).unwrap_or(0);
        (numbers[at].unwrap_or(0), minor)
    });
    (family.into(), version.unwrap_or_default())
}

/// `5`、`v4`、`k2`、`qwen3`、`4o` 里的数字。`70b`、`32k` 是大小，`1106` 是日期，都不算。
fn version_number(word: &str) -> Option<u32> {
    let digits = word.trim_start_matches(|c: char| c.is_ascii_alphabetic());
    let (number, tail) = match digits.find(|c: char| !c.is_ascii_digit()) {
        Some(end) => digits.split_at(end),
        None => (digits, ""),
    };
    let version = matches!(number.len(), 1 | 2) && matches!(tail, "" | "o");
    version.then(|| number.parse().ok()).flatten()
}

/// 接口不说明模型的用途，只能按名称判断。认不出的都保留。
fn can_chat(id: &str, official_openai: bool) -> bool {
    /// 各家通用的非聊天类型。
    const OTHER_KINDS: [&str; 9] = [
        "embedding",
        "rerank",
        "moderation",
        "whisper",
        "transcribe",
        "dall-e",
        "gpt-image",
        "realtime",
        // Codex 内部用来审核操作的模型。
        "auto-review",
    ];
    /// 名称里单独成词时，说明它处理的是声音、图片或视频。
    const OTHER_WORDS: [&str; 6] = ["audio", "image", "live", "sora", "tts", "video"];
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
    if id.starts_with("ft:") {
        return true;
    }
    if !official_openai {
        return !words.any(|word| OTHER_WORDS.contains(&word));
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

    fn images(ids: &[&str]) -> ModelList {
        ModelList {
            chat: Vec::new(),
            images: ids.iter().map(|id| id.to_string()).collect(),
            videos: Vec::new(),
        }
    }

    #[test]
    fn finds_models_that_make_videos() {
        let mut named = model("some-model", 1.);
        named.supported_endpoint_types = Some(vec!["openai-video".into()]);
        let mut grok = model("grok-imagine-video-1.5", 3.);
        grok.supported_endpoint_types = Some(vec!["openai".into(), "openai-response".into()]);
        let list = sort_out(
            vec![named, grok, model("veo-4", 2.), model("gpt-6", 4.)],
            false,
            false,
        );
        assert_eq!(
            list.videos,
            ["grok-imagine-video-1.5", "veo-4", "some-model"]
        );
        assert_eq!(list.chat, ["gpt-6"]);

        let list = ["minimax-h3-fast", "MiniMax-M3", "jimeng_vgfm_t2v_l20"];
        let list = list.iter().map(|id| model(id, 1.)).collect();
        assert_eq!(sort_out(list, false, false).videos, ["minimax-h3-fast"]);
    }

    #[test]
    fn finds_models_that_draw() {
        let list = [
            "gpt-image-2.5-flare",
            "gpt-image-2.6-flare-2026-11-01",
            "gpt-image-2.6-flare",
            "dall-e-3",
            "gemini-3-pro-image",
            "flux-1.1-pro",
            "doubao-seedream-4-0",
            "qwen-image-edit",
            "image-embedding-1",
            "sora-2",
            "gpt-6.2-sol",
        ];
        let list = list.iter().map(|id| model(id, 1.)).collect();
        let found = sort_out(list, false, false);
        assert_eq!(found.chat, ["gpt-6.2-sol"]);
        let mut names = found.images;
        names.sort();
        assert_eq!(
            names,
            [
                "dall-e-3",
                "doubao-seedream-4-0",
                "flux-1.1-pro",
                "gemini-3-pro-image",
                "gpt-image-2.5-flare",
                "gpt-image-2.6-flare",
            ]
        );
    }

    #[test]
    fn finds_drawing_models_labelled_as_chat() {
        let list = [
            "nano-banana-2.1",
            "gemini-3.1-flash-image",
            "grok-imagine",
            "grok-imagine-video",
            "jimeng_high_aes_general_v21_L",
            "some-image",
            "gemini-4-pro",
        ];
        let list = list.iter().map(|id| {
            let mut model = model(id, 1.);
            model.supported_endpoint_types = Some(vec!["gemini".into(), "openai".into()]);
            model
        });
        let found = sort_out(list.collect(), false, false);
        let mut names = found.images;
        names.sort();
        assert_eq!(
            names,
            [
                "gemini-3.1-flash-image",
                "grok-imagine",
                "jimeng_high_aes_general_v21_L",
                "nano-banana-2.1",
            ]
        );
        assert_eq!(found.videos, ["grok-imagine-video"]);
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
            sort_out(list, official, false).chat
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
        assert!(sort_out(vec![drawing], false, false) == images(&["draws"]));
    }

    /// 有的服务给所有模型填同一个时间，顺序也是乱的。
    #[test]
    fn sorts_by_version_when_times_are_useless() {
        let sorted = |ids: &[&str]| {
            let list = ids.iter().map(|id| model(id, 1626777600.)).collect();
            sort_out(list, false, false).chat
        };
        assert_eq!(
            sorted(&[
                "gpt-4o-audio-preview",
                "gpt-6-sol",
                "gpt-5.4-2026-03-05",
                "gpt-reserve",
                "gpt-6.1-terra",
                "deepseek-v4-pro",
                "gpt-6.2-sol",
                "gpt-5.2-chat-latest",
                "codex-auto-review",
                "o3",
                "gpt-5.6-terra",
                "gpt-5.6",
                "gpt-4-32k",
                "gpt-6.3-astra",
            ]),
            [
                "gpt-6.3-astra",
                "gpt-6.2-sol",
                "gpt-6.1-terra",
                "gpt-6-sol",
                "gpt-5.6",
                "gpt-5.6-terra",
                "gpt-5.4-2026-03-05",
                "gpt-5.2-chat-latest",
                "o3",
                "gpt-4-32k",
                "gpt-reserve",
                "deepseek-v4-pro",
            ]
        );
        assert_eq!(
            sorted(&[
                "claude-3-5-sonnet-20241022",
                "claude-haiku-4-5-20251001",
                "claude-opus-5-6",
                "claude-opus-5",
            ]),
            [
                "claude-opus-5-6",
                "claude-opus-5",
                "claude-haiku-4-5-20251001",
                "claude-3-5-sonnet-20241022",
            ]
        );
        assert_eq!(
            sorted(&["qwen2.5-72b", "qwen3-max", "qwen-vl-70b"]),
            ["qwen3-max", "qwen2.5-72b", "qwen-vl-70b"]
        );
        let mut drawing = model("some-painter", 1.);
        drawing.supported_endpoint_types = Some(vec!["image-generation".into(), "openai".into()]);
        assert!(sort_out(vec![drawing], false, false) == images(&["some-painter"]));
    }

    #[test]
    fn asks_each_protocol_for_its_models() {
        let body = r#"{"data":[{"type":"model","id":"claude-opus-5-6","created_at":"2026-12-01T00:00:00Z"},{"type":"model","id":"claude-haiku-4-5-20251001"}],"has_more":false}"#;
        let (url, requests) = serve_once("200 OK", body);
        assert_eq!(
            block_on(list_models(Protocol::Anthropic, &url, "test-key", false)),
            Ok(ModelList {
                chat: vec!["claude-opus-5-6".into(), "claude-haiku-4-5-20251001".into()],
                ..ModelList::default()
            })
        );
        let request = requests.recv().unwrap().to_lowercase();
        assert!(
            request.starts_with("get /v1/models?limit=1000 "),
            "{request}"
        );
        assert!(request.contains("x-api-key: test-key"));

        let (url, requests) = serve_once("401 Unauthorized", "{}");
        assert_eq!(
            block_on(list_models(Protocol::OpenAi, &url, "test-key", false)),
            Err("API 密钥无效".into())
        );
        let request = requests.recv().unwrap().to_lowercase();
        assert!(request.starts_with("get /v1/models "));
        assert!(request.contains("authorization: bearer test-key"));

        let (url, _requests) = serve_once("404 Not Found", "");
        assert_eq!(
            block_on(list_models(Protocol::OpenAi, &url, "test-key", false)),
            Err("这个接口不提供模型列表".into())
        );
    }
}
