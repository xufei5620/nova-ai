/// 按行解析 SSE，只取出 `data:` 的内容。网络分片可以落在任意字节上，
/// 包括一个汉字的中间，所以先按字节缓存，凑满一行再解码。
#[derive(Default)]
pub struct SseDecoder {
    buffer: Vec<u8>,
    /// 开头这么多字节里没有换行。图片的一行有几十 MB，不能每来一段就重新找一遍。
    searched: usize,
    data: Vec<String>,
}

impl SseDecoder {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        self.buffer.extend_from_slice(bytes);
        let mut events = Vec::new();
        let mut start = 0;
        let mut from = self.searched;
        while let Some(found) = self.buffer[from..].iter().position(|b| *b == b'\n') {
            let len = from + found - start;
            let line = self.buffer[start..start + len].strip_suffix(b"\r");
            let line = line.unwrap_or(&self.buffer[start..start + len]);
            if line.is_empty() {
                if !self.data.is_empty() {
                    events.push(std::mem::take(&mut self.data).join("\n"));
                }
            } else if let Some(value) = line.strip_prefix(b"data:") {
                let value = value.strip_prefix(b" ").unwrap_or(value);
                self.data.push(String::from_utf8_lossy(value).into_owned());
            }
            start += len + 1;
            from = start;
        }
        self.buffer.drain(..start);
        self.searched = self.buffer.len();
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn survives_any_split() {
        let input =
            ": keep-alive\r\n\r\ndata: 你好\r\n\r\nevent: x\ndata: a\ndata:b\n\n".as_bytes();
        for size in 1..=input.len() {
            let mut decoder = SseDecoder::default();
            let events: Vec<_> = input.chunks(size).flat_map(|c| decoder.push(c)).collect();
            assert_eq!(events, ["你好", "a\nb"], "分片大小 {size}");
        }
    }
}
