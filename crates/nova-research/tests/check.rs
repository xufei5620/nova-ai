use nova_research::{Kind, Manuscript, Pack, Style, check};

fn kinds(text: &str, pack: Option<Pack>) -> Vec<(Kind, String)> {
    check(&Manuscript::from_text(text), pack)
        .issues
        .into_iter()
        .map(|issue| (issue.kind, issue.excerpt))
        .collect()
}

const NUMBERED: &str = "\
摘要
深度学习在图像识别上进展很快[1]，后续工作[2-3]做了改进，也有人提出质疑[6]。
区间 [0, 1] 上的函数不算引用。代表 3 个类别。

图 1 模型结构
如图 1 所示，模型分三层。结果见表 2。

表 1 数据集
表 3 结果

参考文献
[1] 张三, 李四. 深度学习综述[J]. 计算机学报, 2020, 43(1): 1-20.
[2] Smith J, Jones K. Image recognition at scale[J]. Nature, 2019,
    567: 100-110.
[3] 王五. 神经网络[M]. 北京: 科学出版社.
[5] 赵六. 一种新方法. 2021.
[5] 张三, 李四. 深度学习综述[J]. 计算机学报, 2020, 43(1): 1-20.

致谢
感谢导师[9]。
";

#[test]
fn reconciles_numbered_citations() {
    let manuscript = Manuscript::from_text(NUMBERED);
    assert_eq!(manuscript.references.len(), 5);
    assert!(
        manuscript.references[1]
            .text
            .ends_with("2019, 567: 100-110.")
    );
    let report = check(&manuscript, None);
    assert_eq!(report.pack, Pack::Gb7714);
    assert_eq!(report.style, Style::Numeric);
    assert_eq!(report.citations, 4);
    let found: Vec<_> = report
        .issues
        .iter()
        .map(|i| (i.kind, i.detail.as_str()))
        .collect();
    assert!(
        found.contains(&(Kind::MissingReference, "[6]")),
        "{found:?}"
    );
    assert!(
        found.contains(&(Kind::MissingReference, "[9]")),
        "{found:?}"
    );
    assert_eq!(report.count(Kind::MissingReference), 2);
    // 第四条写成了 [5]，第五条又是 [5]。
    assert_eq!(report.count(Kind::Numbering), 2);
    assert_eq!(report.count(Kind::Uncited), 2);
    assert_eq!(report.count(Kind::NoYear), 1);
    assert_eq!(report.count(Kind::NoTypeMark), 1);
    assert_eq!(report.count(Kind::Duplicate), 1);
    assert_eq!(report.count(Kind::CitationOrder), 0);
    let line = report
        .issues
        .iter()
        .find(|i| i.kind == Kind::NoYear)
        .unwrap()
        .at
        .line;
    assert_eq!(
        NUMBERED.lines().nth(line - 1).unwrap(),
        "[3] 王五. 神经网络[M]. 北京: 科学出版社."
    );
}

#[test]
fn checks_figures_and_tables() {
    let found = kinds(NUMBERED, None);
    let of = |kind| -> Vec<&str> {
        found
            .iter()
            .filter(|(k, _)| *k == kind)
            .map(|(_, text)| text.as_str())
            .collect()
    };
    assert_eq!(of(Kind::FigureNumbering), ["表 3 结果"]);
    assert_eq!(of(Kind::FigureNotMentioned), ["表 1 数据集", "表 3 结果"]);
    assert_eq!(
        of(Kind::FigureMissing),
        ["如图 1 所示，模型分三层。结果见表 2。"]
    );
}

#[test]
fn numbers_should_follow_first_citation() {
    let text = "先引用[2]，再引用[1]。\n参考文献\n[1] 甲乙. 题名[J]. 期刊, 2020.\n[2] 丙丁. 题名二[J]. 期刊, 2021.\n";
    let report = check(&Manuscript::from_text(text), None);
    assert_eq!(report.count(Kind::CitationOrder), 1);
    assert_eq!(report.issues.len(), 1);
    // 通用资料包不要求这个顺序。
    assert!(
        check(&Manuscript::from_text(text), Some(Pack::General))
            .issues
            .is_empty()
    );
}

