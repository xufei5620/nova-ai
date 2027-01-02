//! 现成的描述。方括号里的词可以直接改。

use nova_store::WorkKind;

pub struct Template {
    pub id: &'static str,
    pub name: (&'static str, &'static str),
    pub about: (&'static str, &'static str),
    pub prompt: (&'static str, &'static str),
    /// 要先放几张自己的图。
    pub pictures: usize,
    pub sample: &'static [u8],
}

macro_rules! template {
    ($id:literal, $sample:literal, $pictures:literal, $name:expr, $about:expr, $prompt:expr) => {
        Template {
            id: $id,
            name: $name,
            about: $about,
            prompt: $prompt,
            pictures: $pictures,
            sample: include_bytes!(concat!("../../assets/templates/", $sample, ".jpg")),
        }
    };
}

static IMAGES: [Template; 12] = [
    template!(
        "poster",
        "poster",
        0,
        ("海报", "Poster"),
        ("改标题、日期就能用", "Just change the title and date"),
        (
            "一张[复古丝网印刷]风格的[音乐节]海报，标题“[夏夜音乐节]”，小字“[8月16日 海边广场]”，[橙红和深蓝]配色",
            "A [retro screen print] style poster for a [music festival], titled “[Summer Night Music]”, small text “[August 16, Seaside Plaza]”, in [orange red and deep blue]"
        )
    ),
    template!(
        "product",
        "product",
        0,
        ("商品图", "Product shot"),
        ("网店主图、朋友圈", "For shops and social posts"),
        (
            "电商商品图：[磨砂玻璃香薰]放在[米色石台]上，[柔和晨光]，背景干净，浅景深",
            "Product photo: a [frosted glass reed diffuser] on a [beige stone stand], [soft morning light], clean background, shallow depth of field"
        )
    ),
    template!(
        "avatar",
        "avatar",
        0,
        ("卡通头像", "Cartoon avatar"),
        ("微信、社交账号", "For chat and social accounts"),
        (
            "3D 卡通头像：[戴圆框眼镜的短发年轻人]，穿[绿色卫衣]，[微笑]，[浅紫色]背景",
            "3D cartoon avatar: [a short-haired young person in round glasses] wearing [a green hoodie], [smiling], [light purple] background"
        )
    ),
    template!(
        "logo",
        "logo",
        0,
        ("店铺标志", "Shop logo"),
        ("店名和图案都能换", "Change the name and the picture"),
        (
            "一家叫“[山雀咖啡]”的[咖啡馆]标志，把[小鸟和咖啡杯]合在一起，[深绿色]极简线条，米白背景",
            "Logo for a [café] called “[Titmouse Coffee]”, combining [a small bird and a coffee cup], minimal [dark green] lines on off-white"
        )
    ),
    template!(
        "story",
        "story",
        0,
        ("绘本插画", "Storybook art"),
        ("故事、文章配图", "For stories and articles"),
        (
            "儿童绘本插画：[一只小狐狸]提着[灯笼]走过[下雪的森林]，[暖色灯光]，水彩和彩铅质感",
            "Children's book illustration: [a little fox] carrying [a lantern] through [a snowy forest], [warm light], watercolor and colored pencil"
        )
    ),
    template!(
        "room",
        "room",
        0,
        ("装修效果", "Interior design"),
        ("先看看房间的样子", "See the room before you decorate"),
        (
            "[30]平米的[客厅]效果图，[原木色]家具，[奶油白]墙面，绿植，落地窗，[下午阳光]",
            "Rendering of a [30] square meter [living room] with [natural wood] furniture, [cream white] walls, plants, tall windows, [afternoon sun]"
        )
    ),
    template!(
        "steps",
        "steps",
        0,
        ("步骤说明图", "Step-by-step guide"),
        ("把流程讲清楚", "Explain how something is done"),
        (
            "竖版信息图，标题“[一杯手冲咖啡的四步]”，步骤依次是[磨豆、闷蒸、注水、享用]，每步配一个简洁图标",
            "Vertical infographic titled “[Pour-over coffee in four steps]”, the steps are [grind, bloom, pour, enjoy], a simple icon for each"
        )
    ),
    template!(
        "stickers",
        "stickers",
        0,
        ("表情贴纸", "Stickers"),
        ("一次出六个表情", "Six faces at once"),
        (
            "六个表情贴纸，同一只[圆滚滚的橘猫]，表情是[开心、哭、生气、惊讶、睡觉、比心]，白色描边",
            "Six stickers of the same [chubby orange cat], showing [happy, crying, angry, surprised, asleep, sending love], white outline"
        )
    ),
    template!(
        "recolor",
        "recolor",
        1,
        ("换颜色和背景", "New colors and background"),
        ("用你自己的图片", "Uses your own picture"),
        (
            "把[卫衣]换成[橙色]，背景换成[浅黄色]，其他保持不变",
            "Make the [hoodie] [orange] and the background [light yellow], keep everything else the same"
        )
    ),
    template!(
        "combine",
        "combine",
        2,
        ("人物放进场景", "Put a person in a place"),
        ("两张图合成一张", "Combines two pictures"),
        (
            "让第一张图的人物[坐在]第二张图的[沙发上]，保持[原来的]风格",
            "Have the person from the first picture [sit on] the [sofa] in the second one, keeping the [original] style"
        )
    ),
    template!(
        "rain",
        "rain",
        0,
        ("城市夜景", "City at night"),
        ("壁纸、文章封面", "For wallpapers and covers"),
        (
            "[雨后的东京小巷]，[霓虹灯]倒映在路面，[一个撑伞的人]走过，电影感",
            "[A Tokyo alley after rain], [neon lights] reflected on the ground, [a person with an umbrella] walking by, cinematic"
        )
    ),
    template!(
        "cat",
        "cat",
        0,
        ("宠物水彩", "Pet watercolor"),
        ("送朋友的小画", "A small gift for a friend"),
        (
            "水彩画：[一只橘猫]趴在[窗台]上，窗外是[春天的花园]，光线柔和",
            "Watercolor: [an orange cat] lying on [a windowsill], [a spring garden] outside, soft light"
        )
    ),
];

