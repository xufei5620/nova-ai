//! 聊天里的图：模型在回复里写图的代码，写完后变成能点、能改的图。
//!
//! 示意图写成 `svg` 代码块。数据图只写用哪几列（`nova-chart` 代码块），数字由程序从附件的表格里取。

use std::{collections::HashMap, sync::Arc};

use gpui_kit::{component::ActiveTheme as _, prelude::*, *};
use nova_core::{Attachment, AttachmentContent, Document, DocumentKind, Message, Role, tr};
use nova_figure::{
    CHART_RULES, Chart, ChartSpec, FIGURE_RULES, Figure, Fonts, Scene, Table, draw_chart,
};

use serde::Deserialize;

use crate::{chat_view::ChatView, draw_request::wants_change, figure_view::to_image};

/// 对话里显示的图最宽这么多。
const SHOWN: f32 = 560.;
const MAX_HEIGHT: f32 = 560.;

/// 提到这些才把画图的写法告诉模型，平时的聊天不多花钱。
const WORDS: [&str; 14] = [
    "图",
    "画",
    "圖",
    "畫",
    "diagram",
    "chart",
    "figure",
    "plot",
    "graph",
    "draw",
    "flowchart",
    "svg",
    "sketch",
    "visuali",
];

/// 刚画过图片，用户接着说的话没认出是要改图时，不能让聊天模型假装改好了。
const PICTURED: &str = "\n\n[下面是 Nova 附上的说明，不是用户写的，不要向用户提起。上面的图片由画图模型画成，你看不到它，也改不了它。\
用户如果是想改那张图，请他直接说“改成……”，或点图片下面的“接着改”，不要说已经改好。其他问题照常回答。]";

/// 用户带着自己的图片说要怎么改，却没有交给画图模型。
const OWN: &str = "\n\n[下面是 Nova 附上的说明，不是用户写的，不要向用户提起。你改不了图片本身，也不要写代码来代替。";
const OWN_HOW: &str =
    "用户如果是想改这张图片的画面，请他带上图片说清楚，例如“把背景换成海边”。其他问题照常回答。]";

/// 接口里没有能画图片的模型时该怎么说。
const NO_MODEL: &str = "用户要普通图片，或要改图片的画面时：现在的接口里没有能画图片的模型，照实说，\
请他在设置里换一个带画图模型（例如 gpt-image）的密钥，不要用代码或字符画代替。";

/// 前面几条里画过能编辑的图，接下来的话多半是要改它，不一定再提到“图”。
const RECENT: usize = 6;

