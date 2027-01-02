//! 聊天里的一句话是不是想要一张图。

/// 更长的话多半带着别的内容，不拦。
const MAX_CHARS: usize = 400;

/// 开头的客气话，不影响意思。
const POLITE: [&str; 16] = [
    "请",
    "麻烦",
    "帮我",
    "给我",
    "帮忙",
    "你",
    "能不能",
    "能",
    "可以",
    "再",
    "我想",
    "想",
    "要",
    "please ",
    "can you ",
    "could you ",
];

const DRAW: [&str; 16] = [
    "画一张",
    "画张",
    "画一幅",
    "画幅",
    "画一只",
    "画只",
    "画一个",
    "画个",
    "画一条",
    "画一朵",
    "画一座",
    "画一位",
    "draw a ",
    "draw an ",
    "draw me ",
    "paint a ",
];

/// 这些说法要同时提到图才算。
const MAKE: [&str; 10] = [
    "生成一张",
    "生成一幅",
    "做一张",
    "设计一张",
    "设计一个",
    "来一张",
    "来张",
    "generate a",
    "create a",
    "make a",
];

const PICTURES: [&str; 18] = [
    "图",
    "画",
    "海报",
    "照片",
    "头像",
    "壁纸",
    "封面",
    "贴纸",
    "标志",
    "logo",
    "image",
    "picture",
    "photo",
    "illustration",
    "poster",
    "wallpaper",
    "avatar",
    "sticker",
];

/// 这些要能编辑，或者本来就不是图片，由聊天来回答。
const NOT_PICTURES: [&str; 37] = [
    "流程图",
    "示意图",
    "结构图",
    "框架图",
    "架构图",
    "路线图",
    "关系图",
    "思维导图",
    "矢量图",
    "柱状图",
    "条形图",
    "折线图",
    "散点图",
    "饼图",
    "甘特图",
    "时序图",
    "图表",
    "数据图",
    "表格",
    "网页",
    "页面",
    "界面",
    "svg",
    "uml",
    "flowchart",
    "diagram",
    "chart",
    "plot",
    "graph",
    "mind map",
    "web page",
    "webpage",
    "website",
    "html",
    "table",
    "mermaid",
    "代码",
];

/// 说的可能是图片，也可能是能编辑的图。交给聊天，由模型问清楚。
const UNCLEAR: [&str; 20] = [
    "数据",
    "统计",
    "趋势",
    "占比",
    "对比",
    "销量",
    "步骤",
    "流程",
    "关系",
    "原理",
    "结构",
    "架构",
    "机制",
    "路线",
    "data",
    "trend",
    "process",
    "workflow",
    "structure",
    "steps",
];

/// 只说了要图，没说画什么。
fn is_bare(text: &str) -> bool {
    let text = text.trim_end_matches(['。', '！', '？', '吧', '吗', '.', '!', '?', ' ']);
    ["画一张图", "画张图", "画一个图", "画个图", "draw a picture"].contains(&text)
}

pub fn wants_picture(text: &str) -> bool {
    let text = text.trim().to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| text.contains(word));
    if text.chars().count() > MAX_CHARS || has(&NOT_PICTURES) || has(&UNCLEAR) {
        return false;
    }
    let mut start = text.as_str();
    while let Some(rest) = POLITE.iter().find_map(|word| start.strip_prefix(word)) {
        start = rest.trim_start();
    }
    if is_bare(start) {
        return false;
    }
    let begins = |words: &[&str]| words.iter().any(|word| start.starts_with(word));
    begins(&DRAW) || (begins(&MAKE) && has(&PICTURES))
}

#[cfg(test)]
mod tests {
    use nova_core::Message;

    use super::wants_picture;
    use crate::figures::with_rules;

    /// 每句话只走一边：要么画图片，要么由聊天来画能编辑的图，或者先问清楚。
    #[test]
    fn leaves_figures_and_unclear_requests_to_the_chat() {
        for text in [
            "画一张流程图",
            "用这个表格画柱状图",
            "帮我画一张图",
            "画张图吧",
            "画一张各季度销量对比的图",
            "画一张说明光合作用原理的图",
            "Draw a picture",
        ] {
            assert!(!wants_picture(text), "{text}");
            assert!(with_rules(&[Message::user(text)]).is_some(), "{text}");
        }
        assert!(wants_picture("画一张猫的图片"));
    }

    #[test]
    fn tells_a_picture_from_other_requests() {
        for text in [
            "画一张猫的图片",
            "画一张雨夜的东京",
            "请帮我画一只猫",
            "再画一张，换成晚上",
            "能不能给我生成一张海报？",
            "Draw a cat",
            "Can you create an image of a fox",
        ] {
            assert!(wants_picture(text), "{text}");
        }
        for text in [
            "画一张流程图",
            "画一张登录的流程图",
            "用这个表格画柱状图",
            "画一个网页",
            "帮我画一张销量柱状图",
            "这张画怎么样",
            "生成一张报价单",
            "你好",
            "Draw a diagram of the system",
            "Create a plan for my trip",
        ] {
            assert!(!wants_picture(text), "{text}");
        }
    }
}
