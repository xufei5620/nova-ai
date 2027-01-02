//! 大致的价格，只用来定花费上限和挑便宜的模型来核对，不显示给用户：Nova 还拿不到平台的真实价格。

use nova_harness::Price;

/// 每一百万 token 的美元价格，按模型名的开头找，前面的优先。
const KNOWN: [(&str, f64, f64); 7] = [
    ("claude-haiku", 1.0, 5.0),
    ("claude-sonnet", 3.0, 15.0),
    ("claude", 5.0, 25.0),
    ("gpt", 2.5, 15.0),
    ("deepseek", 0.3, 1.2),
    ("gemini", 2.0, 12.0),
    ("grok", 3.0, 15.0),
];

/// 不认识的模型按中等价格估。
const OTHER: Price = Price {
    input: 3.0,
    output: 15.0,
};

pub fn of(model: &str) -> Price {
    let model = model.to_lowercase();
    KNOWN
        .iter()
        .find(|(start, ..)| model.starts_with(start))
        .map_or(OTHER, |&(_, input, output)| Price { input, output })
}
