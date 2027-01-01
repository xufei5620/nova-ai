use std::time::{Duration, Instant};

use nova_core::tr;

use crate::{Document, ReadError, fill};

/// 收集读出的文字，控制总长度和时间。
pub struct Output {
    text: String,
    limit: usize,
    deadline: Instant,
    /// 没读全的说明。
    notices: Vec<String>,
    /// 读到了文件自己的文字，不只是页码这类标记。
    has_content: bool,
}

impl Output {
    pub fn new(limit: usize, time: Duration) -> Self {
        Self {
            text: String::new(),
            limit,
            deadline: Instant::now() + time,
            notices: Vec::new(),
            has_content: false,
        }
    }

    /// 还能不能继续读。返回 `false` 后，调用者用 [`Self::stopped_at`] 说明读到了哪里。
    pub fn has_room(&self) -> bool {
        self.text.len() < self.limit && Instant::now() < self.deadline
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
            let kept = line.chars().filter(|c| !c.is_control() || *c == '\t');
            self.text.extend(kept);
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

    pub fn finish(mut self) -> Result<Document, ReadError> {
        if !self.has_content {
            return Err(ReadError::Empty);
        }
        let notice = (!self.notices.is_empty()).then(|| self.notices.join(tr("；", "; ")));
        if let Some(notice) = &notice {
            let label = tr("没有读全", "Incomplete");
            self.text.insert_str(0, &format!("[{label}: {notice}]\n\n"));
        }
        Ok(Document {
            text: self.text.trim_end().into(),
            notice,
        })
    }
}
