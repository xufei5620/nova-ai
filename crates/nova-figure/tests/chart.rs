//! 读表格和画数据图。数字只能来自表格。

use futures_executor::block_on;
use nova_core::{Backend, EventStream, Message, SessionEvent, event_channel};
use nova_figure::{
    AskError, Chart, ChartError, ChartKind, ChartSpec, Combine, Figure, Fonts, Scene, Table,
    TableError, choose_chart, draw_chart, edit_part,
};

fn table(text: &str) -> Table {
    Table::read(text.as_bytes()).unwrap()
}

fn spec(kind: ChartKind, x: &str, y: &[&str]) -> ChartSpec {
    ChartSpec {
        kind,
        x: x.into(),
        y: y.iter().map(|name| name.to_string()).collect(),
        error: Vec::new(),
        series: None,
        combine: None,
        only: Default::default(),
        title: "标题".into(),
        x_label: x.into(),
        y_label: "数值".into(),
    }
}

/// 画出来，并确认排版没有问题。
fn draw(table: &Table, spec: &ChartSpec) -> (Chart, Scene) {
    let chart = draw_chart(table, spec).unwrap();
    let scene = Scene::new(&chart.figure, &Fonts::system()).unwrap();
    assert_eq!(scene.issues(&chart.figure), []);
    (chart, scene)
}

fn notes(figure: &Figure) -> Vec<(String, String)> {
    let parts = figure.parts().into_iter();
    parts
        .filter(|part| part.note.contains("表格第"))
        .map(|part| (part.title, part.note))
        .collect()
}

/// 一行一条记录的表格：按列分组、相加、只挑一部分，都由程序来算，并写明出处。
#[test]
fn combines_rows_of_a_long_table() {
    let long = table(
        "月份,门店,品类,金额\n1月,甲,茶,10.5\n1月,甲,饼,2\n1月,乙,茶,7\n2月,甲,茶,4\n2月,乙,茶,\n2月,乙,饼,1\n",
    );
    let mut wanted = spec(ChartKind::Line, "月份", &["金额"]);
    wanted.series = Some("门店".into());
    let (names, unsplit) = (["1月".to_string()], draw_chart(&long, &wanted));
    assert_eq!(unsplit.unwrap_err(), ChartError::Repeated(names[0].clone()));

    wanted.combine = Some(Combine::Sum);
    let (chart, _) = draw(&long, &wanted);
    let parts = chart.figure.parts();
    let noted: Vec<_> = parts.iter().map(|part| part.note.as_str()).collect();
    for note in [
        "甲: 12.5（表格里 2 行相加）",
        "乙: 7（表格第 4 行）",
        "甲: 4（表格第 5 行）",
        "乙: 1（表格第 7 行）",
    ] {
        assert!(noted.contains(&note), "{note} {noted:?}");
    }
    assert_eq!(chart.missing, 1);
    assert_eq!(chart.note.as_deref(), Some("“月份”相同的几行已相加"));

    wanted.series = None;
    wanted.combine = Some(Combine::Average);
    wanted.only.insert("品类".into(), vec!["茶".into()]);
    let (chart, _) = draw(&long, &wanted);
    let parts = chart.figure.parts();
    assert!(
        parts
            .iter()
            .any(|part| part.note.contains("8.75（表格里 2 行的平均）"))
    );
    assert!(chart.note.unwrap().contains("“品类”是茶"));

    wanted.only.insert("品类".into(), vec!["汤".into()]);
    assert_eq!(draw_chart(&long, &wanted).unwrap_err(), ChartError::NoRows);

    // 散点图按列分颜色，每一行仍是一个点。
    let points = table("身高,体重,班\n150,40,一\n150,42,一\n160,50,二\n");
    let mut wanted = spec(ChartKind::Scatter, "身高", &["体重"]);
    wanted.series = Some("班".into());
    let (chart, _) = draw(&points, &wanted);
    assert_eq!(notes(&chart.figure).len(), 3);
    assert_eq!(chart.missing, 0);

    // 模型没写或写成空的都算没有。
    let json = r#"{"kind":"bar","x":"月份","y":"金额","error":null,"series":null,"combine":"mean","only":null,"title":null}"#;
    let read: ChartSpec = serde_json::from_str(json).unwrap();
    assert_eq!(read.combine, Some(Combine::Average));
}

#[test]
fn pies_show_shares_worked_out_by_the_program() {
    let sales = table("门店,金额\n甲,10\n乙,20\n甲,10\n丙,\n");
    let wanted = spec(ChartKind::Pie, "门店", &["金额"]);
    let (chart, _) = draw(&sales, &wanted);
    let parts = chart.figure.parts();
    let noted: Vec<_> = parts.iter().map(|part| part.note.as_str()).collect();
    for note in [
        "金额: 20, 50.0%（表格第 3 行）",
        "金额: 20, 50.0%（表格里 2 行相加）",
    ] {
        assert!(noted.contains(&note), "{note} {noted:?}");
    }
    assert_eq!(chart.missing, 1);

    // 太多小块合成一块，并且说出来。
    let rows: String = (1..=12).map(|n| format!("店{n},{n}\n")).collect();
    let (chart, _) = draw(&table(&format!("门店,金额\n{rows}")), &wanted);
    assert!(chart.note.unwrap().contains("5 项"));

    let (chart, _) = draw(&table("门店,金额\n甲,3\n"), &wanted);
    assert_eq!(chart.note, None);
    let losses = table("门店,金额\n甲,3\n乙,-1\n");
    assert_eq!(
        draw_chart(&losses, &wanted).unwrap_err(),
        ChartError::NoShare
    );
}