#[test]
fn superscript_citations_do_not_flag_every_reference() {
    let text = "正文里的引用是上标，程序看不到。\n参考文献\n[1] 甲乙. 题名[J]. 期刊, 2020.\n[2] 丙丁. 题名二[J]. 期刊, 2021.\n";
    assert!(check(&Manuscript::from_text(text), None).issues.is_empty());
}

const AUTHOR_YEAR: &str = "\
Introduction
Earlier work (Smith & Jones, 2019; Lee et al., 2020a) found an effect, but see
(e.g., van der Berg, 2018). Brown (2021) disagreed, and Garcia et al. (2017) did not
replicate it. In 2022 (n = 30) we ran a study. 张三等（2020）也有类似发现（李四，2019）。

References
Brown, T. (2021). A disagreement. Journal of Things, 3(2), 1–9.
Lee, K., Park, S., & Kim, J. (2020a). Effects. Psychological Science, 31(4),
    400–410. https://doi.org/10.1000/abc
Smith, J., & Jones, K. (2019). Findings. Nature, 567, 100–110.
Taylor, R. (2015). Never cited. Some Press.
van der Berg, H. (2018). Caveats. Science, 1, 2–3.
张三, 王五. (2020). 类似的发现. 心理学报, 52(1), 1–10.
";

#[test]
fn reconciles_author_year_citations() {
    let manuscript = Manuscript::from_text(AUTHOR_YEAR);
    assert_eq!(
        manuscript.references.len(),
        6,
        "{:#?}",
        manuscript.references
    );
    let report = check(&manuscript, None);
    assert_eq!(report.pack, Pack::Apa7);
    assert_eq!(report.style, Style::AuthorYear);
    let found: Vec<_> = report
        .issues
        .iter()
        .map(|i| (i.kind, i.excerpt.as_str()))
        .collect();
    assert_eq!(
        found
            .iter()
            .filter(|(k, _)| *k == Kind::MissingReference)
            .map(|(_, t)| *t)
            .collect::<Vec<_>>(),
        ["Garcia et al. (2017)", "（李四，2019）"],
        "{found:#?}"
    );
    assert_eq!(
        found
            .iter()
            .filter(|(k, _)| *k == Kind::Uncited)
            .map(|(_, t)| *t)
            .collect::<Vec<_>>(),
        ["Taylor, R. (2015). Never cited. Some Press."],
    );
    assert_eq!(report.issues.len(), 3, "{found:#?}");
}

#[test]
fn finds_the_reference_list_in_pages_and_other_languages() {
    let pages = [
        "目录\n参考文献 ........ 12\n1 Introduction\nAs shown before [1].",
        "6. References\n1. Doe J. A title. Journal. 2020.\n2. Roe R. Another title. Journal. 2021.\nAppendix A\nMore text [2].",
    ];
    let manuscript = Manuscript::from_pages(&pages);
    assert_eq!(manuscript.references.len(), 2);
    assert_eq!(manuscript.reference_heading.unwrap().page, Some(2));
    let report = check(&manuscript, None);
    assert_eq!(report.pack, Pack::General);
    assert!(report.issues.is_empty(), "{:#?}", report.issues);

    let japanese = "先行研究［1］がある。\n参考文献\n［1］山田太郎. 論文の題名. 学会誌, 2020, vol. 3, p. 1-10.\n";
    assert!(
        check(&Manuscript::from_text(japanese), None)
            .issues
            .is_empty()
    );

    let none = check(&Manuscript::from_text("没有参考文献表的一段话[1]。"), None);
    assert!(!none.has_reference_list && none.issues.is_empty());
    assert!(none.to_markdown().contains("没有找到"));
}

