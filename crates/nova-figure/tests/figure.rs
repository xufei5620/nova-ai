//! 清理、编辑、点选和导出。

use nova_figure::{Color, Figure, Fonts, Issue, Key, ParseError, Scene};

const SAMPLE: &str = include_str!("../examples/figure/sample.svg");

fn sample() -> Figure {
    Figure::parse(SAMPLE).unwrap()
}

fn key(figure: &Figure, title: &str) -> Key {
    let parts = figure.parts();
    parts.iter().find(|part| part.title == title).unwrap().key
}

fn scene(figure: &Figure) -> Scene {
    Scene::new(figure, &Fonts::system()).unwrap()
}

fn color(text: &str) -> Color {
    text.parse().unwrap()
}

fn wrap(body: &str) -> String {
    format!(
        "<svg xmlns='http://www.w3.org/2000/svg' xmlns:xlink='http://www.w3.org/1999/xlink' \
         viewBox='0 0 200 100'>{body}</svg>"
    )
}

#[test]
fn drops_everything_that_runs_or_loads() {
    let figure = Figure::parse(&wrap(
        "<script>alert(1)</script>
         <style>@import url(https://bad.example/a.css); .b{fill:url(https://bad.example/b)}</style>
         <foreignObject><iframe xmlns='http://www.w3.org/1999/xhtml' src='https://bad.example'/></foreignObject>
         <image href='https://bad.example/p.png' width='9' height='9'/>
         <image href='file:///etc/passwd' width='9' height='9'/>
         <image href='data:image/svg+xml;base64,AAAA' width='9' height='9'/>
         <use xlink:href='https://bad.example/x.svg#a'/>
         <a xlink:href='javascript:alert(1)'><rect class='b' onclick='alert(1)' width='9' height='9'
            style='stroke:URL( \"//bad.example/c\" );filter:u\\72l(https://bad.example/d)'/></a>
         <rect width='5' height='5'><animate attributeName='href' to='javascript:alert(1)'/></rect>",
    ))
    .unwrap();
    let svg = figure.to_svg();
    for bad in [
        "script",
        "bad.example",
        "onclick",
        "file:",
        "style",
        "iframe",
        "animate",
        "base64",
    ] {
        assert!(!svg.contains(bad), "{bad}: {svg}");
    }
    assert!(svg.contains("<rect"), "{svg}");
    assert!(figure.removed().len() >= 3, "{:?}", figure.removed());
}

#[test]
fn refuses_entities_and_absurd_nesting() {
    let bomb =
        "<!DOCTYPE svg [<!ENTITY a 'aaaa'>]><svg xmlns='http://www.w3.org/2000/svg'>&a;</svg>";
    assert!(matches!(Figure::parse(bomb), Err(ParseError::Invalid(_))));
    let deep = wrap(&format!(
        "{}{}",
        "<g>".repeat(20_000),
        "</g>".repeat(20_000)
    ));
    assert_eq!(Figure::parse(&deep), Err(ParseError::TooLarge));
    let many = wrap(&"<path/>".repeat(60_000));
    assert_eq!(Figure::parse(&many), Err(ParseError::TooLarge));
    assert_eq!(Figure::parse(&wrap("<g/>")), Err(ParseError::Empty));
    assert!(
        Figure::parse("<!DOCTYPE svg PUBLIC 'a' 'b'><svg><rect width='1' height='1'/></svg>")
            .is_ok()
    );
}

#[test]
fn style_sheets_become_attributes() {
    let figure = Figure::parse(&wrap(
        "<style>.a{fill:red} #x{fill:rgba(0,0,255,.5)} text{font:bold 12px Arial}</style>
         <g color='green'><rect class='a' width='9' height='9'/><rect id='x' class='a' width='9' height='9'/>
         <circle r='3' fill='currentColor'/><text>A</text></g>",
    ))
    .unwrap();
    let svg = figure.to_svg();
    for good in [
        "#ff0000",
        "#0000ff",
        "fill-opacity=\"0.502\"",
        "#008000",
        "font-weight=\"bold\"",
        "font-size=\"12px\"",
    ] {
        assert!(svg.contains(good), "{good}: {svg}");
    }
}

#[test]
fn written_file_reads_back_the_same() {
    let svg = sample().to_svg();
    assert_eq!(Figure::parse(&svg).unwrap().to_svg(), svg);
}

#[test]
fn edits_touch_only_the_selected_part() {
    let mut figure = sample();
    let before = figure.to_svg();
    let part = key(&figure, "问卷调查");
    let texts = figure.texts(part);
    assert_eq!(texts[0].text, "问卷调查");
    figure.set_text(texts[0].key, "线上 <问卷> & \"调查\"");
    figure.recolor(part, color("#dcfce7"), color("#ffe4e6"));
    figure.set_note(part, "新的注释");

    let after = figure.to_svg();
    assert!(after.contains("线上 &lt;问卷&gt; &amp; &quot;调查&quot;"));
    let changed: Vec<_> = before
        .lines()
        .zip(after.lines())
        .filter(|(a, b)| a != b)
        .collect();
    assert_eq!(before.lines().count(), after.lines().count());
    assert_eq!(changed.len(), 3, "{changed:?}");
    assert_eq!(Figure::parse(&after).unwrap().to_svg(), after);

    figure.remove(part);
    assert!(figure.part(part).is_none());
}

#[test]
fn recoloring_a_line_takes_its_arrowhead_along() {
    let mut figure = sample();
    let (line, other) = (
        key(&figure, "文献综述 → 研究问题"),
        key(&figure, "研究问题 → 研究假设"),
    );
    assert_eq!(figure.colors(line), [color("#64748b")]);
    figure.recolor(line, color("#64748b"), color("#dc2626"));
    assert_eq!(figure.colors(line), [color("#dc2626")]);
    assert_eq!(figure.colors(other), [color("#64748b")]);
    let svg = figure.to_svg();
    assert_eq!(svg.matches("url(#arrow-dc2626)").count(), 1);
    assert_eq!(svg.matches("id=\"arrow-dc2626\"").count(), 1);
    assert!(scene(&figure).issues(&figure).is_empty());
}

#[test]
fn clicks_find_the_part_under_the_pointer() {
    let figure = sample();
    let scene = scene(&figure);
    let at = |x, y| {
        scene
            .hit(x, y, 4.)
            .map(|hit| figure.part(hit.part).unwrap().title)
    };
    assert_eq!(at(260., 120.).as_deref(), Some("文献综述"));
    // 框和文字属于同一个部分。
    assert_eq!(at(260., 147.).as_deref(), Some("文献综述"));
    assert_eq!(at(1120., 60.).as_deref(), Some("第一阶段：提出问题"));
    // 细线偏一点也能点到，离远了就不算。
    assert_eq!(at(430., 153.).as_deref(), Some("文献综述 → 研究问题"));
    assert_eq!(at(380., 300.).as_deref(), Some("研究假设 → 问卷调查"));
    assert_eq!(at(600., 20.), None);

    let area = scene.area(&figure, key(&figure, "文献综述")).unwrap();
    assert_eq!((area.x, area.width), (129., 262.));
}

#[test]
fn clicks_follow_transforms_and_hollow_shapes() {
    let figure = Figure::parse(&wrap(
        "<rect width='200' height='100' fill='#fff'/>
         <g transform='translate(100 50) rotate(45)'><rect x='-20' y='-2' width='40' height='4'/></g>
         <rect x='10' y='10' width='40' height='40' fill='none' stroke='#000'/>",
    ))
    .unwrap();
    let scene = scene(&figure);
    assert!(scene.hit(110., 60., 1.).is_some());
    // 在外接长方形里，但不在斜着的图形上。
    assert!(scene.hit(112., 40., 1.).is_none());
    assert!(scene.hit(30., 30., 1.).is_some());
}

#[test]
fn finds_layout_problems() {
    let ok = sample();
    assert_eq!(scene(&ok).issues(&ok), []);
    let figure = Figure::parse(&wrap(
        "<g><title>a</title><rect x='80' y='10' width='40' height='20' fill='#eee'/>
           <text x='100' y='25' font-size='12' text-anchor='middle'>放不下的很长文字</text></g>
         <text x='150' y='80' font-size='12'>伸到外面去的文字</text>
         <text x='60' y='80' font-size='12'>重叠</text><text x='62' y='81' font-size='12'>文字</text>
         <path d='M0 0H9' stroke='#000' marker-end='url(#nope)'/>",
    ))
    .unwrap();
    let issues = scene(&figure).issues(&figure);
    assert_eq!(
        issues,
        [
            Issue::Missing("nope".into()),
            Issue::OutsideBox("放不下的很长文字".into()),
            Issue::OutsideFigure("伸到外面去的文字".into()),
            Issue::Overlap("重叠".into(), "文字".into()),
        ]
    );
}

#[test]
fn exports_png_and_pdf() {
    let scene = scene(&sample());
    let picture = scene.draw(600.).unwrap();
    assert_eq!((picture.width, picture.height), (600, 385));
    assert!(scene.to_png(600.).unwrap().starts_with(b"\x89PNG"));
    let pdf = scene.to_pdf().unwrap();
    assert!(pdf.starts_with(b"%PDF"));
}

#[test]
fn moving_a_part_takes_its_arrows_along() {
    let mut figure = sample();
    let part = key(&figure, "问卷调查");
    let old = scene(&figure).area(&figure, part).unwrap();
    for _ in 0..2 {
        let area = scene(&figure).area(&figure, part).unwrap();
        assert!(figure.shift(part, area, -20., 5.));
    }
    let new = scene(&figure).area(&figure, part).unwrap();
    assert_eq!((new.x - old.x, new.y - old.y), (-40., 10.));
    let svg = figure.to_svg();
    assert!(svg.contains("translate(-40 10)"), "{svg}");
    // 连着的两条线仍然横平竖直，没连着的不动。
    assert!(
        svg.contains("M900 202L900 264.2L340 264.2L340 350"),
        "{svg}"
    );
    assert!(
        svg.contains("M340 462L340 515.8L260 515.8L260 590"),
        "{svg}"
    );
    assert!(svg.contains("M940 202V300H820V340"), "{svg}");
}

#[test]
fn moving_follows_the_pointer_inside_scaled_groups() {
    let mut figure = Figure::parse(&wrap(
        "<g transform='rotate(90 50 50) scale(2)'><g><title>a</title><rect x='5' y='5' width='10' height='10'/></g></g>",
    ))
    .unwrap();
    let part = key(&figure, "a");
    let old = scene(&figure).area(&figure, part).unwrap();
    assert!(figure.shift(part, old, 10., 4.));
    let new = scene(&figure).area(&figure, part).unwrap();
    assert!((new.x - old.x - 10.).abs() < 0.01 && (new.y - old.y - 4.).abs() < 0.01);
}
