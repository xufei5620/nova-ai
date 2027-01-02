//! 让 AI 画图和改图，AI 的回答是事先写好的。

use std::{cell::RefCell, collections::VecDeque};

use futures_executor::block_on;
use nova_core::{Backend, EventStream, Message, SessionEvent, event_channel};
use nova_figure::{AskError, Figure, Fonts, Issue, Key, Reply, edit_part, generate};

const SAMPLE: &str = include_str!("../examples/figure/sample.svg");
const CRAMPED: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 200 100'><g><title>a</title>\
    <rect width='50' height='30' fill='#eee'/><text y='20'>放不下的很长的文字</text></g></svg>";

#[derive(Default)]
struct Script {
    replies: RefCell<VecDeque<String>>,
    asked: RefCell<Vec<Vec<Message>>>,
}

impl Script {
    fn new<const N: usize>(replies: [&str; N]) -> Self {
        Self {
            replies: RefCell::new(replies.map(String::from).into()),
            ..Self::default()
        }
    }
}

impl Backend for Script {
    fn start(&self, history: &[Message]) -> EventStream {
        self.asked.borrow_mut().push(history.to_vec());
        let (tx, rx) = event_channel();
        let event = match self.replies.borrow_mut().pop_front() {
            Some(text) => {
                tx.unbounded_send(SessionEvent::TextDelta(text)).unwrap();
                SessionEvent::Completed
            }
            None => SessionEvent::Failed("断开".into()),
        };
        tx.unbounded_send(event).unwrap();
        rx
    }
}

fn draw(script: &Script) -> Result<Reply, AskError> {
    block_on(generate(script, "画技术路线图", &Fonts::system()))
}

fn part(figure: &Figure, title: &str) -> Key {
    let parts = figure.parts();
    parts.iter().find(|part| part.title == title).unwrap().key
}

#[test]
fn reads_a_figure_wrapped_in_chatter() {
    let script = Script::new([&format!("好的 <3：\n```svg\n{SAMPLE}\n```\n希望有用。")]);
    let Ok(Reply::Figure(figure, issues)) = draw(&script) else {
        panic!("应该画好");
    };
    assert_eq!(figure.title(), "混合方法研究技术路线图");
    assert_eq!(issues, []);
    assert_eq!(script.asked.borrow().len(), 1);
}

#[test]
fn asks_again_when_text_does_not_fit() {
    let script = Script::new([CRAMPED, SAMPLE]);
    assert!(matches!(draw(&script), Ok(Reply::Figure(_, issues)) if issues.is_empty()));
    let asked = script.asked.borrow();
    assert!(asked[1].last().unwrap().text.contains("放不下的很长的文字"));

    // 第二次失败时保留第一次的图，并说明仍有什么问题。
    let script = Script::new([CRAMPED]);
    let reply = draw(&script);
    assert!(
        matches!(reply, Ok(Reply::Figure(_, issues)) if matches!(issues[..], [Issue::OutsideBox(_)]))
    );
}

#[test]
fn repairs_broken_markup_once() {
    let script = Script::new(["<svg><g></svg>", SAMPLE]);
    assert!(matches!(draw(&script), Ok(Reply::Figure(..))));
    let script = Script::new(["<svg><g></svg>", "<svg><g></svg>"]);
    assert!(matches!(draw(&script), Err(AskError::Parse(_))));
}

#[test]
fn never_draws_made_up_data() {
    assert_eq!(draw(&Script::new(["NEED_DATA"])), Ok(Reply::NeedsData));
    let refusal = draw(&Script::new(["我不能画这个。"]));
    assert!(matches!(refusal, Err(AskError::NoFigure(_))));
}

#[test]
fn a_part_edit_cannot_change_anything_else() {
    let figure = Figure::parse(SAMPLE).unwrap();
    let survey = part(&figure, "问卷调查");
    // AI 把整张图发回来，还改了别处，并带上脚本。
    let reply = SAMPLE
        .replace("文献综述", "被偷偷改掉")
        .replace("<g id=\"survey\">", "<g id=\"survey\"><script>x</script>")
        .replace("量化资料", "线上发放");
    let edited = block_on(edit_part(
        &Script::new([&reply]),
        &figure,
        survey,
        "改成线上",
    ))
    .unwrap();
    assert_eq!(edited.part(survey).unwrap().title, "问卷调查");
    assert_eq!(edited.texts(survey)[1].text, "线上发放");
    let svg = edited.to_svg();
    assert!(!svg.contains("偷偷") && !svg.contains("script"));

    let (mut a, mut b) = (figure.clone(), edited);
    a.remove(survey);
    b.remove(survey);
    assert_eq!(a.to_svg(), b.to_svg());
}

#[test]
fn a_part_edit_keeps_the_name_and_note() {
    let figure = Figure::parse(SAMPLE).unwrap();
    let survey = part(&figure, "问卷调查");
    let old = figure.part(survey);
    let script = Script::new(["<circle cx=\"380\" cy=\"400\" r=\"50\"/>"]);
    let edited = block_on(edit_part(&script, &figure, survey, "换成圆")).unwrap();
    assert_eq!(edited.part(survey), old);
    assert_eq!(edited.texts(survey), []);

    let failed = block_on(edit_part(&Script::new(["不行"]), &figure, survey, "x"));
    assert!(matches!(failed, Err(AskError::NoFigure(_))));
}

#[test]
fn a_part_edit_cannot_take_over_shared_definitions() {
    let figure = Figure::parse(SAMPLE).unwrap();
    let survey = part(&figure, "问卷调查");
    let script = Script::new([
        "<g id='survey'><defs><marker id='arrow'><path d='M0 0H1'/></marker></defs>\
        <path d='M300 400h9' stroke='#000' marker-end='url(#arrow)'/></g>",
    ]);
    let edited = block_on(edit_part(&script, &figure, survey, "x")).unwrap();
    let svg = edited.to_svg();
    assert_eq!(svg.matches("id=\"arrow\"").count(), 1);
    assert_eq!(svg.matches("id=\"arrow-2\"").count(), 1);
    assert_eq!(svg.matches("url(#arrow-2)").count(), 1);
}
