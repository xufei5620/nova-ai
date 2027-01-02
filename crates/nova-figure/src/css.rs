//! 把 `<style>` 里的规则写到各个元素上。之后改颜色只需要改元素自己的属性，
//! 样式表里的外部链接也不会留下来。

use roxmltree::Node;
use simplecss::{AttributeOperator, DeclarationTokenizer, Element, PseudoClass, StyleSheet};

#[derive(Clone, Copy)]
struct Selected<'a, 'input>(Node<'a, 'input>);

impl Element for Selected<'_, '_> {
    fn parent_element(&self) -> Option<Self> {
        self.0.parent_element().map(Self)
    }

    fn prev_sibling_element(&self) -> Option<Self> {
        self.0.prev_sibling_element().map(Self)
    }

    fn has_local_name(&self, name: &str) -> bool {
        self.0.tag_name().name() == name
    }

    fn attribute_matches(&self, name: &str, operator: AttributeOperator<'_>) -> bool {
        self.0
            .attribute(name)
            .is_some_and(|value| operator.matches(value))
    }

    fn pseudo_class_matches(&self, class: PseudoClass<'_>) -> bool {
        matches!(class, PseudoClass::FirstChild) && self.prev_sibling_element().is_none()
    }
}

/// 收集文档里所有的样式表。
pub fn style_sheet<'a>(document: &'a roxmltree::Document) -> StyleSheet<'a> {
    let mut sheet = StyleSheet::new();
    for node in document.descendants() {
        if node.tag_name().name() == "style"
            && let Some(text) = node.text()
        {
            sheet.parse_more(text);
        }
    }
    sheet
}

/// 一个元素最后生效的样式，后面的覆盖前面的。
pub fn declarations(sheet: &StyleSheet, node: Node) -> Vec<(String, String)> {
    let mut found = Vec::new();
    // `rules` 已经按优先级从低到高排好。
    for rule in &sheet.rules {
        if rule.selector.matches(&Selected(node)) {
            found.extend(rule.declarations.iter().copied());
        }
    }
    if let Some(style) = node.attribute("style") {
        found.extend(DeclarationTokenizer::from(style));
    }
    // 排序是稳定的，只把 !important 挪到后面。
    found.sort_by_key(|declaration| declaration.important);
    let mut out = Vec::new();
    for declaration in found {
        expand(declaration.name, declaration.value, &mut out);
    }
    out
}

/// 简写只能用在样式里，写成属性时要拆开。
fn expand(name: &str, value: &str, out: &mut Vec<(String, String)>) {
    let mut push = |name: &str, value: &str| out.push((name.into(), value.into()));
    match name {
        "marker" => {
            for name in ["marker-start", "marker-mid", "marker-end"] {
                push(name, value);
            }
        }
        "font" => {
            let Ok(font) = svgtypes::FontShorthand::from_str(value) else {
                return;
            };
            push("font-size", font.font_size);
            push("font-family", font.font_family);
            if let Some(style) = font.font_style {
                push("font-style", style);
            }
            if let Some(weight) = font.font_weight {
                push("font-weight", weight);
            }
        }
        _ => push(name, value),
    }
}