static VIDEOS: [Template; 6] = [
    template!(
        "move-photo",
        "avatar",
        1,
        ("照片动起来", "Bring a photo to life"),
        ("用你自己的照片", "Uses your own photo"),
        (
            "画面里的人[眨眨眼]，[对着镜头挥手]，背景不动",
            "The person [blinks] and [waves at the camera], the background stays still"
        )
    ),
    template!(
        "move-product",
        "product",
        1,
        ("商品展示", "Product showcase"),
        ("用你自己的商品图", "Uses your own product photo"),
        (
            "镜头[慢慢推近]商品，[阳光缓缓扫过]，背景安静",
            "The camera [slowly pushes in] on the product as [sunlight sweeps across], calm background"
        )
    ),
    template!(
        "move-poster",
        "poster",
        1,
        ("海报动起来", "Animate a poster"),
        ("用你自己的海报", "Uses your own poster"),
        (
            "让海报里的[海浪翻动]、[太阳光芒旋转]，文字保持不动",
            "In the poster, [the waves roll] and [the sun rays rotate], the text stays still"
        )
    ),
    template!(
        "move-story",
        "story",
        0,
        ("绘本动画", "Storybook animation"),
        ("不用准备图片", "No picture needed"),
        (
            "绘本风格：[一只小狐狸]提着[灯笼]，慢慢走过[下雪的森林]，雪花飘落",
            "Storybook style: [a little fox] carrying [a lantern] walks slowly through [a snowy forest], snowflakes falling"
        )
    ),
    template!(
        "move-rain",
        "rain",
        0,
        ("雨夜街景", "Rainy street"),
        ("不用准备图片", "No picture needed"),
        (
            "[雨后的东京小巷]，[一个撑伞的人]慢慢走远，[霓虹灯]在积水里闪动，电影感",
            "[A Tokyo alley after rain], [a person with an umbrella] slowly walks away, [neon lights] shimmer in the puddles, cinematic"
        )
    ),
    template!(
        "move-cat",
        "cat",
        0,
        ("宠物日常", "Pet moments"),
        ("不用准备图片", "No picture needed"),
        (
            "[一只橘猫]趴在窗台上，[伸个懒腰]，尾巴轻轻摇，[春天的花园]有风",
            "[An orange cat] on a windowsill [stretches], its tail swaying gently, a breeze in [the spring garden]"
        )
    ),
];

pub fn all(kind: WorkKind) -> &'static [Template] {
    match kind {
        WorkKind::Image => &IMAGES,
        WorkKind::Video => &VIDEOS,
    }
}

/// 拆成一段段文字，`true` 表示可以改。
pub fn parts(prompt: &str) -> Vec<(String, bool)> {
    let mut parts = Vec::new();
    for (index, piece) in prompt.split('[').enumerate() {
        match piece.split_once(']') {
            Some((blank, rest)) if index > 0 => {
                parts.push((blank.to_string(), true));
                parts.push((rest.to_string(), false));
            }
            _ => parts.push((piece.to_string(), false)),
        }
    }
    parts.retain(|(text, _)| !text.is_empty());
    parts
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn templates_have_words_to_change() {
        assert_eq!(
            parts("把[卫衣]换成[橙色]"),
            [
                ("把", false),
                ("卫衣", true),
                ("换成", false),
                ("橙色", true)
            ]
            .map(|(text, blank)| (text.to_string(), blank))
        );
        let all = || IMAGES.iter().chain(&VIDEOS);
        for template in all() {
            for prompt in [template.prompt.0, template.prompt.1] {
                let blanks = parts(prompt).iter().filter(|(_, blank)| *blank).count();
                assert!(blanks >= 2, "{}", template.id);
                assert_eq!(prompt.matches('[').count(), blanks, "{}", template.id);
            }
            assert!(image::load_from_memory(template.sample).is_ok());
        }
        let ids: HashSet<_> = all().map(|template| template.id).collect();
        assert_eq!(ids.len(), IMAGES.len() + VIDEOS.len());
    }
}