#[test]
fn reads_label_citations_and_stops_at_an_unheaded_appendix() {
    let header = "Published as a conference paper at SOME VENUE 2020";
    let pages = [
        format!("{header}\nEarlier work [BHT+20, Knu84] did this. See also [Nor09].\n1"),
        format!("{header}\nMore text about the method, nothing cited here.\n2"),
        format!(
            "{header}\nReferences\n\n[BHT+20] Yonatan Bisk and Ari Holtzman. Experience grounds language.\narXiv preprint arXiv:2004.10151, 2020.\n\n[Knu84] Donald Knuth. Literate programming. The Computer Journal, 1984.\n\n3"
        ),
        format!(
            "{header}\n[Old99] Someone Old. Never cited. Some Journal, 1999.\n\nAttention Visualizations\nThe law will never be perfect, but its application should be just.\nMore appendix text that is not a reference at all.\n4"
        ),
    ];
    let manuscript = Manuscript::from_pages(&pages);
    let labels: Vec<_> = manuscript
        .references
        .iter()
        .filter_map(|r| r.label.as_deref())
        .collect();
    assert_eq!(labels, ["BHT+20", "Knu84", "Old99"]);
    assert!(manuscript.references[0].text.ends_with("2020."));
    assert_eq!(
        manuscript.references[2].text,
        "Someone Old. Never cited. Some Journal, 1999."
    );
    let report = check(&manuscript, None);
    assert_eq!(report.style, Style::Label);
    let found: Vec<_> = report
        .issues
        .iter()
        .map(|i| (i.kind, i.detail.as_str()))
        .collect();
    assert_eq!(
        found,
        [(Kind::MissingReference, "[Nor09]"), (Kind::Uncited, "")]
    );
}

#[test]
fn splits_author_year_entries_with_and_without_blank_lines() {
    let text = "As shown (Deng et al., 2013; Roux & Fitzgibbon, 2010) and by Ruppert (1988).\n(NIPS 2017) is a venue, not a citation.\nREFERENCES\nDeng, Li, Li, Jinyu, Huang, Jui-Ting, Yao, Kaisheng, Yu, Dong, Seide, Frank,\nHe, Xiaodong, Williams, Jason, et al. Recent advances. ICASSP 2013, 2013.\n\nRoux, Nicolas L and Fitzgibbon, Andrew W. A fast method. In Proceedings of the 27th\nInternational Conference on Machine Learning (ICML-10), pp. 623–630, 2010.\nRuppert, David. Efficient estimations. Technical report,\nCornell University, 1988.\n";
    let manuscript = Manuscript::from_text(text);
    assert_eq!(
        manuscript.references.len(),
        3,
        "{:#?}",
        manuscript.references
    );
    assert!(check(&manuscript, None).issues.is_empty());
}

#[test]
fn reads_bare_numbers_and_gives_an_unheaded_appendix_back_to_the_text() {
    let text = "Intro cites [1] and a range [0.4, 1.0] that is not a citation.\nSizes such as [256, 480] are not citations either.\nReferences\n1 Abdelrazec A, Shan C H. Modeling the spread of dengue with limited\nresources. Math Biosci, 2016, 271: 136–145\n2 Alto B W, Wiggins K. Transmission risk of two lineages. PLoS Negl Trop Dis, 2017,\n11: e0005724\n3 Asamoah J K K, Jin Z. Optimal control for a dengue model. Results Phys, 2021, 31: 104919\n4 Last A. The final entry of the list. Some Journal, 2020, 1: 1–2.\nA. Further results\nThe appendix relies on [2], on the method of [3] and on [4].\nFig. 7 reveals nothing new.\n";
    let manuscript = Manuscript::from_text(text);
    let numbers: Vec<_> = manuscript.references.iter().map(|r| r.number).collect();
    assert_eq!(numbers, [Some(1), Some(2), Some(3), Some(4)]);
    assert!(
        manuscript.references[1]
            .text
            .ends_with("2017, 11: e0005724")
    );
    let report = check(&manuscript, None);
    assert!(report.issues.is_empty(), "{:#?}", report.issues);
}

