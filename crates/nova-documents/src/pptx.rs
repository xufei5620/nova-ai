use nova_core::tr;

use crate::{
    ReadError, fill,
    output::Output,
    package::{Package, attr, child, parse},
    walk::Walker,
};

pub fn read(mut package: Package, main: &str, out: &mut Output) -> Result<(), ReadError> {
    let text = package.read(main).ok_or(ReadError::Unreadable)?;
    let xml = parse(&text).ok_or(ReadError::Unreadable)?;
    let links = package.links(main);
    // 文件名的编号不是播放顺序，顺序以这里为准。
    let slides: Vec<_> = child(xml.root_element(), "sldIdLst")
        .into_iter()
        .flat_map(|list| list.children())
        .filter_map(|slide| {
            // 幻灯片自己也有一个不带命名空间的 id。
            let mut ids = slide.attributes().filter(|a| a.name() == "id");
            let link = links.get(ids.find(|id| id.namespace().is_some())?.value())?;
            Some(link.path.clone())
        })
        .collect();
    let count = slides.len();
    out.count = count as u32;
    for (index, path) in slides.iter().enumerate() {
        let mut stopped = !out.has_room();
        if !stopped {
            stopped = !slide(&mut package, path, index + 1, out);
        }
        if stopped {
            let place = tr("第 {} 张幻灯片（共 {} 张）", "slide {} of {}");
            out.stopped_at(&fill(place, &[&index.max(1), &count]));
            break;
        }
    }
    Ok(())
}

/// 返回 `false` 表示没读完。
fn slide(package: &mut Package, path: &str, number: usize, out: &mut Output) -> bool {
    let links = package.links(path);
    let notes = links.values().find(|link| link.kind == "notesSlide");
    let notes = notes.map(|link| link.path.clone());
    let text = package.read(path);
    let xml = text.as_deref().and_then(parse);
    let mut heading = fill(tr("[第 {} 张幻灯片]", "[Slide {}]"), &[&number]);
    let hidden = xml.as_ref().map(|xml| attr(xml.root_element(), "show"));
    if matches!(hidden.flatten(), Some("0" | "false")) {
        heading.push_str(tr("（隐藏）", " (hidden)"));
    }
    out.heading(&heading);
    let Some(xml) = xml else {
        out.line(tr("（这一张读不出来）", "(This slide can't be read)"));
        return true;
    };
    let mut walker = Walker::new(package, links);
    walker.blocks(xml.root_element(), 0, out);
    if walker.stopped {
        return false;
    }

    let text = notes.and_then(|path| package.read(&path));
    let Some(xml) = text.as_deref().and_then(parse) else {
        return true;
    };
    // 备注页上还有缩略图、页码和日期，只要正文。
    let body = xml.descendants().find(|shape| {
        shape.tag_name().name() == "sp"
            && shape
                .descendants()
                .any(|ph| ph.tag_name().name() == "ph" && attr(ph, "type") == Some("body"))
    });
    if let Some(body) = body {
        let text = Walker::new(package, Default::default()).plain(body);
        if !text.trim().is_empty() {
            out.line(&format!("{}: {text}", tr("备注", "Notes")));
        }
    }
    true
}
