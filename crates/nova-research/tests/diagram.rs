//! 按论文画图，AI 的回答是事先写好的。

use std::{cell::RefCell, collections::VecDeque};

use futures_executor::block_on;
use nova_core::{Backend, EventStream, Message, SessionEvent, event_channel};
use nova_figure::{Fonts, Issue};
use nova_harness::Document;
use nova_research::{Diagram, DiagramError, draw_diagram};

const ONE: &str = "We first collect ten thousand reviews from public websites.";
const TWO: &str = "A classifier is then trained on the cleaned reviews.";

fn document() -> Document {
    let filler = "This page contains ordinary words that make it long enough to read. ";
    Document::from_pages(vec![format!("{filler}{ONE}"), format!("{filler}{TWO}")]).unwrap()
}

struct Script {
    replies: RefCell<VecDeque<String>>,
    asked: RefCell<Vec<Vec<Message>>>,
}

impl Backend for Script {
    fn start(&self, history: &[Message]) -> EventStream {
        self.asked.borrow_mut().push(history.to_vec());
        let (tx, rx) = event_channel();
        let reply = self.replies.borrow_mut().pop_front();
        let event = match reply {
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

fn draw(replies: &[&str]) -> (Result<Diagram, DiagramError>, Vec<Vec<Message>>) {
    let script = Script {
        replies: RefCell::new(replies.iter().map(|text| text.to_string()).collect()),
        asked: RefCell::default(),
    };
    let fonts = Fonts::system();
    let result = block_on(draw_diagram(&script, &document(), "画方法流程", &fonts));
    (result, script.asked.into_inner())
}

fn outline(invented: &str) -> String {
    format!(
        r#"{{"title":"方法流程","stages":[{{"id":"n9","name":"准备"}}],"items":[
        {{"id":"a","stage":"n9","name":"收集评论","note":"从网站收集。","quote":"{ONE}"}},
        {{"id":"x","stage":null,"name":"专家打分","note":"","quote":"{invented}"}},
        {{"id":"b","stage":null,"name":"训练分类器","note":"","quote":"{TWO}"}}],
        "links":[{{"from":"a","to":"b"}},{{"from":"x","to":"b"}}]}}"#
    )
}

fn svg(second: &str, extra: &str) -> String {
    format!(
        "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 800 400'>
        <g id='title'><title>t</title><text x='300' y='40' font-size='20'>方法流程</text></g>
        <g id='s1'><title>s</title><desc>AI 乱写的</desc><rect x='40' y='60' width='300' height='200' fill='#eee'/><text x='60' y='90' font-size='18'>准备</text>
          <g id='n1'><title>a</title><rect x='60' y='120' width='200' height='80' fill='#fff'/><text x='80' y='150' font-size='18'>收集</text><text x='80' y='180' font-size='18'>评论</text></g></g>
        <g id='n2'><title>b</title><rect x='500' y='120' width='200' height='80' fill='#fff'/><text x='520' y='160' font-size='18'>{second}</text></g>
        <g id='n1-n2'><title>c</title><path d='M260 160H500' stroke='#000'/></g>{extra}</svg>"
    )
}

#[test]
fn every_box_carries_a_sentence_found_in_the_paper() {
    let (result, asked) = draw(&[
        &outline("Experts scored every single review by hand."),
        &outline("Experts scored every single review by hand."),
        &svg("训练分类器", ""),
    ]);
    let diagram = result.unwrap();
    assert_eq!(diagram.dropped, ["专家打分"]);
    assert_eq!(diagram.issues, []);
    let pages: Vec<_> = diagram.sources.iter().map(|source| source.page).collect();
    assert_eq!(pages, [1, 2]);

    let note = |id| {
        let key = diagram.figure.part_by_id(id).unwrap();
        diagram.figure.part(key).unwrap()
    };
    assert_eq!(note("n1").title, "收集评论");
    assert_eq!(
        note("n1").note,
        format!("从网站收集。 原文（第 1 页）：{ONE}")
    );
    assert_eq!(note("n1-n2").title, "收集评论 → 训练分类器");
    assert!(!diagram.figure.to_svg().contains("乱写"));
    // 画图时没有再给它论文，也没有提到被去掉的内容。
    let drawing = &asked.last().unwrap()[0].text;
    assert!(!drawing.contains("ordinary words") && !drawing.contains("专家打分"));
    assert!(
        drawing.contains("框 id=n1，在分区 s1 里：收集评论"),
        "{drawing}"
    );
}

#[test]
fn a_changed_or_added_word_is_reported() {
    let good = outline(TWO);
    let wrong = svg(
        "训练",
        "<text x='10' y='390' font-size='12'>准确率 99%</text>",
    )
    .replace("n1-n2", "n1-n3");
    let (result, asked) = draw(&[&good.replace("专家打分", "清洗"), &wrong, &wrong]);
    let issues = result.unwrap().issues;
    assert!(
        issues.contains(&Issue::Extra("准确率99%".into())),
        "{issues:?}"
    );
    assert!(
        issues.contains(&Issue::NotDrawn("清洗".into())),
        "{issues:?}"
    );
    assert_eq!(asked.len(), 3);
}

#[test]
fn nothing_is_drawn_without_support() {
    let invented = outline("x").replace(ONE, "nope").replace(TWO, "nope");
    assert_eq!(draw(&[&invented, &invented]).0, Err(DiagramError::NoSource));
    assert_eq!(draw(&["不知道", "不知道"]).0, Err(DiagramError::Unreadable));
}