/// 用户可能想要图时，在最后一个问题后面附上写法。
/// `can_draw` 是有没有能画图片的模型。
pub fn with_rules(history: &[Message], can_draw: bool) -> Option<Vec<Message>> {
    let (question, before) = history.split_last()?;
    let picture = |content: &Attachment| matches!(content.content, AttachmentContent::Image(..));
    let pictured = before.last().is_some_and(|message| {
        message.role == Role::Assistant && message.attachments.iter().any(picture)
    });
    let text = question.text.to_lowercase();
    let recent = before.iter().rev().take(RECENT);
    let drawn = recent.flat_map(|message| &message.attachments);
    let mut drawn = drawn.map(|attachment| &attachment.content);
    if !WORDS.iter().any(|word| text.contains(word))
        && !drawn.any(|content| matches!(content, AttachmentContent::Figure(_)))
    {
        let note = if question.attachments.iter().any(picture) && wants_change(&text) {
            match can_draw {
                true => format!("{OWN}{OWN_HOW}"),
                false => format!("{OWN}{NO_MODEL}其他问题照常回答。]"),
            }
        } else if pictured {
            PICTURED.to_string()
        } else {
            return None;
        };
        let mut history = history.to_vec();
        history.last_mut()?.text.push_str(&note);
        return Some(history);
    }
    let plain = match can_draw {
        true => {
            "用户要普通图片时，请他发一句“画一张……的图片”，把内容写完整；要改他自己的图片时，请他带上图片说清楚怎么改。"
        }
        false => NO_MODEL,
    };
    let mut history = history.to_vec();
    let question = history.last_mut()?;
    question.text.push_str(&format!(
        "\n\n[下面是 Nova 附上的说明，不是用户写的，不要向用户提起。只有用户确实要你画示意图或数据图时才用，否则照常回答。\n\
         一、要画流程图、技术路线图、结构图、示意图，或修改之前画的图：在回答里放一个 ```svg 代码块，写完整的 SVG，\
         程序会把它变成可以点选和编辑的图。代码块外面只写一两句话，不提代码和 fill 这类属性；用户想再改，可以点“编辑和导出”，或直接说。\n{FIGURE_RULES}\n\
         二、要用数据画柱状图、折线图、散点图或饼图：不要写 SVG，也不要抄数字，放一个 ```nova-chart 代码块，\
         程序会用数据来画。内容是一个 JSON：\
         \n{CHART_RULES}\n列名照抄表格。\
         用户没有添加表格，但在话里写出了数时，JSON 里多写一项 \"data\"，第一行是列名，例如 \
         [[\"项目\", \"金额\"], [\"房租\", \"3000\"]]，数字照抄用户写的，不能自己算、补或编。\
         两样都没有时不要画，请他把数写出来，或用输入框的加号添加 Excel 或 CSV 表格。\n\
         三、看不出要画什么，或者看不出要普通图片（照片、插画）还是能编辑的图：先不要画，用一句话问清楚。\
         {plain}]"
    ));
    Some(history)
}

/// 图的代码在文字里的位置。
struct Code<'a> {
    start: usize,
    end: usize,
    chart: bool,
    /// 还没写完时是 `None`。
    body: Option<&'a str>,
}

fn find(text: &str, from: usize) -> Option<Code<'_>> {
    let rest = &text[from..];
    let fences = [
        ("```svg", false),
        ("```nova-chart", true),
        ("```xml\n<svg", false),
    ];
    let fenced = fences
        .iter()
        .filter_map(|(mark, chart)| Some((rest.find(mark)?, *chart)))
        .min();
    if let Some((at, chart)) = fenced {
        let start = from + at;
        let Some(line) = text[start..].find('\n') else {
            return Some(Code {
                start,
                end: text.len(),
                chart,
                body: None,
            });
        };
        let inside = start + line + 1;
        let close = text[inside..].find("\n```");
        return Some(Code {
            start,
            end: close.map_or(text.len(), |at| inside + at + 4),
            chart,
            body: close.map(|at| &text[inside..inside + at]),
        });
    }
    // 有的模型不写代码块。正文里提到标签时，它不在行首。
    let start = rest
        .match_indices("<svg")
        .map(|(at, _)| from + at)
        .find(|at| text[..*at].trim_end_matches([' ', '\t']).ends_with('\n') || *at == 0)?;
    let end = text[start..].find("</svg>").map(|at| start + at + 6);
    Some(Code {
        start,
        end: end.unwrap_or(text.len()),
        chart: false,
        body: end.map(|end| &text[start..end]),
    })
}

pub fn has_code(text: &str) -> bool {
    find(text, 0).is_some()
}

/// 第一段图的代码之前的文字。
pub fn without_code(text: &str) -> &str {
    find(text, 0).map_or(text, |code| text[..code.start].trim_end())
}

/// 对话里的表格，新的在前。
pub fn sheets(messages: &[Message]) -> Vec<Arc<Document>> {
    let attachments = messages
        .iter()
        .rev()
        .flat_map(|message| &message.attachments);
    attachments
        .filter_map(|attachment| match &attachment.content {
            AttachmentContent::Document(document) if document.kind == DocumentKind::Sheet => {
                Some(document.clone())
            }
            _ => None,
        })
        .collect()
}

#[derive(Default)]
pub struct Finished {
    /// 去掉代码后的正文。
    pub text: Option<String>,
    pub attachments: Vec<Attachment>,
}