#[test]
fn reads_tables_from_different_programs() {
    let (gbk, _, _) = encoding_rs::GBK.encode("城市,人口\r\n北京,2189\r\n上海,2487\r\n");
    assert_eq!(Table::read(&gbk).unwrap().headers(), ["城市", "人口"]);
    let (sjis, _, _) =
        encoding_rs::SHIFT_JIS.encode("都市,人口\r\n東京都,1400\r\nおおさか,880\r\n");
    assert_eq!(Table::read(&sjis).unwrap().headers(), ["都市", "人口"]);
    let tabs = table("\u{feff}a\tb\n\"1,5\"\t2\n\n");
    assert_eq!(tabs.headers(), ["a", "b"]);
    assert_eq!(tabs.rows(), [["1,5", "2"]]);
    // 没有名字、重名和缺格子的列。
    let messy = table("x,,x\n1,2\n");
    assert_eq!(messy.headers(), ["x", "列 2", "x (2)"]);
    assert_eq!(messy.rows(), [["1", "2", ""]]);

    assert_eq!(Table::read(b"PK\x03\x04\0\0"), Err(TableError::NotText));
    assert_eq!(Table::read(b"a,b\n"), Err(TableError::Empty));
    assert_eq!(Table::read(b" \n"), Err(TableError::Empty));
}

#[test]
fn bar_heights_match_the_table() {
    let table = table("组别,得分\n甲,\"1,000\"\n乙,2000\n丙,-500\n丁,\n");
    let (chart, scene) = draw(&table, &spec(ChartKind::Bar, "组别", &["得分"]));
    assert_eq!(chart.missing, 1);
    assert_eq!(
        notes(&chart.figure),
        [
            ("甲".into(), "得分: 1,000（表格第 2 行）".into()),
            ("乙".into(), "得分: 2000（表格第 3 行）".into()),
            ("丙".into(), "得分: -500（表格第 4 行）".into()),
        ]
    );
    let height = |title: &str| {
        let parts = chart.figure.parts();
        let part = parts.iter().find(|part| part.title == title).unwrap();
        scene.area(&chart.figure, part.key).unwrap().height
    };
    // 每根柱子上面的数字占的高度一样，所以差值只来自柱子。
    let (a, b, c) = (height("甲"), height("乙"), height("丙"));
    assert!((b - a) > 0. && (a - c) > 0.);
    assert!(((b - a) / (a - c) - 2.).abs() < 0.15, "{a} {b} {c}");
}

#[test]
fn lines_keep_real_distances_and_break_at_gaps() {
    let table = table("年份,甲,乙\n2020,1,2\n2010,3,4\n2012,,5\n2014,2,1\n");
    let (chart, _) = draw(&table, &spec(ChartKind::Line, "年份", &["甲", "乙"]));
    let titles: Vec<_> = notes(&chart.figure)
        .into_iter()
        .map(|(title, _)| title)
        .collect();
    assert_eq!(
        titles,
        ["2010", "2014", "2020", "2010", "2012", "2014", "2020"]
    );
    let svg = chart.figure.to_svg();
    let paths: Vec<_> = svg
        .lines()
        .filter(|line| line.contains("stroke-linejoin"))
        .collect();
    assert_eq!(paths.len(), 2);
    // 甲在 2012 年断开，乙没有断。
    let breaks: Vec<_> = paths
        .iter()
        .map(|path| path.split(" d=\"").nth(1).unwrap().matches('M').count())
        .collect();
    assert_eq!(breaks, [2, 1]);
}

#[test]
fn many_kinds_of_tables_lay_out_cleanly() {
    let long = table(
        "国家和地区,指标\n大不列颠及北爱尔兰联合王国,12345678\n美利坚合众国,2345678\n刚果民主共和国,345678\n特立尼达和多巴哥,45678\n圣文森特和格林纳丁斯,5678\n沙特阿拉伯王国,678\n阿拉伯联合酋长国,78\n",
    );
    draw(&long, &spec(ChartKind::Bar, "国家和地区", &["指标"]));
    let small = table("x,y\n0.1,0.00012\n0.2,0.00019\n0.35,0.00011\n");
    draw(&small, &spec(ChartKind::Scatter, "x", &["y"]));
    let mut many = String::from("t,a,b,c\n");
    for index in 0..500 {
        many.push_str(&format!("{index},{},{},{}\n", index % 17, index % 5, index));
    }
    draw(
        &table(&many),
        &spec(ChartKind::Scatter, "t", &["a", "b", "c"]),
    );
    let wide = table(
        "g,第一季度收入,第二季度收入,第三季度收入,第四季度收入,第五季度收入,第六季度收入,第七季度收入\na,1,2,3,4,5,6,7\nb,0,0,0,0,0,0,0\n",
    );
    let names: Vec<_> = wide.headers()[1..].iter().map(String::as_str).collect();
    draw(&wide, &spec(ChartKind::Bar, "g", &names));
    for one in ["x,y\n5,0\n", "x,y\n5,3\n"] {
        for kind in [ChartKind::Bar, ChartKind::Line, ChartKind::Scatter] {
            draw(&table(one), &spec(kind, "x", &["y"]));
        }
    }
}

