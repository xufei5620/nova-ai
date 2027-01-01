//! 查询一个密钥还剩多少额度。

use std::time::Duration;

use serde::{Deserialize, de::DeserializeOwned};

use crate::http::{Protocol, client, endpoint, runtime};

const TIMEOUT: Duration = Duration::from_secs(20);
/// 不限额度的密钥在账单接口里显示的固定数值。
const UNLIMITED: f64 = 100_000_000.;

#[derive(Debug, Clone, PartialEq)]
pub enum Quota {
    /// 密钥本身不限额度，实际受账户余额限制，而服务没有告诉我们余额。
    Unlimited,
    /// `unit` 是货币符号。为空表示按用量单位计算，不是钱。
    Left { amount: f64, unit: String },
}

#[derive(Deserialize)]
struct Envelope<T> {
    data: T,
}

#[derive(Deserialize)]
struct Usage {
    unlimited_quota: bool,
    total_available: f64,
}

#[derive(Deserialize)]
struct Status {
    quota_per_unit: f64,
    #[serde(default)]
    quota_display_type: String,
    #[serde(default)]
    usd_exchange_rate: f64,
    #[serde(default)]
    custom_currency_symbol: String,
    #[serde(default)]
    custom_currency_exchange_rate: f64,
}

impl Status {
    /// 货币符号，以及一美元折合多少。
    fn currency(&self) -> (String, f64) {
        match self.quota_display_type.as_str() {
            "TOKENS" => (String::new(), self.quota_per_unit),
            "CNY" if self.usd_exchange_rate > 0. => ("¥".into(), self.usd_exchange_rate),
            "CUSTOM" if self.custom_currency_exchange_rate > 0. => (
                self.custom_currency_symbol.clone(),
                self.custom_currency_exchange_rate,
            ),
            _ => ("$".into(), 1.),
        }
    }
}

#[derive(Deserialize)]
struct Subscription {
    hard_limit_usd: f64,
}

#[derive(Deserialize)]
struct Billing {
    total_usage: f64,
}

async fn get<T: DeserializeOwned>(root: &str, path: &str, key: Option<&str>) -> Option<T> {
    let url = endpoint(Protocol::OpenAi, root, path).ok()?;
    let mut request = client().ok()?.get(url).timeout(TIMEOUT);
    if let Some(key) = key {
        request = request.bearer_auth(key);
    }
    let response = request.send().await.ok()?.error_for_status().ok()?;
    serde_json::from_slice(&response.bytes().await.ok()?).ok()
}

/// 查询剩余额度。`root` 是服务的根地址。服务不提供时返回 `None`，不影响使用。
pub async fn remaining_quota(root: &str, key: &str) -> Option<Quota> {
    let (root, key) = (root.to_string(), key.trim().to_string());
    let query = async move {
        let usage: Envelope<Usage> = get(&root, "/api/usage/token/", Some(&key)).await?;
        let status: Envelope<Status> = get(&root, "/api/status", None).await?;
        let (unit, rate) = status.data.currency();
        if !usage.data.unlimited_quota {
            let per_unit = status.data.quota_per_unit;
            return (per_unit > 0.).then(|| Quota::Left {
                amount: usage.data.total_available / per_unit * rate,
                unit,
            });
        }
        // 有的服务在这里给出账户余额，数值已经换算成显示用的货币。
        let subscription = "/v1/dashboard/billing/subscription";
        let total = get::<Subscription>(&root, subscription, Some(&key)).await;
        let used = get::<Billing>(&root, "/v1/dashboard/billing/usage", Some(&key)).await;
        Some(match (total, used) {
            (Some(total), Some(used)) if total.hard_limit_usd < UNLIMITED => Quota::Left {
                amount: total.hard_limit_usd - used.total_usage / 100.,
                unit,
            },
            _ => Quota::Unlimited,
        })
    };
    runtime().spawn(query).await.ok().flatten()
}

#[cfg(test)]
mod tests {
    use futures_executor::block_on;

    use super::*;
    use crate::http::tests::serve;

    const CNY: &str =
        r#"{"data":{"quota_per_unit":500000,"quota_display_type":"CNY","usd_exchange_rate":7}}"#;

    #[test]
    fn converts_the_keys_own_limit() {
        let (root, requests) = serve(vec![
            r#"{"code":true,"data":{"unlimited_quota":false,"total_available":1000000}}"#,
            CNY,
        ]);
        assert_eq!(
            block_on(remaining_quota(&root, "test-key")),
            Some(Quota::Left {
                amount: 14.,
                unit: "¥".into()
            })
        );
        assert!(
            requests
                .recv()
                .unwrap()
                .to_lowercase()
                .contains("bearer test-key")
        );
        let status = requests.recv().unwrap().to_lowercase();
        assert!(!status.contains("test-key"), "公开接口不带密钥");
    }

    #[test]
    fn shows_the_account_balance_for_unlimited_keys() {
        let usage = r#"{"data":{"unlimited_quota":true,"total_available":0}}"#;
        let quota = |limit: &'static str| {
            let (root, _requests) = serve(vec![usage, CNY, limit, r#"{"total_usage":250}"#]);
            block_on(remaining_quota(&root, "test-key"))
        };
        assert_eq!(
            quota(r#"{"hard_limit_usd":10}"#),
            Some(Quota::Left {
                amount: 7.5,
                unit: "¥".into()
            })
        );
        assert_eq!(
            quota(r#"{"hard_limit_usd":100000000}"#),
            Some(Quota::Unlimited)
        );
    }

    #[test]
    fn stays_silent_when_the_service_has_no_quota() {
        let (root, _requests) = serve(vec!["<html>"]);
        assert_eq!(block_on(remaining_quota(&root, "test-key")), None);
    }
}