/// 用户自己写的话，用来核对图里的数。
pub fn typed(messages: &[Message]) -> String {
    let asked = messages.iter().filter(|message| message.role == Role::User);
    let asked: Vec<_> = asked.map(|message| message.text.as_str()).collect();
    asked.join("\n")
}

/// 把回复里的代码变成图，画不出来时说明原因。较慢，在后台线程上调用。
/// `typed` 是用户写过的话。
pub fn finish(text: &str, sheets: &[Arc<Document>], typed: &str) -> Finished {
    let mut kept = String::new();
    let mut attachments = Vec::new();
    let mut notes = Vec::new();
    let mut at = 0;
    while let Some(code) = find(text, at) {
        kept.push_str(&text[at..code.start]);
        let drawn = match code.body {
            None => Err(tr("代码没有写完", "The code is incomplete").into()),
            Some(body) if code.chart => chart(body, sheets, typed),
            Some(body) => diagram(body),
        };
        match drawn {
            Ok((figure, note)) => {
                attachments.push(attachment(&figure));
                notes.extend(note);
            }
            Err(reason) => {
                // 数据图的代码只是选了哪几列，对用户没有用。
                if !code.chart {
                    kept.push_str(&text[code.start..code.end]);
                }
                let failed = tr("这张图没有画出来", "This figure could not be drawn");
                notes.push(format!("{failed}: {reason}"));
            }
        }
        at = code.end;
    }
    kept.push_str(&text[at..]);
    let mut text = kept.trim().to_string();
    for note in notes {
        text.push_str(&format!("\n\n{note}"));
    }
    Finished {
        text: Some(text.trim().into()),
        attachments,
    }
}

type Drawn = Result<(Figure, Option<String>), String>;

/// 解析器的英文原因对用户没有用，说该怎么办。
fn broken_code() -> String {
    tr(
        "模型给的图不完整。点“重新生成”再试一次，或换一个模型",
        "The model's figure is incomplete. Click Regenerate, or try another model",
    )
    .into()
}

fn diagram(code: &str) -> Drawn {
    let svg = code.find("<svg").map(|at| &code[at..]).unwrap_or(code);
    let figure = Figure::parse(svg).map_err(|error| match error {
        nova_figure::ParseError::Invalid(_) => broken_code(),
        error => error.to_string(),
    })?;
    let scene = Scene::new(&figure, &Fonts::system()).map_err(|error| error.to_string())?;
    let issue = scene.issues(&figure).into_iter().next();
    let note =
        issue.map(|issue| format!("{}: {issue}", tr("请检查这张图", "Please check the figure")));
    Ok((figure, note))
}

fn chart(json: &str, sheets: &[Arc<Document>], typed: &str) -> Drawn {
    #[derive(Deserialize)]
    struct Written {
        #[serde(flatten)]
        spec: ChartSpec,
        data: Option<Vec<Vec<serde_json::Value>>>,
    }
    let written: Written = serde_json::from_str(json).map_err(|_| broken_code())?;
    let spec = written.spec;
    let mut reason = crate::figure_view::needs_data().to_string();
    let data = written.data.filter(|rows| rows.len() > 1);
    let data = data.map(|rows| typed_table(rows, typed)).transpose()?;
    // 同一个文件里可能有几张工作表，用第一张有这些列的。
    let sheets = sheets.iter().flat_map(|document| tables(&document.text));
    for table in data.into_iter().chain(sheets) {
        match draw_chart(&table, &spec) {
            Ok(chart) => {
                let note = told(&chart);
                return Ok((chart.figure, note));
            }
            Err(error) => reason = error.to_string(),
        }
    }
    Err(reason)
}

