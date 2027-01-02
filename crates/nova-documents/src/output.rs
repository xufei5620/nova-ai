use std::sync::Arc;

use nova_core::{Document, DocumentKind, PageImage, tr};

use crate::{Control, ReadError, fill};

/// 一行最多这么多字节。更长的段落拆开，查找时才能只取一部分。
const MAX_LINE: usize = 3000;

/// 收集读出的文字，控制总长度。
pub struct Output {
    text: String,
    limit: usize,
    pub control: Arc<Control>,
    /// 页数、幻灯片数或行数。
    pub count: u32,
    pub recognized: u32,
    pub images: Vec<PageImage>,
    /// 没读全的说明。
    notices: Vec<String>,
    /// 读到了文件自己的文字，不只是页码这类标记。
    has_content: bool,
}

impl Output {
    pub fn new(limit: usize, control: Arc<Control>) -> Self {
        Self {
            text: String::new(),
            limit,
            control,
            count: 0,
            recognized: 0,
            images: Vec::new(),
            notices: Vec::new(),
            has_content: false,
        }
    }

    /// 还能不能继续读。返回 `false` 后，调用者用 [`Self::stopped_at`] 说明读到了哪里。
    pub fn has_room(&self) -> bool {
        self.control.beat();
        self.text.len() < self.limit && !self.control.is_cancelled()
    }

    /// 页码、工作表名这类标记，单独一行，前面空一行。
    pub fn heading(&mut self, heading: &str) {
        if !self.text.is_empty() {
            self.text.push('\n');
        }
        self.text.push_str(heading);
        self.text.push('\n');
    }

    /// 文件里的一段文字。太长时截断，空的忽略。
    pub fn line(&mut self, line: &str) {
        let line = line.trim_end().trim_start_matches(['\n', '\r']);
        if line.trim_start().is_empty() {
            return;
        }
        self.has_content = true;
        let room = self.limit.saturating_sub(self.text.len());
        let end = line.floor_char_boundary(room);
        // PDF 里常有大片空白，连着的空行只留一行。
        let mut blank = false;
        for line in line[..end].lines() {
            let line = line.trim_end();
            if line.is_empty() && std::mem::replace(&mut blank, true) {
                continue;
            }
            blank = line.is_empty();
            let mut length = 0;
            for c in line.chars().filter(|c| !c.is_control() || *c == '\t') {
                // 表格的一行不能拆，它的列靠制表符分开。
                if length > MAX_LINE && !line.contains('\t') {
                    self.text.push('\n');
                    length = 0;
                }
                length += c.len_utf8();
                self.text.push(c);
            }
            self.text.push('\n');
        }
    }

    pub fn stopped_at(&mut self, place: &str) {
        let notice = tr(
            "文件太长，只读到{}",
            "The file is too long. Only read up to {}",
        );
        self.notices.push(fill(notice, &[&place]));
    }

    pub fn notice(&mut self, notice: String) {
        self.notices.push(notice);
    }

    pub fn finish(self, kind: DocumentKind) -> Result<Document, ReadError> {
        if !self.has_content && self.images.is_empty() {
            return Err(ReadError::Empty);
        }
        Ok(Document {
            kind,
            text: self.text.trim_end().into(),
            count: self.count,
            recognized: self.recognized,
            images: self.images,
            notice: (!self.notices.is_empty()).then(|| self.notices.join(tr("；", "; "))),
        })
    }
}
