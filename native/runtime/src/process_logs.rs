//! Bounded, UTF-8-safe process output retention shared by desktop and MCP.
use std::collections::VecDeque;

pub(crate) const MAX_ACTIVE: usize = 24;
pub(crate) const MAX_TERMINAL: usize = 32;
const MAX_LINE: usize = 2048;
const MAX_LINES: usize = 500;
const MAX_BYTES: usize = 256 * 1024;

#[derive(Default)]
pub(crate) struct LineBuffer {
    prefix: Vec<u8>,
}

impl LineBuffer {
    pub(crate) fn push(&mut self, bytes: &[u8], mut emit: impl FnMut(String)) {
        for &byte in bytes {
            if byte == b'\n' {
                emit(self.take());
            } else if self.prefix.len() < MAX_LINE {
                self.prefix.push(byte);
            }
        }
    }

    pub(crate) fn finish(&mut self) -> Option<String> {
        if self.prefix.is_empty() {
            None
        } else {
            Some(self.take())
        }
    }

    fn take(&mut self) -> String {
        if self.prefix.last() == Some(&b'\r') {
            self.prefix.pop();
        }
        let mut line = String::from_utf8_lossy(&self.prefix).into_owned();
        self.prefix.clear();
        if line.len() > MAX_LINE {
            let mut end = MAX_LINE;
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            line.truncate(end);
        }
        line
    }
}

#[derive(Default)]
pub(crate) struct LogRing {
    lines: VecDeque<String>,
    bytes: usize,
}

impl LogRing {
    pub(crate) fn push(&mut self, line: String) {
        self.bytes += line.len();
        self.lines.push_back(line);
        while self.lines.len() > MAX_LINES || self.bytes > MAX_BYTES {
            if let Some(removed) = self.lines.pop_front() {
                self.bytes -= removed.len();
            }
        }
    }
    pub(crate) fn lines(&self) -> &VecDeque<String> {
        &self.lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_unterminated_utf8_output_and_keeps_following_lines() {
        let mut buffer = LineBuffer::default();
        let mut captured = Vec::new();
        let text = "ก".repeat(4096);
        for chunk in text.as_bytes().chunks(7) {
            buffer.push(chunk, |line| captured.push(line));
            assert!(buffer.prefix.len() <= MAX_LINE);
        }
        buffer.push(b"\r\nnext\n\xfftail", |line| captured.push(line));
        captured.extend(buffer.finish());
        assert_eq!(captured.len(), 3);
        assert!(captured[0].len() <= MAX_LINE);
        assert!(captured[0].starts_with('ก'));
        assert_eq!(captured[1], "next");
        assert_eq!(captured[2], "�tail");
        let mut ring = LogRing::default();
        for _ in 0..1000 {
            ring.push("x".repeat(MAX_LINE));
        }
        assert!(ring.bytes <= MAX_BYTES);
        assert!(ring.lines().len() <= MAX_LINES);
        ring.push("last".to_owned());
        assert_eq!(ring.lines().back().map(String::as_str), Some("last"));
    }
}