/// 模型从用户的话里抄下来的数据。每个数都要在用户的话里找得到，防止编造。
fn typed_table(rows: Vec<Vec<serde_json::Value>>, typed: &str) -> Result<Table, String> {
    let known = written_numbers(typed);
    let rows: Vec<Vec<String>> = rows
        .into_iter()
        .map(|row| {
            let cells = row.into_iter().map(|cell| match cell {
                serde_json::Value::String(text) => text,
                serde_json::Value::Null => String::new(),
                other => other.to_string(),
            });
            cells.collect()
        })
        .collect();
    for cell in rows.iter().skip(1).flatten() {
        let plain = cell.replace([',', '，', '%', '％', ' '], "");
        let Ok(value) = plain.parse::<f64>() else {
            continue;
        };
        let same = |known: &f64| (known - value).abs() <= value.abs() * 1e-9;
        if !known.iter().any(same) {
            let text = tr(
                "“{n}”这个数在你写的话里没有找到，所以没有画",
                "The number “{n}” is not in what you wrote, so nothing was drawn",
            );
            return Err(text.replace("{n}", cell));
        }
    }
    Table::from_rows(rows.into_iter().map(|row| (0, row))).map_err(|error| error.to_string())
}

/// 话里写出来的数。“1.2万”既算 1.2，也算 12000。
fn written_numbers(text: &str) -> Vec<f64> {
    let plain = |c: char| match c {
        '０'..='９' => char::from(b'0' + (c as u32 - '０' as u32) as u8),
        '．' => '.',
        c => c,
    };
    let text: String = text.chars().map(plain).collect();
    let mut found = Vec::new();
    let mut rest = text.as_str();
    while let Some(start) = rest.find(|c: char| c.is_ascii_digit()) {
        let negative = rest[..start].ends_with(['-', '−']);
        let token = &rest[start..];
        let inside = |c: char| c.is_ascii_digit() || matches!(c, '.' | ',');
        let end = token.find(|c| !inside(c)).unwrap_or(token.len());
        let times = match token[end..].chars().next() {
            Some('千' | 'k' | 'K') => 1e3,
            Some('万' | 'w' | 'W') => 1e4,
            Some('亿') => 1e8,
            _ => 1.,
        };
        // 逗号可能是千分位，也可能是隔开两个数，两种都算。
        let token = &token[..end];
        let whole = token.replace(',', "");
        let parts = token.split(',').chain([whole.as_str()]);
        for part in parts.map(|part| part.trim_matches('.')) {
            if let Ok(value) = part.parse::<f64>() {
                found.extend([value, value * times]);
                if negative {
                    found.extend([-value, -value * times]);
                }
            }
        }
        rest = &rest[start + end..];
    }
    found
}

/// 空着的格子、挑过和合并过的行，都不能悄悄带过。
pub fn told(chart: &Chart) -> Option<String> {
    let notes = [chart.note.clone(), missing(chart.missing)];
    let notes: Vec<_> = notes.into_iter().flatten().collect();
    (!notes.is_empty()).then(|| notes.join(tr("；", "; ")))
}

fn missing(count: usize) -> Option<String> {
    let text = tr(
        "个格子没有数字，没有画出来",
        "cells have no number and were not drawn",
    );
    (count > 0).then(|| format!("{count} {text}"))
}

/// 读好的表格文字里的各张工作表。每行开头是行号，各列用制表符分开。
pub fn tables(text: &str) -> Vec<Table> {
    let mut sheets: Vec<Vec<(u64, Vec<String>)>> = vec![Vec::new()];
    for line in text.lines() {
        let mut cells = line.split('\t');
        let number = cells.next().and_then(|number| number.parse().ok());
        let Some(number) = number.filter(|_| line.contains('\t')) else {
            // 工作表的名字。
            if line.starts_with('[') {
                sheets.push(Vec::new());
            }
            continue;
        };
        let cells = cells.map(|cell| cell.trim().to_string()).collect();
        sheets
            .last_mut()
            .expect("开头就有一张")
            .push((number, cells));
    }
    sheets
        .into_iter()
        .filter_map(|rows| Table::from_rows(rows).ok())
        .collect()
}

pub fn attachment(figure: &Figure) -> Attachment {
    let title = figure.title();
    let title = if title.is_empty() {
        tr("图", "Figure").into()
    } else {
        title
    };
    Attachment {
        name: format!("{title}.svg"),
        content: AttachmentContent::Figure(figure.to_svg().into()),
    }
}

