//! Reading server-sent events, line by line.
//!
//! One turn's stream is a sequence of lines, each `data: {json}` and the
//! last `data: [DONE]`. This parser takes the bytes as they arrive, in any
//! split a read gives, and hands out the payloads of the `data:` lines.
//! Comment lines (a proxy's keep-alive) and every other line are left out.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use crate::ProviderError;

/// The most bytes one line of the stream may hold.
pub const LINE_LIMIT_BYTES: usize = 8 * 1024 * 1024;

/// Reads server-sent events out of the bytes of a stream, one feed at a
/// time.
#[derive(Debug, Default)]
pub struct SseParser {
    /// The bytes of the line being read, ended by the next LF.
    line: Vec<u8>,
    /// How many `data:` lines have gone by, with or without a payload.
    data_lines: usize,
}

impl SseParser {
    /// A parser with nothing read yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// How many `data:` lines have gone by so far.
    pub fn data_lines(&self) -> usize {
        self.data_lines
    }

    /// Feeds one read of bytes and returns the payloads the read
    /// completed, with the error that ended the read, when one did. The
    /// payloads completed before the error come back with it: a read that
    /// carries a good line and a bad one keeps the good payload. Bytes
    /// may be split anywhere; the payloads are the same whatever the
    /// split.
    ///
    /// The error is `ProviderError::Decode` when a line goes over
    /// [`LINE_LIMIT_BYTES`], or a payload is not UTF-8.
    pub fn feed(&mut self, bytes: &[u8]) -> (Vec<String>, Option<ProviderError>) {
        let mut payloads = Vec::new();
        for byte in bytes {
            if *byte == b'\n' {
                let line = std::mem::take(&mut self.line);
                if is_data_line(&line) {
                    self.data_lines = self.data_lines.saturating_add(1);
                }
                match payload_of(&line) {
                    Ok(Some(payload)) => payloads.push(payload),
                    Ok(None) => {}
                    Err(error) => return (payloads, Some(error)),
                }
            } else {
                self.line.push(*byte);
                if self.line.len() > LINE_LIMIT_BYTES {
                    self.line.clear();
                    return (
                        payloads,
                        Some(ProviderError::Decode(format!(
                            "a line of the stream is over the limit of {LINE_LIMIT_BYTES} bytes"
                        ))),
                    );
                }
            }
        }
        (payloads, None)
    }

    /// The stream ended. The last line, if it never got its newline, still
    /// comes out, so a stream that ends mid-line is seen for what it sent.
    ///
    /// # Errors
    /// The same as [`SseParser::feed`].
    pub fn finish(&mut self) -> Result<Vec<String>, ProviderError> {
        let line = std::mem::take(&mut self.line);
        if is_data_line(&line) {
            self.data_lines = self.data_lines.saturating_add(1);
        }
        match payload_of(&line)? {
            Some(payload) => Ok(vec![payload]),
            None => Ok(Vec::new()),
        }
    }
}

/// Whether the line is a `data:` line, with or without a payload after it.
fn is_data_line(line: &[u8]) -> bool {
    let line = match line {
        // One CR right before the LF is part of the line end.
        [body @ .., b'\r'] => body,
        _ => line,
    };
    line.starts_with(b"data:")
}

