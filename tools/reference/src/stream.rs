//! Streaming: server-sent events parsed by hand.
use crate::claude::{Block, ContentBlock, Error, Response, StopDetails, StopReason};
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub event: String,
    pub data: String,
}

/// Split complete SSE frames off the front of `buf`; leave any partial frame in it.
pub fn take_frames(buf: &mut Vec<u8>) -> Result<Vec<Frame>, std::str::Utf8Error> {
    let mut frames = Vec::new();
    while let Some(end) = find_blank_line(buf) {
        let raw: Vec<u8> = buf.drain(..end.0 + end.1).collect();
        let text = std::str::from_utf8(&raw[..end.0])?;
        if let Some(frame) = parse_frame(text) {
            frames.push(frame);
        }
    }
    Ok(frames)
}

/// Position of the first blank line (frame separator) and its length: "\n\n" or "\r\n\r\n".
fn find_blank_line(buf: &[u8]) -> Option<(usize, usize)> {
    let lf = buf.windows(2).position(|w| w == b"\n\n").map(|i| (i, 2));
    let crlf = buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| (i, 4));
    match (lf, crlf) {
        (Some(a), Some(b)) => Some(if a.0 < b.0 { a } else { b }),
        (a, b) => a.or(b),
    }
}

fn parse_frame(text: &str) -> Option<Frame> {
    let mut event = String::from("message");
    let mut data: Vec<&str> = Vec::new();
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("event:") {
            event = v.trim_start().to_string();
        } else if let Some(v) = line.strip_prefix("data:") {
            data.push(v.strip_prefix(' ').unwrap_or(v));
        } // comments (":...") and other fields are ignored
    }
    (!data.is_empty()).then(|| Frame { event, data: data.join("\n") })
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    MessageStart { message: Response },
    ContentBlockStart { index: usize, content_block: ContentBlock },
    ContentBlockDelta { index: usize, delta: Delta },
    ContentBlockStop { index: usize },
    MessageDelta { delta: MessageDelta, usage: DeltaUsage },
    MessageStop,
    Ping,
    Error { error: serde_json::Value },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Delta {
    TextDelta { text: String },
    ThinkingDelta { thinking: String },
    SignatureDelta { signature: String },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
pub struct MessageDelta {
    pub stop_reason: Option<StopReason>,
    #[serde(default)]
    pub stop_details: Option<StopDetails>,
}

#[derive(Debug, Deserialize)]
pub struct DeltaUsage {
    pub output_tokens: u64,
}

pub struct EventStream {
    pub request_id: Option<String>,
    response: reqwest::Response,
    buf: Vec<u8>,
    pending: std::collections::VecDeque<Frame>,
}

impl EventStream {
    pub fn new(response: reqwest::Response) -> Self {
        let request_id = response.headers().get("request-id")
            .and_then(|v| v.to_str().ok()).map(str::to_owned);
        EventStream { request_id, response, buf: Vec::new(), pending: Default::default() }
    }

    pub async fn next(&mut self) -> Option<Result<StreamEvent, Error>> {
        loop {
            if let Some(frame) = self.pending.pop_front() {
                return Some(serde_json::from_str(&frame.data).map_err(Error::Decode));
            }
            match self.response.chunk().await {
                Ok(Some(chunk)) => {
                    self.buf.extend_from_slice(&chunk);
                    match take_frames(&mut self.buf) {
                        Ok(frames) => self.pending.extend(frames),
                        Err(e) => return Some(Err(Error::Stream(e.to_string()))),
                    }
                }
                Ok(None) if self.buf.iter().all(u8::is_ascii_whitespace) => return None,
                Ok(None) => return Some(Err(Error::Stream("connection closed mid-event".into()))),
                Err(e) => return Some(Err(Error::Http(e))),
            }
        }
    }
}

/// Builds the same Response a non-streaming call would have returned.
#[derive(Default)]
pub struct Accumulator {
    message: Option<Response>,
}

impl Accumulator {
    pub fn apply(&mut self, event: &StreamEvent) -> Result<(), Error> {
        match event {
            StreamEvent::MessageStart { message } => self.message = Some(message.clone()),
            StreamEvent::ContentBlockStart { index, content_block } => {
                let m = self.message_mut()?;
                if *index != m.content.len() {
                    return Err(Error::Stream(format!("block {index} started out of order")));
                }
                m.content.push(content_block.clone());
            }
            StreamEvent::ContentBlockDelta { index, delta } => {
                let block = self.message_mut()?.content.get_mut(*index)
                    .ok_or_else(|| Error::Stream(format!("delta for unknown block {index}")))?;
                match (block, delta) {
                    (ContentBlock::Known(Block::Text { text, .. }), Delta::TextDelta { text: t }) => text.push_str(t),
                    (ContentBlock::Known(Block::Thinking { thinking, .. }), Delta::ThinkingDelta { thinking: t }) => thinking.push_str(t),
                    (ContentBlock::Known(Block::Thinking { signature, .. }), Delta::SignatureDelta { signature: s }) => signature.push_str(s),
                    (_, d) => return Err(Error::Stream(format!("can't apply {d:?} to block {index}"))),
                }
            }
            StreamEvent::MessageDelta { delta, usage } => {
                let m = self.message_mut()?;
                m.stop_reason = delta.stop_reason;
                m.stop_details = delta.stop_details.clone();
                m.usage.output_tokens = usage.output_tokens; // cumulative, not an increment
            }
            StreamEvent::Error { error } => return Err(Error::Stream(error.to_string())),
            StreamEvent::ContentBlockStop { .. } | StreamEvent::MessageStop | StreamEvent::Ping | StreamEvent::Unknown => {}
        }
        Ok(())
    }

    fn message_mut(&mut self) -> Result<&mut Response, Error> {
        self.message.as_mut().ok_or_else(|| Error::Stream("event before message_start".into()))
    }

    pub fn finish(self) -> Result<Response, Error> {
        self.message.ok_or_else(|| Error::Stream("stream ended before message_start".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub const RECORDED: &str = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-opus-5-5\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":25,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"EqQB\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: ping\n",
        "data: {\"type\":\"ping\"}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Too Many \"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Requests — slow down.\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":48}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );

    fn assemble(chunks: &[&[u8]]) -> Response {
        let mut buf = Vec::new();
        let mut acc = Accumulator::default();
        for c in chunks {
            buf.extend_from_slice(c);
            for f in take_frames(&mut buf).unwrap() {
                acc.apply(&serde_json::from_str(&f.data).unwrap()).unwrap();
            }
        }
        acc.finish().unwrap()
    }

    #[test]
    fn every_split_point_gives_the_same_message() {
        let bytes = RECORDED.as_bytes();
        let whole = assemble(&[bytes]);
        assert_eq!(whole.content[1].as_text(), Some("Too Many Requests — slow down."));
        assert_eq!(whole.usage.output_tokens, 48);
        assert_eq!(whole.stop_reason, Some(StopReason::EndTurn));
        for cut in 1..bytes.len() {
            let r = assemble(&[&bytes[..cut], &bytes[cut..]]);
            assert_eq!(r.content, whole.content, "split at byte {cut}");
        }
        // three-way splits, every 7th position
        for a in (1..bytes.len()).step_by(7) {
            for b in (a + 1..bytes.len()).step_by(11) {
                let r = assemble(&[&bytes[..a], &bytes[a..b], &bytes[b..]]);
                assert_eq!(r.content, whole.content);
            }
        }
        println!("{} split points checked", bytes.len() - 1);
    }

    #[test]
    fn decoding_each_chunk_separately_corrupts_text() {
        let bytes = RECORDED.as_bytes();
        let dash = bytes.windows(3).position(|w| w == "—".as_bytes()).unwrap();
        let cut = dash + 1; // inside the 3-byte em dash
        let mut text = String::new();
        for c in [&bytes[..cut], &bytes[cut..]] {
            text.push_str(&String::from_utf8_lossy(c)); // the bug: decode per chunk
        }
        let line = text.lines().find(|l| l.contains("Requests")).unwrap();
        println!("{line}");
        assert!(text.contains('\u{FFFD}'));
        let bad = (1..bytes.len()).filter(|&c| std::str::from_utf8(&bytes[..c]).is_err()).count();
        println!("{bad} of {} split points fall inside a multi-byte character", bytes.len() - 1);
    }

    #[test]
    fn crlf_and_multiline_data() {
        let mut buf = b"event: x\r\ndata: a\r\ndata: b\r\n\r\n: comment\n\ndata: c\n\npartial".to_vec();
        let f = take_frames(&mut buf).unwrap();
        assert_eq!(f, vec![Frame { event: "x".into(), data: "a\nb".into() }, Frame { event: "message".into(), data: "c".into() }]);
        assert_eq!(buf, b"partial");
    }
}
