//! A small incremental parser for `text/event-stream` (server-sent events).
//!
//! Bytes arrive in arbitrary chunks; lines and events may be split anywhere,
//! including inside a multi-byte UTF-8 character. The parser buffers raw bytes
//! until a full line is available, so splits never corrupt text.
//!
//! Supported: `event`, `data` (multi-line, joined with `\n`), `id`, comments
//! (lines starting with `:`), and `\n` or `\r\n` line endings. The `retry` field
//! is ignored. A lone `\r` as a line ending is not supported; no provider we talk
//! to uses it.

/// One dispatched event.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SseEvent {
    /// The `event:` field, if any.
    pub event: Option<String>,
    /// The `data:` lines, joined with `\n`.
    pub data: String,
    /// The `id:` field, if any.
    pub id: Option<String>,
}

/// Incremental SSE parser. Feed it chunks with [`SseParser::push`].
#[derive(Debug, Default)]
pub struct SseParser {
    buf: Vec<u8>,
    event: Option<String>,
    data: Vec<String>,
    id: Option<String>,
    started: bool,
}

impl SseParser {
    /// A fresh parser.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a chunk and return every event it completes, in order.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        let mut start = 0;
        while let Some(pos) = self.buf[start..].iter().position(|&b| b == b'\n') {
            let end = start + pos;
            let mut line = &self.buf[start..end];
            if line.last() == Some(&b'\r') {
                line = &line[..line.len() - 1];
            }
            let line = String::from_utf8_lossy(line).into_owned();
            start = end + 1;
            if let Some(ev) = self.line(&line) {
                out.push(ev);
            }
        }
        self.buf.drain(..start);
        out
    }

    /// Bytes buffered without a line ending yet. Callers can cap this to guard
    /// against a server that never sends a newline.
    pub fn pending_len(&self) -> usize {
        self.buf.len()
    }

    /// Flush at end of stream: a final line without a newline, and an event that
    /// was not followed by a blank line.
    pub fn finish(&mut self) -> Option<SseEvent> {
        let mut out = None;
        if !self.buf.is_empty() {
            let rest = std::mem::take(&mut self.buf);
            let mut line = rest.as_slice();
            if line.last() == Some(&b'\r') {
                line = &line[..line.len() - 1];
            }
            let line = String::from_utf8_lossy(line).into_owned();
            out = self.line(&line);
        }
        out.or_else(|| self.dispatch())
    }

    fn line(&mut self, line: &str) -> Option<SseEvent> {
        let line = if !self.started {
            self.started = true;
            line.strip_prefix('\u{feff}').unwrap_or(line)
        } else {
            line
        };
        if line.is_empty() {
            return self.dispatch();
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "event" => self.event = Some(value.to_string()),
            "data" => self.data.push(value.to_string()),
            "id" => self.id = Some(value.to_string()),
            _ => {}
        }
        None
    }

    fn dispatch(&mut self) -> Option<SseEvent> {
        if self.data.is_empty() && self.event.is_none() {
            return None;
        }
        let ev = SseEvent {
            event: self.event.take(),
            data: std::mem::take(&mut self.data).join("\n"),
            id: self.id.take(),
        };
        Some(ev)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STREAM: &str = "event: message_start\ndata: {\"a\":1}\n\n: comment\nevent: delta\r\ndata: line1\r\ndata: line2\r\n\r\ndata: héllo ✓\n\n";

    fn expected() -> Vec<SseEvent> {
        vec![
            SseEvent { event: Some("message_start".into()), data: "{\"a\":1}".into(), id: None },
            SseEvent { event: Some("delta".into()), data: "line1\nline2".into(), id: None },
            SseEvent { event: None, data: "héllo ✓".into(), id: None },
        ]
    }

    #[test]
    fn whole_stream() {
        let mut p = SseParser::new();
        assert_eq!(p.push(STREAM.as_bytes()), expected());
        assert_eq!(p.finish(), None);
    }

    #[test]
    fn every_split_point() {
        let bytes = STREAM.as_bytes();
        for i in 0..=bytes.len() {
            let mut p = SseParser::new();
            let mut got = p.push(&bytes[..i]);
            got.extend(p.push(&bytes[i..]));
            assert_eq!(got, expected(), "split at {i}");
        }
    }

    #[test]
    fn byte_at_a_time() {
        let mut p = SseParser::new();
        let mut got = Vec::new();
        for b in STREAM.as_bytes() {
            got.extend(p.push(std::slice::from_ref(b)));
        }
        assert_eq!(got, expected());
    }

    #[test]
    fn mid_line_and_mid_event_splits() {
        let mut p = SseParser::new();
        assert!(p.push(b"event: content_block_del").is_empty());
        assert!(p.push(b"ta\ndata: {\"x\":").is_empty());
        assert!(p.push(b"2}\n").is_empty());
        let got = p.push(b"\nevent: ping\n");
        assert_eq!(got, vec![SseEvent { event: Some("content_block_delta".into()), data: "{\"x\":2}".into(), id: None }]);
        assert_eq!(p.pending_len(), 0);
        let got = p.push(b"data: {}\n\n");
        assert_eq!(got[0].event.as_deref(), Some("ping"));
    }

    #[test]
    fn finish_flushes_unterminated_event() {
        let mut p = SseParser::new();
        assert!(p.push(b"data: [DONE]").is_empty());
        assert_eq!(p.finish(), Some(SseEvent { event: None, data: "[DONE]".into(), id: None }));
        assert_eq!(p.finish(), None);
    }

    #[test]
    fn fields_without_space_and_id_and_bom() {
        let mut p = SseParser::new();
        let got = p.push("\u{feff}id:7\nevent:x\ndata:y\ndata\n\n".as_bytes());
        assert_eq!(got, vec![SseEvent { event: Some("x".into()), data: "y\n".into(), id: Some("7".into()) }]);
    }

    #[test]
    fn blank_lines_alone_dispatch_nothing() {
        let mut p = SseParser::new();
        assert!(p.push(b"\n\n\r\n: keepalive\n\n").is_empty());
    }
}
