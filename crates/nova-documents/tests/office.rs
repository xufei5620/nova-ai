use std::io::{Cursor, Write as _};

use nova_core::{Document, DocumentKind};
use nova_documents::{Control, ReadError, from_text};
use zip::{ZipWriter, write::SimpleFileOptions};

fn read(bytes: Vec<u8>) -> Result<Document, ReadError> {
    nova_documents::read(bytes, Control::default())
}

const LINKS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

fn package(parts: &[(&str, String)]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, text) in parts {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn links(links: &[(&str, &str, &str)]) -> String {
    let links = links.iter().map(|(id, kind, target)| {
        format!(r#"<Relationship Id="{id}" Type="{LINKS}/{kind}" Target="{target}"/>"#)
    });
    format!(
        "<Relationships>{}</Relationships>",
        links.collect::<String>()
    )
}

fn word(body: &str) -> Vec<u8> {
    let heading = r#"<w:style w:type="paragraph" w:styleId="1"><w:name w:val="heading 1"/>
        <w:pPr><w:numPr><w:numId w:val="1"/></w:numPr></w:pPr></w:style>"#;
    let level = |index, format, text, style| {
        format!(
            r#"<w:lvl w:ilvl="{index}"><w:start w:val="1"/><w:numFmt w:val="{format}"/>{style}<w:lvlText w:val="{text}"/></w:lvl>"#
        )
    };
    let levels = level(
        0,
        "chineseCountingThousand",
        "第%1条",
        r#"<w:pStyle w:val="1"/>"#,
    ) + &level(1, "decimal", "%2.", "");
    let root = r#"xmlns:w="w" xmlns:m="m" xmlns:mc="mc" xmlns:pic="pic" xmlns:wp="wp""#;
    package(&[
        (
            "_rels/.rels",
            links(&[("a", "officeDocument", "word/document.xml")]),
        ),
        (
            "word/_rels/document.xml.rels",
            links(&[
                ("a", "styles", "styles.xml"),
                ("b", "numbering", "/word/numbering.xml"),
                ("c", "footnotes", "footnotes.xml"),
                ("d", "comments", "comments.xml"),
            ]),
        ),
        (
            "word/styles.xml",
            format!("<w:styles {root}>{heading}</w:styles>"),
        ),
        (
            "word/numbering.xml",
            format!(
                r#"<w:numbering {root}><w:abstractNum w:abstractNumId="7">{levels}</w:abstractNum>
                <w:num w:numId="1"><w:abstractNumId w:val="7"/></w:num></w:numbering>"#
            ),
        ),
        (
            "word/footnotes.xml",
            format!(
                r#"<w:footnotes {root}><w:footnote w:id="2"><w:p><w:r><w:t>见附件</w:t></w:r></w:p></w:footnote></w:footnotes>"#
            ),
        ),
        (
            "word/comments.xml",
            format!(
                r#"<w:comments {root}><w:comment w:id="0" w:author="王"><w:p><w:r><w:t>太贵</w:t></w:r></w:p></w:comment></w:comments>"#
            ),
        ),
        (
            "word/document.xml",
            format!("<w:document {root}><w:body>{body}</w:body></w:document>"),
        ),
    ])
}

fn paragraph(properties: &str, text: &str) -> String {
    format!("<w:p><w:pPr>{properties}</w:pPr><w:r><w:t>{text}</w:t></w:r></w:p>")
}

fn text(bytes: Vec<u8>) -> String {
    let document = read(bytes).unwrap();
    assert_eq!(document.notice, None);
    document.text
}

#[test]
fn word_keeps_automatic_numbers() {
    let heading = r#"<w:pStyle w:val="1"/>"#;
    let item = r#"<w:numPr><w:ilvl w:val="1"/><w:numId w:val="1"/></w:numPr>"#;
    let body = [
        paragraph(heading, "租金"),
        paragraph(item, "按月付"),
        paragraph(item, "可转账"),
        paragraph(heading, "期限"),
        paragraph(item, "一年"),
    ];
    assert_eq!(
        text(word(&body.concat())),
        "# 第一条 租金\n1. 按月付\n2. 可转账\n# 第二条 期限\n1. 一年"
    );
}

#[test]
fn word_reads_what_is_visible() {
    let body = r#"
        <w:p><w:r><w:t>价格</w:t></w:r>
            <w:del><w:r><w:delText>九</w:delText></w:r></w:del>
            <w:ins><w:r><w:t>八</w:t></w:r></w:ins>
            <w:r><w:footnoteReference w:id="2"/></w:r><w:r><w:commentReference w:id="0"/></w:r></w:p>
        <w:tbl><w:tr><w:tc><w:p><w:r><w:t>甲</w:t></w:r></w:p><w:p><w:r><w:t>方</w:t></w:r></w:p></w:tc>
            <w:tc><w:p/></w:tc></w:tr></w:tbl>
        <w:p><w:r><mc:AlternateContent>
            <mc:Choice><w:drawing><wp:docPr descr="公司 标志"/><pic:pic/></w:drawing></mc:Choice>
            <mc:Fallback><w:t>重复</w:t></mc:Fallback></mc:AlternateContent></w:r></w:p>
        <w:p><m:oMath><m:f><m:num><m:r><m:t>a+b</m:t></m:r></m:num><m:den><m:r><m:t>2</m:t></m:r></m:den></m:f></m:oMath></w:p>
        <w:p><w:r><w:ruby><w:rt><w:r><w:t>とうきょう</w:t></w:r></w:rt><w:rubyBase><w:r><w:t>東京</w:t></w:r></w:rubyBase></w:ruby></w:r></w:p>"#;
    assert_eq!(
        text(word(body)),
        "价格八[注 1][批注 2]\n| 甲 方 |  |\n[图片: 公司 标志]\n(a+b)/2\n東京\n\n\
         [注释和批注]\n[注 1] 见附件\n[批注 2] 王: 太贵"
    );
}

#[test]
fn slides_follow_the_show_order_and_include_notes() {
    let root = format!(r#"xmlns:p="p" xmlns:a="a" xmlns:r="{LINKS}" xmlns:c="c""#);
    let shape = |kind: &str, text: &str| {
        format!(
            r#"<p:sp><p:nvSpPr><p:nvPr><p:ph type="{kind}"/></p:nvPr></p:nvSpPr>
            <p:txBody><a:p><a:r><a:t>{text}</a:t></a:r></a:p></p:txBody></p:sp>"#
        )
    };
    let slide = |show: &str, shapes: &str| format!("<p:sld {root} {show}>{shapes}</p:sld>");
    let chart = r#"<p:graphicFrame><a:graphic><a:graphicData><c:chart r:id="c"/></a:graphicData></a:graphic></p:graphicFrame>"#;
    let points = |values: [&str; 2]| {
        let [a, b] = values;
        format!(r#"<c:pt idx="0"><c:v>{a}</c:v></c:pt><c:pt idx="1"><c:v>{b}</c:v></c:pt>"#)
    };
    let bytes = package(&[
        (
            "_rels/.rels",
            links(&[("a", "officeDocument", "ppt/presentation.xml")]),
        ),
        (
            "ppt/presentation.xml",
            format!(
                r#"<p:presentation {root}><p:sldIdLst><p:sldId id="9" r:id="two"/><p:sldId id="8" r:id="one"/></p:sldIdLst></p:presentation>"#
            ),
        ),
        (
            "ppt/_rels/presentation.xml.rels",
            links(&[
                ("one", "slide", "slides/slide1.xml"),
                ("two", "slide", "slides/slide2.xml"),
            ]),
        ),
        (
            "ppt/slides/slide1.xml",
            slide(r#"show="0""#, &shape("body", "后讲")),
        ),
        (
            "ppt/slides/slide2.xml",
            slide("", &(shape("title", "先讲") + chart)),
        ),
        (
            "ppt/slides/_rels/slide2.xml.rels",
            links(&[
                ("c", "chart", "../charts/c.xml"),
                ("n", "notesSlide", "../notes/n.xml"),
            ]),
        ),
        (
            "ppt/charts/c.xml",
            format!(
                "<c:chartSpace {root}><c:ser><c:tx><c:v>收入</c:v></c:tx><c:cat>{}</c:cat><c:val>{}</c:val></c:ser></c:chartSpace>",
                points(["一月", "二月"]),
                points(["10", "20"])
            ),
        ),
        (
            "ppt/notes/n.xml",
            slide("", &(shape("sldNum", "1") + &shape("body", "慢一点"))),
        ),
    ]);
    assert_eq!(
        text(bytes),
        "[第 1 张幻灯片]\n# 先讲\n[图表]\n收入: 一月=10, 二月=20\n备注: 慢一点\n\n[第 2 张幻灯片]（隐藏）\n后讲"
    );
}

fn excel(rows: &str) -> Vec<u8> {
    let main = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    package(&[
        (
            "_rels/.rels",
            links(&[("a", "officeDocument", "xl/workbook.xml")]),
        ),
        (
            "xl/workbook.xml",
            format!(
                r#"<workbook xmlns="{main}" xmlns:r="{LINKS}"><sheets><sheet name="账" sheetId="1" r:id="s"/></sheets></workbook>"#
            ),
        ),
        (
            "xl/_rels/workbook.xml.rels",
            links(&[("s", "worksheet", "worksheets/sheet1.xml")]),
        ),
        (
            "xl/worksheets/sheet1.xml",
            format!(r#"<worksheet xmlns="{main}"><sheetData>{rows}</sheetData></worksheet>"#),
        ),
    ])
}

#[test]
fn sheets_keep_positions_and_uncalculated_formulas() {
    let rows = r#"<row r="2"><c r="B2" t="inlineStr"><is><t>房租</t></is></c><c r="C2"><v>0.30000000000000004</v></c></row>
        <row r="3"><c r="C3"><f>SUM(C1:C2)</f></c></row>
        <row r="1048576"><c r="XFD1048576"><v>1</v></c></row>"#;
    let text = text(excel(rows));
    let lines: Vec<_> = text.lines().skip(1).collect();
    assert_eq!(
        lines,
        [
            "2\t\t房租\t0.3",
            "3\t\t\t=SUM(C1:C2)",
            "1048576\tXFD1048576=1"
        ]
    );
}

#[test]
fn long_sheets_are_read_to_the_end() {
    let rows: String = (1..=60000)
        .map(|row| format!(r#"<row r="{row}"><c r="A{row}"><v>1234567</v></c></row>"#))
        .collect();
    let document = read(excel(&rows)).unwrap();
    assert_eq!((document.count, document.notice), (60000, None));
    assert!(document.text.ends_with("\n60000\t1234567"));
}

#[test]
fn csv_becomes_a_sheet_and_long_lines_are_split() {
    let csv = "姓名;备注\n王;\"a;b\n\"\n";
    let document = from_text("x.CSV", csv).unwrap();
    assert_eq!(document.kind, DocumentKind::Sheet);
    assert_eq!(document.text, "[工作表: x.CSV]\n1\t姓名\t备注\n2\t王\ta;b");
    let document = from_text("x.txt", &"长".repeat(5000)).unwrap();
    assert_eq!(document.text.lines().count(), 5);
}

#[test]
fn bad_files_do_not_crash() {
    let deep = "<w:tbl>".repeat(50_000) + &"</w:tbl>".repeat(50_000);
    assert!(read(word(&deep)).is_err());
    assert_eq!(read(word("<w:p>")), Err(ReadError::Unreadable));
    assert_eq!(read(word("<w:p/>")), Err(ReadError::Empty));
    let other = package(&[("a.txt", "普通压缩包".into())]);
    assert_eq!(read(other), Err(ReadError::Unsupported));
}

/// 每页一行文字的 PDF，空字符串是空白页。
fn pdf(pages: &[&str]) -> Vec<u8> {
    let kids: Vec<_> = (0..pages.len())
        .map(|i| format!("{} 0 R", 4 + i * 2))
        .collect();
    let mut objects = vec![
        "<</Type/Catalog/Pages 2 0 R>>".to_string(),
        format!(
            "<</Type/Pages/Count {}/Kids[{}]>>",
            pages.len(),
            kids.join(" ")
        ),
        "<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>".into(),
    ];
    for (index, text) in pages.iter().enumerate() {
        let content = format!("BT /F 12 Tf 72 700 Td ({text}) Tj ET");
        objects.push(format!(
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 600 800]/Resources<</Font<</F 3 0 R>>>>/Contents {} 0 R>>",
            5 + index * 2
        ));
        objects.push(format!(
            "<</Length {}>>stream\n{content}\nendstream",
            content.len()
        ));
    }
    let mut file = "%PDF-1.4\n".to_string();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(file.len());
        file.push_str(&format!("{} 0 obj\n{object}\nendobj\n", index + 1));
    }
    let start = file.len();
    file.push_str(&format!(
        "xref\n0 {}\n0000000000 65535 f \n",
        objects.len() + 1
    ));
    for offset in offsets {
        file.push_str(&format!("{offset:010} 00000 n \n"));
    }
    file.push_str(&format!(
        "trailer<</Size {}/Root 1 0 R>>\nstartxref\n{start}\n%%EOF",
        objects.len() + 1
    ));
    file.into_bytes()
}

#[test]
fn pdf_marks_pages() {
    let document = read(pdf(&["The first page", "", "", "The last page"])).unwrap();
    assert_eq!(document.notice, None);
    assert!(document.text.contains("[第 1 页]\nThe first page\n"));
    assert!(document.text.ends_with("[第 4 页]\nThe last page"));
    let pages = nova_documents::pdf_pages(pdf(&["One", ""])).unwrap();
    assert_eq!(
        pages.iter().map(|p| p.trim()).collect::<Vec<_>>(),
        ["One", ""]
    );
    assert_eq!(read(pdf(&["", ""])), Err(ReadError::Empty));
}

const PHOTO: &[u8] = include_bytes!("photo.jpg");

#[test]
fn pictures_of_text_are_recognized() {
    let progress = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = progress.clone();
    let control = Control::new(move |done, total| seen.lock().unwrap().push((done, total)));
    let size = image::load_from_memory(PHOTO).unwrap();
    let mut scan = format!(
        "%PDF-1.4\n1 0 obj\n<</Type/Catalog/Pages 2 0 R>>\nendobj\n\
         2 0 obj\n<</Type/Pages/Count 1/Kids[3 0 R]>>\nendobj\n\
         3 0 obj\n<</Type/Page/Parent 2 0 R/MediaBox[0 0 600 150]/Resources<</XObject<</I 4 0 R>>>>/Contents 5 0 R>>\nendobj\n\
         5 0 obj\n<</Length 28>>stream\nq 600 0 0 150 0 0 cm /I Do Q\nendstream\nendobj\n\
         4 0 obj\n<</Type/XObject/Subtype/Image/Width {}/Height {}/ColorSpace/DeviceRGB/BitsPerComponent 8/Filter/DCTDecode/Length {}>>stream\n",
        size.width(), size.height(), PHOTO.len()
    )
    .into_bytes();
    scan.extend(PHOTO);
    scan.extend(b"\nendstream\nendobj\ntrailer<</Size 6/Root 1 0 R>>\n%%EOF");
    let document = nova_documents::read(scan, control).unwrap();
    assert_eq!(
        document.text,
        "[第 1 页]\n房屋租赁合同\n甲方（出租人）：王小明身份证号：310101199001011234"
    );
    assert_eq!((document.recognized, document.images.len()), (1, 1));
    assert_eq!(*progress.lock().unwrap(), [(0, 1), (1, 1)]);
}

#[test]
fn cancelling_stops_reading() {
    let control = Control::default();
    control.cancel();
    let result = nova_documents::read(pdf(&["The first page"]), control);
    assert_eq!(result, Err(ReadError::Cancelled));
}