#[test]
fn keeps_wrapped_apa_entries_together() {
    let text = "Prior work (Autor, 2015; Bonney et al., 2024; Korea Labor Institute, 2026a) exists.\nReferences\nAutor, D. H. (2015). Why are there still so many jobs? The history and future of workplace automation.\nJournal of Economic Perspectives, 29(3), 3–30. https://doi.org/10.1257/jep.29.3.3\nBonney, K., Breaux, C., Buffington, C., Dinlersoz, E., Foster, L., Goldschlag, N., Haltiwanger, J., Kroff, Z.,\nand Savage, K. (2024). Tracking firm use of AI in real time. Working paper.\nKorea Labor Institute. (2026a). Workplace Panel Survey user guide.\nWeb resource, accessed November 9, 2026. https://example.org/guide\nOnline Supplement\nTable S1 reports estimates for 2019 and 2021.\n";
    let manuscript = Manuscript::from_text(text);
    assert_eq!(
        manuscript.references.len(),
        3,
        "{:#?}",
        manuscript.references
    );
    let report = check(&manuscript, None);
    assert_eq!(report.pack, Pack::Apa7);
    assert!(report.issues.is_empty(), "{:#?}", report.issues);
}

#[test]
fn reads_text_that_came_from_a_word_file() {
    // Word 读出来的文字：标题前有 #，自动编号写成“1.”。
    let text = "# 第一章 绪论\n进展很快[1]，代表是[2]和[3-4]，也有质疑[7]。\n如图 1-1 所示。结果见表 1-2。\n图 1-1 模型结构\n| 方法 | 准确率 |\n表 1-1 实验结果\n# 参考文献\n1. LeCun Y, Hinton G. Deep learning[J]. Nature, 2015, 521: 436-444.\n2. He K, Zhang X. Deep residual learning[C]//CVPR. 2016: 770-778.\n3. Vaswani A. Attention is all you need[C]//NeurIPS. 2017.\n4. 周志华. 机器学习[M]. 北京: 清华大学出版社.\n5. 李航. 统计学习方法. 北京: 清华大学出版社, 2012.\n6. LeCun Y, Hinton G. Deep learning[J]. Nature, 2015, 521: 436-444.\n# 致谢\n感谢导师[9]。\n";
    let report = check(&Manuscript::from_text(text), None);
    assert_eq!((report.references, report.pack), (6, Pack::Gb7714));
    let count = |kind| report.count(kind);
    assert_eq!(count(Kind::MissingReference), 2);
    assert_eq!(count(Kind::Uncited), 2);
    assert_eq!(count(Kind::NoYear), 1);
    assert_eq!(count(Kind::NoTypeMark), 1);
    assert_eq!(count(Kind::Duplicate), 1);
    assert_eq!(count(Kind::FigureMissing), 1);
    assert_eq!(count(Kind::FigureNotMentioned), 1);
    assert_eq!(report.issues.len(), 9, "{:#?}", report.issues);
}

#[test]
fn a_single_reference_counts_and_an_unreadable_list_is_explained() {
    let text = "正文提到两篇[1][2]。\n参考文献\n[1] 张三 夜空笔记 2020\n";
    let report = check(&Manuscript::from_text(text), None);
    assert_eq!((report.references, report.citations), (1, 2));
    assert!(!report.issues.is_empty(), "[2] 没有对应的条目");

    let report = check(&Manuscript::from_text("正文。\n参考文献\n见附件\n"), None);
    assert_eq!(report.references, 0);
    let text = report.to_markdown();
    assert!(text.contains("没认出下面的条目") || text.contains("no entries were recognised"));
}

/// “第 4 行”在 Word 里看不到，所以把整句话写出来。
#[test]
fn shows_the_sentence_around_a_citation() {
    let text = "一、引言\n前人做过调查[1]。另有研究得出相反的结论[5]，但样本很小。本文重新检验[2]。\n参考文献\n[1] 王一. 甲[J]. 乙, 2020, 1(1): 1-2.\n[2] 李二. 丙[J]. 丁, 2021, 1(1): 3-4.\n";
    let report = check(&Manuscript::from_text(text), None);
    let missing = report.issues.iter();
    let missing = missing.filter(|issue| issue.kind == Kind::MissingReference);
    let around: Vec<_> = missing.map(|issue| issue.around.as_str()).collect();
    assert_eq!(around, ["另有研究得出相反的结论[5]，但样本很小。"]);
    assert!(report.to_markdown().contains("- “另有研究"));
}
