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

/// 对刚画好的图片提的修改，出现在句子里。
const CHANGES: [&str; 34] = [
    "换成",
    "换为",
    "换个",
    "换一",
    "改成",
    "改为",
    "改到",
    "变成",
    "变得",
    "去掉",
    "去除",
    "删掉",
    "删除",
    "擦掉",
    "加上",
    "加个",
    "加一",
    "加点",
    "加些",
    "加几",
    "戴上",
    "穿上",
    "放大",
    "缩小",
    "调亮",
    "调暗",
    "重画",
    "重新画",
    "再画",
    "再来一张",
    "instead of",
    "another one",
    "more ",
    "less ",
];

/// 出现在句子开头，去掉客气话以后。
const CHANGE_STARTS: [&str; 12] = [
    "把", "将", "不要", "让它", "让他", "让她", "make ", "change ", "remove ", "add ", "replace ",
    "turn ",
];

/// 例如“毛色再红一点”。
const SOFT_ENDS: [&str; 4] = ["一点", "一些", "点儿", "些"];

/// 在问问题，或者要的是文字。
const NOT_CHANGES: [&str; 40] = [
    "?",
    "？",
    "吗",
    "呢",
    "什么",
    "怎么",
    "为何",
    "多少",
    "哪",
    "是不是",
    "话题",
    "翻译",
    "总结",
    "文案",
    "标题",
    "介绍",
    "解释",
    "说明",
    "描述",
    "故事",
    "文章",
    "作文",
    "诗",
    "名字",
    "这段",
    "这句",
    "提示词",
    "让我",
    "英文",
    "中文",
    "why",
    "what",
    "how",
    "translate",
    "summar",
    "explain",
    "describe",
    "write",
    "story",
    "caption",
];

/// 上一条刚画好一张图片时，这句话是不是要照着它改。拿不准的交给聊天。
pub fn wants_change(text: &str) -> bool {
    let text = text.trim().to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| text.contains(word));
    if text.chars().count() > 80 || has(&NOT_PICTURES) || has(&NOT_CHANGES) {
        return false;
    }
    let mut start = text.as_str();
    while let Some(rest) = POLITE.iter().find_map(|word| start.strip_prefix(word)) {
        start = rest.trim_start();
    }
    let end = text.trim_end_matches(['。', '！', '吧', '.', '!', ' ']);
    has(&CHANGES)
        || CHANGE_STARTS.iter().any(|word| start.starts_with(word))
        || SOFT_ENDS.iter().any(|word| end.ends_with(word))
}

/// 画面上的东西。
const VISIBLE: [&str; 32] = [
    "背景",
    "照片",
    "图片",
    "这张图",
    "画面",
    "画风",
    "风格",
    "颜色",
    "天空",
    "光线",
    "衣服",
    "头发",
    "发型",
    "帽子",
    "眼镜",
    "路人",
    "卡通",
    "动漫",
    "漫画",
    "水彩",
    "油画",
    "素描",
    "证件照",
    "白底",
    "蓝底",
    "background",
    "photo",
    "picture",
    "image",
    "style",
    "sky",
    "cartoon",
];

/// 带着图来，要的却是图里的内容。
const READS: [&str; 20] = [
    "文字", "的字", "提取", "识别", "读", "内容", "信息", "数字", "公式", "题", "答案", "报错",
    "错误", "按钮", "配色", "设计", "建议", "text", "extract", "error",
];

/// 带着一张自己的图时，这句话是不是要改这张图的画面。截图多半是拿来问的，
/// 所以要同时说到怎么改和改画面上的什么。
pub fn wants_edit(text: &str) -> bool {
    let lower = text.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| lower.contains(word));
    let english = ["make ", "change ", "remove ", "replace ", "turn "];
    wants_change(text) && (has(&CHANGES) || has(&english)) && has(&VISIBLE) && !has(&READS)
}

#[cfg(test)]
mod tests {
    use nova_core::Message;

    use super::{wants_change, wants_edit, wants_picture};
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
            assert!(with_rules(&[Message::user(text)], true).is_some(), "{text}");
        }
        assert!(wants_picture("画一张猫的图片"));
    }

    #[test]
    fn tells_a_change_from_a_question() {
        for text in [
            "把背景改成夜晚",
            "帮我给它加个帽子",
            "毛色再红一点",
            "不要下雪",
            "再来一张",
            "再画一张夏天的",
            "能不能去掉左边的树",
            "Make it night",
            "Please remove the tree",
        ] {
            assert!(wants_change(text), "{text}");
        }
        for text in [
            "谢谢",
            "好看",
            "这是什么品种？",
            "换个话题",
            "把这段话翻译成英文",
            "给它起个名字",
            "写一篇关于它的故事",
            "把它做成网页",
            "让我想想",
            "What is this animal",
            "加油",
        ] {
            assert!(!wants_change(text), "{text}");
        }
    }

    #[test]
    fn tells_an_edit_of_an_own_picture_from_a_question_about_it() {
        for text in [
            "把背景换成海边",
            "帮我把这张照片变成卡通风格",
            "去掉后面的路人",
            "改成蓝底的证件照",
            "Remove the background",
            "Turn this photo into a cartoon",
        ] {
            assert!(wants_edit(text), "{text}");
        }
        for text in [
            "把这张图里的文字打出来",
            "把图片里的报错改成中文",
            "这张照片是在哪里拍的？",
            "把这张图片转成表格",
            "这张图",
            "这个界面的颜色怎么改成深色",
            "把它加到日程里",
            "Turn this picture into text",
        ] {
            assert!(!wants_edit(text), "{text}");
        }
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
