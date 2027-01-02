use std::{
    collections::HashMap,
    io::{Cursor, Read as _},
    sync::Arc,
};

use roxmltree::{Node, ParsingOptions};
use zip::ZipArchive;

use crate::{Control, ReadError, control};

/// 单个 XML 解压后的上限，防止很小的文件解压出极大的内容。
const MAX_PART: u64 = 64 * 1024 * 1024;
const MAX_TOTAL: u64 = 512 * 1024 * 1024;

/// 新版 Office 文件：一个装着 XML 的压缩包。
pub struct Package {
    zip: ZipArchive<Cursor<Vec<u8>>>,
    control: Arc<Control>,
    /// 图片数量，用来显示进度。
    pictures: u32,
    /// 认过的图片。同一个标志常常每页都有。
    recognized: HashMap<String, String>,
}

/// 一个 XML 引用的其他文件，编号对应完整路径。
pub type Links = HashMap<String, Link>;

pub struct Link {
    pub kind: String,
    pub path: String,
}

impl Package {
    pub fn open(bytes: Vec<u8>, control: Arc<Control>) -> Result<Self, ReadError> {
        let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(|_| ReadError::Unreadable)?;
        let sizes = (0..zip.len()).filter_map(|index| Some(zip.by_index_raw(index).ok()?.size()));
        if sizes.fold(0, u64::saturating_add) > MAX_TOTAL {
            return Err(ReadError::TooLarge);
        }
        let pictures = zip.file_names().filter(|name| is_picture(name)).count() as u32;
        Ok(Self {
            zip,
            control,
            pictures,
            recognized: HashMap::new(),
        })
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.zip.into_inner().into_inner()
    }

    fn bytes(&mut self, path: &str) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        let file = self.zip.by_name(path).ok()?;
        file.take(MAX_PART + 1).read_to_end(&mut bytes).ok()?;
        (bytes.len() as u64 <= MAX_PART).then_some(bytes)
    }

    pub fn read(&mut self, path: &str) -> Option<String> {
        let bytes = self.bytes(path)?;
        // 这里的 XML 是 UTF-8；个别程序会加 BOM。
        let text = String::from_utf8(bytes).ok()?;
        Some(
            text.strip_prefix('\u{feff}')
                .map_or(text.clone(), Into::into),
        )
    }

    /// 认出一张图片里的文字。图标、没有字的和认不了的格式返回空字符串。
    pub fn recognize(&mut self, path: &str) -> String {
        if let Some(text) = self.recognized.get(path) {
            return text.clone();
        }
        let image = is_picture(path).then(|| self.bytes(path)).flatten();
        let image = image.and_then(|bytes| control::decode(&bytes));
        let text = image.map(|image| self.control.recognize(&image, self.pictures));
        let text = text.unwrap_or_default();
        self.recognized.insert(path.into(), text.clone());
        text
    }

    pub fn links(&mut self, path: &str) -> Links {
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
        let slash = if folder.is_empty() { "" } else { "/" };
        let Some(text) = self.read(&format!("{folder}{slash}_rels/{name}.rels")) else {
            return Links::new();
        };
        let Some(xml) = parse(&text) else {
            return Links::new();
        };
        xml.root_element()
            .children()
            .filter(|node| attr(*node, "TargetMode") != Some("External"))
            .filter_map(|node| {
                let kind = attr(node, "Type")?.rsplit('/').next()?.into();
                let path = resolve(folder, attr(node, "Target")?);
                Some((attr(node, "Id")?.into(), Link { kind, path }))
            })
            .collect()
    }

    pub fn main_part(&mut self) -> Option<String> {
        let links = self.links("");
        let main = links
            .into_values()
            .find(|link| link.kind == "officeDocument")?;
        Some(main.path)
    }
}

fn is_picture(path: &str) -> bool {
    let path = path.to_lowercase();
    path.contains("/media/")
        && [".png", ".jpg", ".jpeg"]
            .iter()
            .any(|end| path.ends_with(end))
}

fn resolve(folder: &str, target: &str) -> String {
    let (base, target) = match target.strip_prefix('/') {
        Some(target) => ("", target),
        None => (folder, target),
    };
    let mut path: Vec<_> = base.split('/').filter(|part| !part.is_empty()).collect();
    for part in target.split('/') {
        match part {
            ".." => drop(path.pop()),
            "" | "." => {}
            part => path.push(part),
        }
    }
    path.join("/")
}

pub fn parse(text: &str) -> Option<roxmltree::Document<'_>> {
    let options = ParsingOptions {
        allow_dtd: false,
        ..Default::default()
    };
    roxmltree::Document::parse_with_options(text, options).ok()
}

/// 新旧标准的命名空间不同，所以只比较名字。
pub fn attr<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    let mut attributes = node.attributes();
    attributes.find(|a| a.name() == name).map(|a| a.value())
}

pub fn child<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    node.children().find(|node| node.tag_name().name() == name)
}

/// 沿着 `path` 往下找，取最后一个元素的 `val`。
pub fn value<'a>(node: Node<'a, '_>, path: &[&str]) -> Option<&'a str> {
    let node = path.iter().try_fold(node, |node, name| child(node, name))?;
    attr(node, "val")
}

#[cfg(test)]
mod tests {
    use super::resolve;

    #[test]
    fn resolves_targets() {
        for (folder, target, path) in [
            ("ppt/slides", "../media/a.png", "ppt/media/a.png"),
            ("word", "/word/styles.xml", "word/styles.xml"),
            ("", "word/document.xml", "word/document.xml"),
        ] {
            assert_eq!(resolve(folder, target), path);
        }
    }
}
