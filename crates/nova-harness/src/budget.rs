use nova_providers::Usage;

use crate::{Reply, Worker, locate::is_cjk};

/// 每一百万 token 的价格，单位由调用方决定。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Price {
    pub input: f64,
    pub output: f64,
}

impl Price {
    pub fn of(&self, usage: Usage) -> f64 {
        (usage.input as f64 * self.input + usage.output as f64 * self.output) / 1e6
    }
}

/// 粗略估计 token 数。各家切分方式不同，这里宁可多算。
pub fn count_tokens(text: &str) -> u64 {
    let (mut wide, mut narrow) = (0u64, 0u64);
    for c in text.chars() {
        if is_cjk(c) || ('\u{3000}'..='\u{ffef}').contains(&c) {
            wide += 1;
        } else {
            narrow += 1;
        }
    }
    wide + narrow.div_ceil(3)
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Money {
    pub spent: f64,
    /// 每次都有接口报告的用量。否则有一部分是按字数估的。
    pub exact: bool,
}

/// 花费上限。每次提问前先算最坏情况，不够就不发。
pub struct Meter {
    limit: f64,
    /// 留给后面步骤的钱。
    reserve: f64,
    money: Money,
}

/// 剩下的钱不够再问一次。
pub struct OverLimit;

impl Meter {
    pub fn new(limit: f64) -> Self {
        Self {
            limit,
            reserve: 0.0,
            money: Money {
                spent: 0.0,
                exact: true,
            },
        }
    }

    pub fn money(&self) -> Money {
        self.money
    }

    pub fn reserve(&mut self, amount: f64) {
        self.reserve = amount;
    }

    /// 提问并记账。`least` 是至少要留多少 token 才值得问，`most` 是最多让它写多少。
    pub fn ask(
        &mut self,
        worker: &dyn Worker,
        prompt: &str,
        least: u32,
        most: u32,
    ) -> Result<Reply, OverLimit> {
        let price = worker.price();
        let input = count_tokens(prompt);
        let left = self.limit - self.reserve - self.money.spent - input as f64 * price.input / 1e6;
        let affordable = if price.output > 0.0 {
            (left * 1e6 / price.output).max(0.0) as u32
        } else if left >= 0.0 {
            most
        } else {
            0
        };
        if affordable < least {
            return Err(OverLimit);
        }
        let reply = worker.ask(prompt, most.min(affordable));
        let usage = reply.usage.unwrap_or_else(|| {
            self.money.exact = false;
            // 一个字都没有又没有用量，多半是请求没被接受，不算钱。
            let input = if reply.text.is_empty() { 0 } else { input };
            Usage {
                input,
                output: count_tokens(&reply.text),
            }
        });
        self.money.spent += price.of(usage);
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    struct Fixed(Cell<u32>);

    impl Worker for Fixed {
        fn name(&self) -> &str {
            "m"
        }
        fn vendor(&self) -> &str {
            "v"
        }
        fn price(&self) -> Price {
            Price {
                input: 0.0,
                output: 1e6,
            }
        }
        fn ask(&self, _: &str, max_output: u32) -> Reply {
            self.0.set(max_output);
            Reply {
                text: "字".into(),
                usage: Some(Usage {
                    input: 1,
                    output: max_output.into(),
                }),
                error: None,
            }
        }
    }

    #[test]
    fn never_spends_more_than_the_limit() {
        let (worker, mut meter) = (Fixed(Cell::new(0)), Meter::new(10.0));
        assert!(meter.ask(&worker, "问", 5, 7).is_ok());
        assert_eq!(worker.0.get(), 7);
        assert!(meter.ask(&worker, "问", 4, 7).is_err(), "只剩 3");
        assert!(meter.ask(&worker, "问", 2, 7).is_ok());
        assert_eq!(worker.0.get(), 3);
        assert_eq!(
            meter.money(),
            Money {
                spent: 10.0,
                exact: true
            }
        );
    }
}