#[test]
fn error_bars_come_from_their_column() {
    let table = table("组,均值,标准差\n对照,10,1.5\n实验,14,2\n");
    let mut spec = spec(ChartKind::Bar, "组", &["均值"]);
    spec.error = vec![Some("标准差".into())];
    let (chart, _) = draw(&table, &spec);
    assert_eq!(notes(&chart.figure)[0].1, "均值: 10 ± 1.5（表格第 2 行）");
}

#[test]
fn refuses_instead_of_guessing() {
    let table = table("组,值,备注\n甲,1,a\n甲,2,b\n");
    let error = |spec: &ChartSpec| draw_chart(&table, spec).unwrap_err();
    assert_eq!(
        error(&spec(ChartKind::Bar, "组", &["值"])),
        ChartError::Repeated("甲".into())
    );
    assert_eq!(
        error(&spec(ChartKind::Bar, "组", &["没有"])),
        ChartError::NoColumn("没有".into())
    );
    assert_eq!(
        error(&spec(ChartKind::Scatter, "值", &["备注"])),
        ChartError::NotNumbers("备注".into())
    );
    assert_eq!(
        error(&spec(ChartKind::Scatter, "组", &["值"])),
        ChartError::NotNumbers("组".into())
    );
    assert_eq!(
        error(&spec(ChartKind::Bar, "组", &[])),
        ChartError::WrongCount
    );
}

#[test]
fn guesses_a_first_chart_without_ai() {
    let spec = ChartSpec::guess(&table("年份,说明,销量\n2020,a,1\n2021,b,2\n")).unwrap();
    assert_eq!(
        (spec.kind, spec.y),
        (ChartKind::Line, vec!["销量".to_string()])
    );
    assert_eq!(ChartSpec::guess(&table("a,b\nx,y\n")), None);
}

struct Script(std::cell::RefCell<Vec<String>>);

impl Backend for Script {
    fn start(&self, _: &[Message]) -> EventStream {
        let (tx, rx) = event_channel();
        let reply = self.0.borrow_mut().remove(0);
        tx.unbounded_send(SessionEvent::TextDelta(reply)).unwrap();
        tx.unbounded_send(SessionEvent::Completed).unwrap();
        rx
    }
}

#[test]
fn the_ai_picks_columns_but_never_numbers() {
    let table = table("年份,销量\n2020,1\n2021,2\n");
    let wrong = r#"{"kind":"line","x":"年","y":["销量"]}"#;
    let right = "```json\n{\"kind\":\"line\",\"x\":\"年份\",\"y\":[\"销量\"],\"data\":[9,9],\"error\":[null]}\n```";
    let script = Script(vec![wrong.into(), right.into()].into());
    let spec = block_on(choose_chart(&script, &table, "画折线")).unwrap();
    let (chart, _) = draw(&table, &spec);
    assert_eq!(notes(&chart.figure)[1].1, "销量: 2（表格第 3 行）");

    let script = Script(vec![wrong.into(), wrong.into()].into());
    let error = block_on(choose_chart(&script, &table, "x")).unwrap_err();
    assert_eq!(error, AskError::Chart(ChartError::NoColumn("年".into())));
}

#[test]
fn the_ai_may_not_edit_data_even_after_reopening() {
    let table = table("组,值\n甲,1\n");
    let (chart, _) = draw(&table, &spec(ChartKind::Bar, "组", &["值"]));
    let figure = Figure::parse(&chart.figure.to_svg()).unwrap();
    let find = |title: &str| {
        let parts = figure.parts();
        parts.iter().find(|part| part.title == title).unwrap().key
    };
    let script = || Script(vec!["<text>新标题</text>".into()].into());
    for data in ["甲", "纵轴", "横轴"] {
        let result = block_on(edit_part(&script(), &figure, find(data), "高一点"));
        assert_eq!(result, Err(AskError::Data));
    }
    let area = Scene::new(&figure, &Fonts::system())
        .unwrap()
        .area(&figure, find("甲"))
        .unwrap();
    assert!(!figure.clone().shift(find("甲"), area, 5., 0.));
    assert!(block_on(edit_part(&script(), &figure, find("标题"), "换标题")).is_ok());
}