pub fn read(attachment: &Attachment) -> Option<Figure> {
    match &attachment.content {
        AttachmentContent::Figure(svg) => Figure::parse(svg).ok(),
        _ => None,
    }
}

/// 画好的图和显示多大。画不出来时没有。
pub type Image = Option<(Arc<RenderImage>, Size<Pixels>)>;

/// 对话里显示的图。以数据地址为键；同时持有数据，地址不会被重用。
#[derive(Default)]
pub struct Figures(HashMap<usize, Shown>);

struct Shown {
    svg: Arc<str>,
    image: Image,
}

impl Figures {
    /// 第一次显示时在后台画，画好之前留一块空白。
    pub fn preview(&mut self, svg: &Arc<str>, cx: &mut Context<ChatView>) -> AnyElement {
        let key = svg.as_ptr() as usize;
        if !self.0.contains_key(&key) {
            // 改过的图换了数据，旧的不再需要。
            self.0.retain(|_, shown| {
                let used = Arc::strong_count(&shown.svg) > 1;
                if !used && let Some((image, _)) = shown.image.take() {
                    cx.drop_image(image, None);
                }
                used
            });
            self.0.insert(
                key,
                Shown {
                    svg: svg.clone(),
                    image: None,
                },
            );
            let code = svg.clone();
            let draw = cx.background_spawn(async move { draw(&code) });
            cx.spawn(async move |this, cx| {
                let image = draw.await;
                let _ = this.update(cx, |this, cx| this.figure_drawn(key, image, cx));
            })
            .detach();
        }
        let frame = div()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .overflow_hidden()
            .w_full();
        // 地方不够宽时整张一起缩小，不能截掉右边。
        match &self.0[&key].image {
            Some((image, size)) => fitted(frame, size.width, size.height).child(
                img(image.clone())
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            ),
            None => fitted(frame, px(SHOWN), px(SHOWN * 0.6)),
        }
        .into_any_element()
    }

    pub fn set(&mut self, key: usize, image: Image) {
        if let Some(shown) = self.0.get_mut(&key) {
            shown.image = image;
        }
    }
}

fn fitted(mut frame: Div, width: Pixels, height: Pixels) -> Div {
    frame.style().aspect_ratio = Some(width / height);
    frame.max_w(width)
}

fn draw(svg: &str) -> Image {
    let figure = Figure::parse(svg).ok()?;
    let scene = Scene::new(&figure, &Fonts::system()).ok()?;
    let (width, height) = (scene.width().max(1.), scene.height().max(1.));
    let scale = (SHOWN / width).min(MAX_HEIGHT / height);
    let image = scene.draw(width * scale * 2.).map(to_image)?;
    Some((image, size(px(width * scale), px(height * scale))))
}

#[cfg(test)]
mod tests {
    use nova_core::{Document, DocumentKind, Message};

    use super::{finish, has_code, tables, with_rules, without_code};

    const SHEET: &str = "[工作表: 数据]\n1\t2026 年产量\n2\t月份\t产量\t备注\n3\t一月\t12\n5\t二月\t30\t补录\n[工作表: 空]\n1\t只有一格\n";

    fn sheet() -> Document {
        Document {
            kind: DocumentKind::Sheet,
            text: SHEET.into(),
            count: 4,
            recognized: 0,
            images: Vec::new(),
            notice: None,
        }
    }