/// The payload of one complete line, or none when the line carries none:
/// a comment, another field, or a `data:` line with nothing after it.
///
/// # Errors
/// `ProviderError::Decode` when the payload is not UTF-8.
fn payload_of(line: &[u8]) -> Result<Option<String>, ProviderError> {
    let line = match line {
        // One CR right before the LF is part of the line end.
        [body @ .., b'\r'] => body,
        _ => line,
    };
    if line.first() == Some(&b':') {
        return Ok(None);
    }
    let Some(payload) = line.strip_prefix(b"data:") else {
        return Ok(None);
    };
    let payload = payload.strip_prefix(b" ").unwrap_or(payload);
    if payload.is_empty() {
        return Ok(None);
    }
    let payload = std::str::from_utf8(payload).map_err(|_| {
        ProviderError::Decode("the stream held a payload that is not UTF-8".to_owned())
    })?;
    Ok(Some(payload.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_fed_in_pieces_gives_the_same_payloads_as_fed_at_once() {
        let stream = "data: one\n: proxy keep-alive\ndata: two\r\ndata:three\n\ndata: [DONE]\n";
        let at_once = feed_all(stream, &[]);
        let in_pieces = feed_all(stream, &[1, 7, 1_000]);
        assert_eq!(
            at_once,
            vec![
                "one".to_owned(),
                "two".to_owned(),
                "three".to_owned(),
                "[DONE]".to_owned(),
            ]
        );
        assert_eq!(in_pieces, at_once, "any split reads the same");
    }

    #[test]
    fn a_trailing_line_without_a_newline_comes_out_of_the_end() {
        let mut parser = SseParser::new();
        let (payloads, error) = parser.feed(b"data: last");
        assert!(error.is_none(), "the feed holds: {error:?}");
        assert_eq!(payloads, Vec::<String>::new());
        assert_eq!(
            parser.finish().expect("the end holds"),
            vec!["last".to_owned()]
        );
    }

    #[test]
    fn an_empty_data_line_carries_no_payload() {
        assert_eq!(feed_all("data:\ndata: \n\n", &[]), Vec::<String>::new());
    }

    /// A line of exactly 8 MiB is inside the limit; one byte over is
    /// `Decode`. The newline is not part of the line.
    #[test]
    fn a_line_over_the_limit_is_decode() {
        let payload = "x".repeat(LINE_LIMIT_BYTES - "data: ".len());
        let inside = format!("data: {payload}\n");
        assert_eq!(inside.len(), LINE_LIMIT_BYTES + 1);
        let mut parser = SseParser::new();
        let (fed, error) = parser.feed(inside.as_bytes());
        assert!(error.is_none(), "the limit holds: {error:?}");
        assert_eq!(fed, vec![payload]);

        let payload = "x".repeat(LINE_LIMIT_BYTES - "data: ".len());
        let over = format!("data: {payload}y\n");
        assert_eq!(over.len(), LINE_LIMIT_BYTES + 2);
        let mut parser = SseParser::new();
        let (payloads, error) = parser.feed(over.as_bytes());
        assert!(payloads.is_empty(), "nothing came before the limit");
        let error = error.expect("one byte over the limit is an error");
        assert!(
            matches!(error, ProviderError::Decode(_)),
            "read as {error:?}"
        );
    }

    /// The number written out, not the crate's constant: a line of
    /// exactly 8 * 1024 * 1024 bytes is read; one byte more is `Decode`.
    #[test]
    fn a_line_of_exactly_eight_mib_is_read_and_one_byte_more_is_decode() {
        let limit = 8 * 1024 * 1024;
        let payload = "x".repeat(limit - "data: ".len());
        let inside = format!("data: {payload}\n");
        assert_eq!(
            inside.len(),
            limit + 1,
            "the newline is not part of the line"
        );
        let mut parser = SseParser::new();
        let (fed, error) = parser.feed(inside.as_bytes());
        assert!(
            error.is_none(),
            "the line inside the limit holds: {error:?}"
        );
        assert_eq!(fed, vec![payload.clone()]);

        let over = format!("data: {payload}y\n");
        let mut parser = SseParser::new();
        let (payloads, error) = parser.feed(over.as_bytes());
        assert!(payloads.is_empty(), "nothing came before the limit");
        let error = error.expect("one byte more is an error");
        assert!(
            matches!(error, ProviderError::Decode(_)),
            "read as {error:?}"
        );
    }

    #[test]
    fn bytes_that_are_not_utf8_are_decode() {
        let mut parser = SseParser::new();
        let (payloads, error) = parser.feed(b"data: \xff\xfe\n");
        assert!(payloads.is_empty(), "nothing came before the bad payload");
        let error = error.expect("invalid utf-8 in a payload is an error");
        assert!(
            matches!(error, ProviderError::Decode(_)),
            "read as {error:?}"
        );
    }

    /// A read that ends in an error still returns the payloads completed
    /// before it: a good line and a bad one in the same read keep the
    /// good payload.
    #[test]
    fn a_feed_that_ends_in_an_error_keeps_the_payloads_before_it() {
        let mut parser = SseParser::new();
        let (payloads, error) = parser.feed(b"data: one\ndata: \xff\xfe\n");
        assert_eq!(payloads, vec!["one".to_owned()]);
        assert!(
            matches!(error, Some(ProviderError::Decode(_))),
            "the error came with the payloads: {error:?}"
        );
    }

    /// Feeds the whole stream through one parser, in reads of the given
    /// sizes cycling, and collects every payload of the feeds and the end.
    /// No sizes: one read.
    fn feed_all(stream: &str, read_sizes: &[usize]) -> Vec<String> {
        let bytes = stream.as_bytes();
        let mut parser = SseParser::new();
        let mut payloads = Vec::new();
        let mut feed = |slice: &[u8]| {
            let (fed, error) = parser.feed(slice);
            assert!(error.is_none(), "the stream holds: {error:?}");
            payloads.extend(fed);
        };
        if read_sizes.is_empty() {
            feed(bytes);
        } else {
            let mut at = 0;
            let mut sizes = read_sizes.iter().cycle();
            while at < bytes.len() {
                let size = sizes.next().unwrap_or(&usize::MAX);
                let end = at.saturating_add(*size).min(bytes.len());
                let Some(chunk) = bytes.get(at..end) else {
                    panic!("the read stays inside the stream");
                };
                feed(chunk);
                at = end;
            }
        }
        payloads.extend(parser.finish().expect("the end holds"));
        payloads
    }
}
