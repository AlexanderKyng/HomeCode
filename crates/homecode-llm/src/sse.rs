//! Minimal Server-Sent Events parser for streaming provider responses.
//!
//! Replaces `eventsource-stream` 0.2.x, whose BOM handling could panic on a
//! valid stream starting with U+FEFF (RUSTSEC-2026-0733).

use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures::Stream;
use futures::StreamExt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub data: String,
}

type BoxedByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, String>> + Send>>;

pub struct SseStream {
    stream: BoxedByteStream,
    parser: SseParser,
    pending: VecDeque<Result<SseEvent, String>>,
    finished: bool,
}

pub fn events<S, E>(stream: S) -> SseStream
where
    S: Stream<Item = Result<Bytes, E>> + Send + 'static,
    E: std::fmt::Display + Send + 'static,
{
    SseStream {
        stream: Box::pin(stream.map(|item| item.map_err(|error| error.to_string()))),
        parser: SseParser::default(),
        pending: VecDeque::new(),
        finished: false,
    }
}

impl Stream for SseStream {
    type Item = Result<SseEvent, String>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if let Some(item) = this.pending.pop_front() {
                return Poll::Ready(Some(item));
            }
            if this.finished {
                return Poll::Ready(None);
            }
            match this.stream.as_mut().poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(chunk))) => this.parser.push(&chunk, &mut this.pending),
                Poll::Ready(Some(Err(error))) => {
                    this.finished = true;
                    return Poll::Ready(Some(Err(error)));
                }
                Poll::Ready(None) => {
                    this.parser.finish(&mut this.pending);
                    this.finished = true;
                }
            }
        }
    }
}

struct SseParser {
    buffer: Vec<u8>,
    data: String,
    has_data: bool,
    first_line: bool,
}

impl Default for SseParser {
    fn default() -> Self {
        Self {
            buffer: Vec::new(),
            data: String::new(),
            has_data: false,
            first_line: true,
        }
    }
}

impl SseParser {
    fn push(&mut self, chunk: &Bytes, out: &mut VecDeque<Result<SseEvent, String>>) {
        self.buffer.extend_from_slice(chunk);
        self.drain_lines(false, out);
    }

    fn finish(&mut self, out: &mut VecDeque<Result<SseEvent, String>>) {
        self.drain_lines(true, out);
        self.dispatch(out);
    }

    fn drain_lines(&mut self, eof: bool, out: &mut VecDeque<Result<SseEvent, String>>) {
        loop {
            let terminator = self
                .buffer
                .iter()
                .position(|byte| *byte == b'\r' || *byte == b'\n');
            let Some(index) = terminator else {
                if eof && !self.buffer.is_empty() {
                    let line = std::mem::take(&mut self.buffer);
                    self.process_line(&line, out);
                }
                return;
            };
            let byte = self.buffer[index];
            if byte == b'\r' && index + 1 == self.buffer.len() && !eof {
                // Wait for a possible LF that completes the CRLF pair.
                return;
            }
            let line = self.buffer[..index].to_vec();
            let mut consume = index + 1;
            if byte == b'\r' && self.buffer.get(consume) == Some(&b'\n') {
                consume += 1;
            }
            self.buffer.drain(..consume);
            self.process_line(&line, out);
        }
    }

    fn process_line(&mut self, raw: &[u8], out: &mut VecDeque<Result<SseEvent, String>>) {
        let Ok(mut line) = String::from_utf8(raw.to_vec()) else {
            out.push_back(Err("SSE stream is not valid UTF-8".to_string()));
            return;
        };
        if self.first_line {
            self.first_line = false;
            if let Some(stripped) = line.strip_prefix('\u{feff}') {
                line = stripped.to_string();
            }
        }
        if line.is_empty() {
            self.dispatch(out);
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line.as_str(), ""),
        };
        if field == "data" {
            if self.has_data {
                self.data.push('\n');
            }
            self.data.push_str(value);
            self.has_data = true;
        }
    }

    fn dispatch(&mut self, out: &mut VecDeque<Result<SseEvent, String>>) {
        if self.has_data {
            out.push_back(Ok(SseEvent {
                data: std::mem::take(&mut self.data),
            }));
            self.has_data = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream;

    fn parse(chunks: Vec<&[u8]>) -> Vec<Result<String, String>> {
        let mut parser = SseParser::default();
        let mut out = VecDeque::new();
        for chunk in chunks {
            parser.push(&Bytes::copy_from_slice(chunk), &mut out);
        }
        parser.finish(&mut out);
        out.into_iter()
            .map(|item| item.map(|event| event.data))
            .collect()
    }

    #[test]
    fn parses_crlf_and_multiline_data() {
        let events = parse(vec![b"data: first\r\n\r\ndata: line 1\ndata: line 2\n\n"]);
        assert_eq!(
            events,
            vec![Ok("first".into()), Ok("line 1\nline 2".into())]
        );
    }

    #[test]
    fn strips_bom_split_across_chunks_without_panicking() {
        let events = parse(vec![&[0xEF], &[0xBB], &[0xBF, b'd'], b"ata: ok\n\n"]);
        assert_eq!(events, vec![Ok("ok".into())]);
    }

    #[test]
    fn handles_final_event_without_trailing_blank_line() {
        let events = parse(vec![b": comment\ndata: tail"]);
        assert_eq!(events, vec![Ok("tail".into())]);
    }

    #[tokio::test]
    async fn stream_interface_emits_events() {
        let chunks: Vec<Result<Bytes, std::io::Error>> = vec![
            Ok(Bytes::from_static(b"data: one\n\n")),
            Ok(Bytes::from_static(b"data: two\n\n")),
        ];
        let collected: Vec<_> = events(stream::iter(chunks)).collect::<Vec<_>>().await;
        let data: Vec<_> = collected
            .into_iter()
            .map(|item| item.expect("event").data)
            .collect();
        assert_eq!(data, vec!["one", "two"]);
    }
}