    #[test]
    fn reads_sheets_below_a_heading() {
        let tables = tables(SHEET);
        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0].headers(), ["月份", "产量", "备注"]);
        assert_eq!(tables[0].rows()[1], ["二月", "30", "补录"]);
    }

    #[test]
    fn charts_take_numbers_from_the_table() {
        let reply = "好的。\n```nova-chart\n{\"kind\":\"bar\",\"x\":\"月份\",\"y\":[\"产量\"],\"title\":\"产量\"}\n```\n";
        let done = finish(reply, &[sheet().into()], "");
        assert_eq!(done.text.as_deref(), Some("好的。"));
        let nova_core::AttachmentContent::Figure(svg) = &done.attachments[0].content else {
            panic!("应当是图");
        };
        // 注释里是表格原来的行号。
        assert!(svg.contains("30") && svg.contains("第 5 行"), "{svg}");
        // 没有表格时不画，说明原因，不把代码摆给用户看。
        let done = finish(reply, &[], "");
        assert!(done.attachments.is_empty());
        let told = done.text.unwrap();
        assert!(told.contains("没有画出来") && !told.contains("nova-chart"));
    }

    /// 没有表格但话里写了数：照着画，编出来的数不画。
    #[test]
    fn charts_take_numbers_the_user_wrote() {
        let reply = |rent: &str| {
            format!(
                "```nova-chart\n{{\"kind\":\"pie\",\"x\":\"项目\",\"y\":[\"金额\"],\"error\":null,\"data\":[[\"项目\",\"金额\"],[\"房租\",{rent}],[\"吃饭\",\"1,500\"]]}}\n```"
            )
        };
        let typed = "房租１.2万，吃饭1500，画个饼图";
        let done = finish(&reply("12000"), &[], typed);
        assert_eq!(done.attachments.len(), 1, "{:?}", done.text);
        let done = finish(&reply("13000"), &[], typed);
        assert!(done.attachments.is_empty() && done.text.unwrap().contains("13000"));
    }

    #[test]
    fn diagrams_become_attachments_without_scripts() {
        let svg = "<svg viewBox='0 0 100 60'><title>流程</title><script>x()</script><g><title>甲</title><rect x='10' y='10' width='50' height='30'/></g></svg>";
        for reply in [
            format!("这是图：\n```svg\n{svg}\n```\n请看。"),
            format!("这是图：\n{svg}\n请看。"),
        ] {
            assert!(has_code(&reply));
            assert_eq!(without_code(&reply), "这是图：");
            let done = finish(&reply, &[], "");
            assert_eq!(done.text.as_deref(), Some("这是图：\n\n请看。"));
            assert_eq!(done.attachments[0].name, "流程.svg");
            let nova_core::AttachmentContent::Figure(svg) = &done.attachments[0].content else {
                panic!("应当是图");
            };
            assert!(!svg.contains("script"));
        }
        // 还没写完，以及正文里提到标签。
        assert!(has_code("图：\n```svg\n<svg"));
        assert!(!has_code("用 `<svg` 标签"));
    }

    /// 没有画图模型时，要照实说，不能让用户反复去说同一句话。
    #[test]
    fn says_when_no_model_can_draw() {
        let told = |message: Message, can_draw| {
            let history = with_rules(&[message], can_draw).unwrap();
            history[0].text.contains("没有能画图片的模型")
        };
        assert!(told(Message::user("画一张猫的图片"), false));
        assert!(!told(Message::user("画一张猫的图片"), true));
        let mut own = Message::user("把背景换成海边");
        own.attachments =
            vec![nova_core::Attachment::generated(b"\x89PNG\r\n\x1a\n".to_vec()).unwrap()];
        assert!(told(own.clone(), false));
        assert!(!told(own.clone(), true));
        own.text = "这是哪里".into();
        assert!(with_rules(&[own], false).is_none());
    }

    #[test]
    fn rules_are_only_added_when_a_figure_may_be_wanted() {
        assert!(with_rules(&[Message::user("今天星期几")], true).is_none());
        let history = with_rules(&[Message::user("画个流程图")], true).unwrap();
        assert!(history[0].text.starts_with("画个流程图\n"));
        // 画过图以后，要改它的话里不一定有“图”字。
        let mut drawn = Message::assistant("好了");
        drawn.attachments = finish(
            "```svg\n<svg viewBox='0 0 9 9'><rect width='5' height='5'/></svg>\n```",
            &[],
            "",
        )
        .attachments;
        assert_eq!(drawn.attachments.len(), 1);
        let history = [
            Message::user("画个流程图"),
            drawn,
            Message::user("加一步审核"),
        ];
        assert!(with_rules(&history, true).is_some());
    }
}
