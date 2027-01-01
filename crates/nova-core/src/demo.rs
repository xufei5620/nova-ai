use std::{thread, time::Duration};

use crate::{Backend, EventStream, Message, Role, SessionEvent, event_channel};

/// 技术验证用的假模型：不联网，按固定节奏流式输出一段长 Markdown。
pub struct DemoBackend {
    pub sections: usize,
    pub chars_per_chunk: usize,
    pub interval: Duration,
}

impl Default for DemoBackend {
    fn default() -> Self {
        Self {
            sections: 30,
            chars_per_chunk: 6,
            interval: Duration::from_millis(8),
        }
    }
}

impl Backend for DemoBackend {
    fn start(&self, history: &[Message]) -> EventStream {
        let question = history
            .iter()
            .rev()
            .find(|m| m.role == Role::User)
            .map(|m| m.text.clone())
            .unwrap_or_default();
        let reply: Vec<char> = demo_reply(&question, self.sections).chars().collect();
        let (size, interval) = (self.chars_per_chunk.max(1), self.interval);
        let (tx, rx) = event_channel();
        thread::spawn(move || {
            for chunk in reply.chunks(size) {
                if tx
                    .unbounded_send(SessionEvent::TextDelta(chunk.iter().collect()))
                    .is_err()
                {
                    return;
                }
                thread::sleep(interval);
            }
            let _ = tx.unbounded_send(SessionEvent::Completed);
        });
        rx
    }
}

fn demo_reply(question: &str, sections: usize) -> String {
    let mut out = format!("收到：{question}\n\n这是**本地演示回复**，没有连接任何模型。\n");
    for i in 1..=sections {
        out.push_str(&format!(
            "\n## 第 {i} 节\n\n中英文混排 mixed text，含 `inline code` 和[链接](https://example.com)。\n\n\
             - 列表项一\n- 列表项二\n\n| 名称 | 数值 |\n| --- | --- |\n| 样例 | {i} |\n\n\
             ```rust\nfn section_{i}() -> usize {{\n    // 注释\n    {i} * 2\n}}\n```\n"
        ));
    }
    out
}

/// 生成 `count` 条历史消息，用来验证长列表滚动。
pub fn demo_history(count: usize) -> Vec<Message> {
    (0..count)
        .map(|i| match i % 2 {
            0 => Message::user(format!("第 {} 个问题", i / 2 + 1)),
            _ => Message::assistant(format!(
                "第 {} 个回答，含**加粗**和代码：\n\n```rust\nlet n = {i};\n```",
                i / 2 + 1
            )),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;

    #[test]
    fn streams_whole_reply_then_completes() {
        let backend = DemoBackend {
            sections: 2,
            chars_per_chunk: 7,
            interval: Duration::ZERO,
        };
        let events: Vec<_> =
            futures_executor::block_on(backend.start(&[Message::user("测试")]).collect());
        let (last, deltas) = events.split_last().unwrap();
        assert_eq!(last, &SessionEvent::Completed);
        let text: String = deltas
            .iter()
            .map(|e| match e {
                SessionEvent::TextDelta(t) => t.as_str(),
                other => panic!("意外事件 {other:?}"),
            })
            .collect();
        assert_eq!(text, demo_reply("测试", 2));
    }
}
