//! One turn: the request, the stream, retries, timeouts.
//!
//! `ureq` blocks while it waits, so the request is made on tokio's
//! blocking pool and the turn reads the answer's stream in bounded reads
//! on the same pool, one `next` call at a time.
//!
//! The names of the ureq functions come from its source, ureq 3.6.0 in
//! the local registry, not from memory (`source-driven-development`):
//!
//! - `Agent::config_builder()` and `Agent::new_with_config(config)`
//!   (src/config.rs, src/agent.rs), with `http_status_as_error(false)` so
//!   an error status comes back as a response, not an `Err`.
//! - `agent.post(uri).header(k, v).send(String)` (src/request.rs).
//! - `Response::into_parts` and `Body::into_reader()`, a reader that can
//!   be sent to another thread (src/body/mod.rs).

use std::collections::VecDeque;
use std::io::Read as _;
use std::sync::Arc;
use std::time::Duration;

use omatik_core::adapter::{AdapterError, Cancel, Provider, ToolSpec, Turn, TurnItem};
use omatik_core::conversation::Message;
use omatik_core::prelude::BoxFut;

use crate::decode::Decoder;
use crate::settings::Settings;
use crate::sse::SseParser;
use crate::{ProviderError, wire};

/// The most bytes of JSON one turn may stream in.
pub const TURN_LIMIT_BYTES: usize = 16 * 1024 * 1024;

/// How many bytes one read of the stream asks for.
const READ_BUFFER_BYTES: usize = 8 * 1024;

/// The most time connecting to the endpoint may take.
pub const CONNECT_LIMIT: Duration = Duration::from_secs(30);

/// The most time without any byte of the answer.
pub const READ_LIMIT: Duration = Duration::from_secs(120);

/// What a retry waits through. The tests hand in a sleeper of their own:
/// most only record the waits, so no test waits, and the cancel test's
/// sleeper holds its first slice until the test has set the cancel.
type Sleeper = Arc<dyn Fn(Duration) + Send + Sync>;

/// The waits between attempts, as the spec lists them: 1 second before
/// the second attempt and 2 seconds before the third.
const RETRY_WAITS: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(2)];

/// The most requests one turn makes.
const MAX_ATTEMPTS: usize = 3;

/// How long one slice of a retry wait is. The wait sleeps in slices and
/// looks at the cancel flag between them, so a cancel ends it at once.
const WAIT_SLICE: Duration = Duration::from_millis(50);

/// Sleeps the wait in short slices, looking at the flag between them.
/// True when the run was cancelled during the wait.
fn wait(duration: Duration, sleeper: &Sleeper, cancel: &Cancel) -> bool {
    let mut remaining = duration;
    while !remaining.is_zero() {
        if cancel.is_cancelled() {
            return true;
        }
        let slice = remaining.min(WAIT_SLICE);
        sleeper(slice);
        remaining = remaining.saturating_sub(slice);
    }
    false
}

/// The most bytes of an error body the status message is taken from.
const ERROR_BODY_LIMIT_BYTES: usize = 64 * 1024;

/// How often the turn looks at the cancel flag while a blocking call
/// holds it. Well under the second a cancel must be answered in.
const CANCEL_WATCH: Duration = Duration::from_millis(50);

/// Waits until the cancel flag is set.
async fn cancelled_watch(cancel: &Cancel) {
    loop {
        if cancel.is_cancelled() {
            return;
        }
        tokio::time::sleep(CANCEL_WATCH).await;
    }
}

/// The blocking task's outcome, or `Cancelled` when the flag came first.
///
/// When the cancel wins, the task is left running, detached: it sits in
/// one blocking call (sending the request, or one read), so at most one
/// task of a turn is parked, and its own limits end it later. The reader
/// it holds closes the connection when it ends; its attempts loop stops
/// at the cancel check between attempts, so no further attempt is made.
async fn until_cancelled<T>(
    task: tokio::task::JoinHandle<T>,
    cancel: &Cancel,
) -> Result<Result<T, tokio::task::JoinError>, ProviderError> {
    tokio::select! {
        joined = task => Ok(joined),
        _ = cancelled_watch(cancel) => Err(ProviderError::Cancelled),
    }
}

/// Talks to one OpenAI-compatible endpoint.
#[derive(Clone)]
pub struct OpenAiProvider {
    agent: ureq::Agent,
    settings: Settings,
    connect_limit: Duration,
    read_limit: Duration,
    sleeper: Sleeper,
}

impl OpenAiProvider {
    /// A provider with these settings and the default limits: 30 seconds
    /// to connect, 120 seconds without any byte.
    pub fn new(settings: Settings) -> Self {
        Self::with_time_limits(settings, CONNECT_LIMIT, READ_LIMIT)
    }

    /// A provider with these settings and these two limits, so a test can
    /// use short ones.
    pub fn with_time_limits(
        settings: Settings,
        connect_limit: Duration,
        read_limit: Duration,
    ) -> Self {
        // Error statuses come back as responses: this crate reads their
        // bodies itself and decides what to say about them. The limits
        // are ureq's `timeout_connect`, `timeout_per_read` and
        // `timeout_per_write` (src/config.rs of ureq 3.6.0). The write
        // limit is per write, not a total for the body: a large
        // conversation on a slow link is not cut, but a write that makes
        // no progress for as long as the read limit ends the attempt.
        // No proxy: ureq would read one from the environment by default
        // (`Proxy::try_from_env`, src/proxy.rs), and a proxy setting is
        // one this build asks for before it uses.
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .http_status_as_error(false)
                .proxy(None)
                .timeout_connect(Some(connect_limit))
                .timeout_per_read(Some(read_limit))
                .timeout_per_write(Some(read_limit))
                .build(),
        );
        Self {
            agent,
            settings,
            connect_limit,
            read_limit,
            sleeper: Arc::new(std::thread::sleep),
        }
    }

    /// Replaces the sleeper, so a test can watch the waits instead of
    /// sleeping through them.
    pub fn with_sleeper(mut self, sleeper: Sleeper) -> Self {
        self.sleeper = sleeper;
        self
    }
}

impl Provider for OpenAiProvider {
    fn turn(
        &self,
        conversation: &[Message],
        tools: &[ToolSpec],
        cancel: Cancel,
    ) -> BoxFut<'static, Result<Box<dyn Turn>, AdapterError>> {
        let agent = self.agent.clone();
        let base_url = self.settings.base_url.clone();
        let model = self.settings.model.clone();
        let api_key = self.settings.api_key.clone();
        let connect_limit = self.connect_limit;
        let read_limit = self.read_limit;
        let sleeper = Arc::clone(&self.sleeper);
        let conversation = conversation.to_vec();
        let tools = tools.to_vec();
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(AdapterError::new(ProviderError::Cancelled.to_string()));
            }
            let body = wire::request(&model, &conversation, &tools);
            let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
            let attempt_cancel = cancel.clone();
            let joined = tokio::task::spawn_blocking(move || {
                let context = AttemptContext {
                    agent: &agent,
                    url: &url,
                    api_key: &api_key,
                    connect_limit,
                    read_limit,
                };
                attempts(&context, &body, &sleeper, &attempt_cancel)
            });
            // Wherever the turn waits, a cancel is answered at once: the
            // sending of the request and the connecting sit in this one
            // blocking task, and the reads sit in the same kind of wait
            // below. The parked task lives on until its own limits end it.
            let joined = match until_cancelled(joined, &cancel).await {
                Ok(joined) => joined,
                Err(cancelled) => return Err(AdapterError::new(cancelled.to_string())),
            };
            match joined {
                Ok(Ok(reader)) => {
                    Ok(Box::new(HttpTurn::new(reader, cancel, read_limit)) as Box<dyn Turn>)
                }
                Ok(Err(error)) => Err(AdapterError::new(error.to_string())),
                Err(join_error) => Err(AdapterError::new(format!(
                    "the turn's task ended early: {join_error}"
                ))),
            }
        })
    }
}

/// What one turn needs to talk to the endpoint.
struct AttemptContext<'a> {
    agent: &'a ureq::Agent,
    url: &'a str,
    api_key: &'a Option<String>,
    connect_limit: Duration,
    read_limit: Duration,
}

/// At most three attempts, and only before the first byte of a turn
/// arrived: a 429, a 5xx, or a failure to connect may be retried; anything
/// else is final.
///
/// # Errors
/// The last attempt's outcome: a reader on success, or the error that
/// ended the turn.
fn attempts(
    context: &AttemptContext<'_>,
    body: &str,
    sleeper: &Sleeper,
    cancel: &Cancel,
) -> Result<ureq::BodyReader<'static>, ProviderError> {
    let mut outcome = None;
    for attempt_number in 1..=MAX_ATTEMPTS {
        if attempt_number > 1 && cancel.is_cancelled() {
            // The run was cancelled while the last wait went by: no retry.
            return Err(ProviderError::Cancelled);
        }
        match one_attempt(context, body) {
            Attempt::Done(result) => return result,
            Attempt::Retry(status, message) => {
                outcome = Some(ProviderError::Status {
                    status,
                    message,
                    hint: hint_for(status),
                });
            }
            Attempt::Connect => {
                outcome = Some(ProviderError::Connect {
                    address: context.url.to_owned(),
                });
            }
        }
        if attempt_number < MAX_ATTEMPTS && wait(RETRY_WAITS[attempt_number - 1], sleeper, cancel) {
            // The run was cancelled during the wait: the next attempt is
            // not made.
            return Err(ProviderError::Cancelled);
        }
    }
    Err(outcome.expect("a retryable failure ended the attempts"))
}

/// What one request came to.
enum Attempt {
    /// The attempt is over, one way or the other.
    Done(Result<ureq::BodyReader<'static>, ProviderError>),
    /// A 429 or a 5xx answered whole: the attempt may be made again.
    Retry(u16, String),
    /// Nothing answered: the attempt may be made again.
    Connect,
}

/// One attempt: the request sent, the answer judged by its status. The
/// reader is `Send`, so it can cross into the turn.
fn one_attempt(context: &AttemptContext<'_>, body: &str) -> Attempt {
    let mut request = context
        .agent
        .post(context.url)
        .header("content-type", "application/json");
    if let Some(key) = context.api_key {
        request = request.header("authorization", format!("Bearer {key}"));
    }
    let response = match request.send(body) {
        Ok(response) => response,
        // The request text carries no header, so no key can leak here.
        Err(error) => {
            return match map_send_error(
                error,
                context.url,
                context.connect_limit,
                context.read_limit,
            ) {
                ProviderError::Connect { .. } => Attempt::Connect,
                final_error => Attempt::Done(Err(final_error)),
            };
        }
    };
    let (parts, body) = response.into_parts();
    let status = parts.status.as_u16();
    if (200..300).contains(&status) {
        // A 200 whose content-type is there and is not an event stream is
        // not the stream this crate reads. The type and the first line of
        // the body name what came instead.
        if let Some(content_type) = parts
            .headers
            .get("content-type")
            .and_then(|value| value.to_str().ok())
        {
            let media_type = content_type
                .split(';')
                .next()
                .unwrap_or(content_type)
                .trim_ascii();
            if !media_type.eq_ignore_ascii_case("text/event-stream") {
                let line = first_line_of(body);
                return Attempt::Done(Err(ProviderError::Decode(format!(
                    "the answer is not an event stream: content-type {media_type}; it began: \
                     {:.200}",
                    line
                ))));
            }
        }
        return Attempt::Done(Ok(body.into_reader()));
    }
    let message = first_line_of(body);
    if status == 429 || (500..600).contains(&status) {
        Attempt::Retry(status, message)
    } else {
        Attempt::Done(Err(ProviderError::Status {
            status,
            message,
            hint: hint_for(status),
        }))
    }
}

/// The first line of an error body, at most 200 characters, whatever came
/// of reading it.
fn first_line_of(body: ureq::Body) -> String {
    let mut text = String::new();
    let _ = std::io::Read::take(
        body.into_reader(),
        u64::try_from(ERROR_BODY_LIMIT_BYTES).expect("the error body limit fits a u64"),
    )
    .read_to_string(&mut text);
    let line = text.lines().next().unwrap_or("");
    let line = line.trim_end_matches('\r');
    line.chars().take(200).collect()
}

/// A word about the key or the address, where one applies.
fn hint_for(status: u16) -> &'static str {
    match status {
        401 => "; the key was refused: check OMATIK_API_KEY or OPENAI_API_KEY",
        404 => "; the address is likely wrong: the base url usually ends in /v1",
        _ => "",
    }
}

/// What ureq's error says about the request that failed.
fn map_send_error(
    error: ureq::Error,
    url: &str,
    connect_limit: Duration,
    read_limit: Duration,
) -> ProviderError {
    match error {
        ureq::Error::Timeout(kind) => match kind {
            // The connect limit is the only one set before the first byte;
            // ureq raises it as `Timeout::Connect` or `Timeout::Resolve`.
            ureq::Timeout::Connect | ureq::Timeout::Resolve => ProviderError::Timeout(format!(
                "no connection came inside the connect limit of {connect_limit:?}"
            )),
            // One write made no progress for as long as the read limit:
            // the request could not be sent.
            ureq::Timeout::PerWrite => ProviderError::Timeout(format!(
                "the request could not be sent inside the limit of {read_limit:?}"
            )),
            // Every other limit that can fire here is the read limit on an
            // idle socket.
            _ => ProviderError::Timeout(format!(
                "no byte came inside the read limit of {read_limit:?}"
            )),
        },
        ureq::Error::Io(io_error)
            if matches!(
                io_error.kind(),
                std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::ConnectionReset
            ) =>
        {
            ProviderError::Connect {
                address: url.to_owned(),
            }
        }
        ureq::Error::ConnectionFailed | ureq::Error::HostNotFound | ureq::Error::BadUri(_) => {
            ProviderError::Connect {
                address: url.to_owned(),
            }
        }
        ureq::Error::Io(io_error) => ProviderError::Io(io_error.to_string()),
        other => ProviderError::Io(other.to_string()),
    }
}

/// One turn: the answer's stream, read piece by piece.
struct HttpTurn {
    /// The answer's stream, until the turn ends or is cancelled. Dropping
    /// it closes the connection.
    reader: Option<ureq::BodyReader<'static>>,
    sse: SseParser,
    decoder: Decoder,
    /// The pieces the reads have completed, not handed out yet.
    queue: VecDeque<TurnItem>,
    /// The decoder's error waiting to be handed out once the queue has
    /// drained: the pieces before it are not taken back.
    failure: Option<ProviderError>,
    /// The first line of the body, kept for the error when no data line
    /// ever came. A line over this bound is cut; the error only needs a
    /// word of it.
    first_line: Vec<u8>,
    first_line_ended: bool,
    /// How many bytes of the stream have been read.
    json_bytes: usize,
    cancel: Cancel,
    /// The limit a read names when it times out.
    read_limit: Duration,
    done: bool,
}

impl HttpTurn {
    fn new(reader: ureq::BodyReader<'static>, cancel: Cancel, read_limit: Duration) -> Self {
        Self {
            reader: Some(reader),
            sse: SseParser::new(),
            decoder: Decoder::new(),
            queue: VecDeque::new(),
            failure: None,
            first_line: Vec::new(),
            first_line_ended: false,
            json_bytes: 0,
            cancel,
            read_limit,
            done: false,
        }
    }

    /// Reads one buffer of the stream into the queue. When the stream
    /// ends, the last payloads and every open call are queued too.
    ///
    /// # Errors
    /// `ProviderError::Decode` over [`TURN_LIMIT_BYTES`] or on a payload
    /// that does not fit, `ProviderError::Io` when the connection breaks.
    async fn read_chunk(&mut self) -> Result<(), ProviderError> {
        let Some(mut reader) = self.reader.take() else {
            self.done = true;
            return Ok(());
        };
        let joined = tokio::task::spawn_blocking(move || {
            let mut buffer = [0_u8; READ_BUFFER_BYTES];
            let read = reader.read(&mut buffer);
            (reader, read, buffer)
        });
        // A cancel ends this wait at once too. The read's task is left
        // parked in its read, at most one per turn, until the read limit
        // ends it; the reader it holds closes the connection then.
        let joined = match until_cancelled(joined, &self.cancel).await {
            Ok(joined) => joined,
            Err(cancelled) => {
                self.done = true;
                return Err(cancelled);
            }
        };
        let (reader, read, buffer) = match joined {
            Ok(result) => result,
            Err(join_error) => {
                self.done = true;
                return Err(ProviderError::Io(format!(
                    "the turn's task ended early: {join_error}"
                )));
            }
        };
        let n = match read {
            Ok(n) => n,
            // The read failed. The connection is broken; dropping the
            // reader closes it. ureq wraps its own errors in the io error
            // it hands the reader, and `From<io::Error>` recovers them
            // (src/error.rs): a timed-out read comes back as
            // `Error::Timeout`.
            Err(error) => {
                self.done = true;
                // The cancel wins over whatever the read says: the run was
                // cancelled.
                if self.cancel.is_cancelled() {
                    return Err(ProviderError::Cancelled);
                }
                return match ureq::Error::from(error) {
                    ureq::Error::Timeout(_) => Err(ProviderError::Timeout(format!(
                        "no byte came inside the read limit of {:?}",
                        self.read_limit
                    ))),
                    ureq::Error::Io(inner) => Err(ProviderError::Io(inner.to_string())),
                    other => Err(ProviderError::Io(other.to_string())),
                };
            }
        };
        if n == 0 {
            // The stream ended: the turn ends with it, with or without the
            // end mark. `finish` is what counts a last line that never got
            // its newline, so "no data line" is judged after it. A 200
            // that ends without one data line carried no event stream;
            // what came names itself.
            self.reader = None;
            let payloads = self.sse.finish()?;
            if self.sse.data_lines() == 0 {
                self.done = true;
                return Err(ProviderError::Decode(format!(
                    "the answer held no data line: {:.200}",
                    String::from_utf8_lossy(&self.first_line)
                )));
            }
            self.queue_payloads(payloads)?;
            // The end error takes the same road as a feed error: the
            // pieces queued in this final read come out first.
            if self.failure.is_none() {
                match self.decoder.finish() {
                    Ok(items) => self.queue.extend(items),
                    Err(error) => self.failure = Some(error),
                }
            }
            self.done = true;
            return Ok(());
        }
        self.reader = Some(reader);
        self.json_bytes += n;
        if self.json_bytes > TURN_LIMIT_BYTES {
            self.reader = None;
            self.done = true;
            return Err(ProviderError::Decode(format!(
                "one turn is over the limit of {} MiB of JSON",
                TURN_LIMIT_BYTES / (1024 * 1024)
            )));
        }
        // `read` guarantees `n` is inside the buffer.
        if !self.first_line_ended {
            self.keep_first_line(&buffer[..n]);
        }
        // The good payloads of this read are queued first, then the
        // error follows them, on the road the other errors take.
        let (payloads, feed_error) = self.sse.feed(&buffer[..n]);
        self.queue_payloads(payloads)?;
        if let Some(error) = feed_error {
            if self.failure.is_none() {
                self.failure = Some(error);
            }
            self.reader = None;
            self.done = true;
        }
        Ok(())
    }

    /// Keeps the body's first line, up to its first newline or 1 KiB.
    fn keep_first_line(&mut self, bytes: &[u8]) {
        const FIRST_LINE_LIMIT_BYTES: usize = 1024;
        let room = FIRST_LINE_LIMIT_BYTES.saturating_sub(self.first_line.len());
        match bytes.iter().position(|byte| *byte == b'\n') {
            Some(end) => {
                let end = end.min(room);
                self.first_line.extend_from_slice(&bytes[..end]);
                self.first_line_ended = true;
            }
            None => {
                let take = bytes.len().min(room);
                self.first_line.extend_from_slice(&bytes[..take]);
            }
        }
    }

    /// Feeds the payloads the parser handed out into the decoder and
    /// queues the pieces. On a payload the decoder rejects, the pieces
    /// before it stand in the queue and the error is stashed: the turn
    /// hands the pieces out, then ends with the error. Reading stops
    /// there; dropping the reader closes the connection.
    fn queue_payloads(&mut self, payloads: Vec<String>) -> Result<(), ProviderError> {
        for payload in payloads {
            match self.decoder.feed(&payload) {
                Ok(items) => self.queue.extend(items),
                Err(error) => {
                    self.failure = Some(error);
                    self.reader = None;
                    self.done = true;
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

impl Turn for HttpTurn {
    fn next(&mut self) -> BoxFut<'_, Option<Result<TurnItem, AdapterError>>> {
        Box::pin(async move {
            loop {
                if let Some(item) = self.queue.pop_front() {
                    return Some(Ok(item));
                }
                if let Some(error) = self.failure.take() {
                    return Some(Err(AdapterError::new(error.to_string())));
                }
                if self.done {
                    return None;
                }
                if self.cancel.is_cancelled() {
                    // Dropping the reader closes the connection, and
                    // nothing is said: the run was cancelled.
                    self.reader = None;
                    self.done = true;
                    return Some(Err(AdapterError::new(ProviderError::Cancelled.to_string())));
                }
                if let Err(error) = self.read_chunk().await {
                    self.done = true;
                    return Some(Err(AdapterError::new(error.to_string())));
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{FakeModelServer, Piece, ScriptedResponse};
    use omatik_core::conversation::{Message, Part, Role};
    use omatik_core::prelude::{Cancel, TurnItem};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// A user message, as a run hands it over.
    fn a_user_message() -> Message {
        Message {
            role: Role::User,
            parts: vec![Part::Text {
                text: "hello".to_owned(),
            }],
        }
    }

    /// A chunk of the stream, as the fake server writes it.
    fn a_text_chunk(text: &str) -> Vec<u8> {
        format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"{text}\"}}}}]}}\n\n").into_bytes()
    }

    fn a_usage_chunk() -> Vec<u8> {
        b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}}\n\n"
            .to_vec()
    }

    /// A scripted answer: a plain text stream with its usage and the end
    /// mark.
    fn a_plain_stream() -> ScriptedResponse {
        ScriptedResponse {
            before: Duration::ZERO,
            abort: false,
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: vec![
                Piece {
                    delay: Duration::ZERO,
                    bytes: a_text_chunk("Hel"),
                },
                Piece {
                    delay: Duration::ZERO,
                    bytes: a_text_chunk("lo"),
                },
                Piece {
                    delay: Duration::ZERO,
                    bytes: a_usage_chunk(),
                },
                Piece {
                    delay: Duration::ZERO,
                    bytes: b"data: [DONE]\n\n".to_vec(),
                },
            ],
        }
    }

    /// A provider pointed at the fake server, with a key or without.
    fn a_provider(server: &FakeModelServer, api_key: Option<&str>) -> OpenAiProvider {
        OpenAiProvider::new(Settings {
            base_url: format!("http://{}", server.address()),
            model: "test-model".to_owned(),
            api_key: api_key.map(str::to_owned),
        })
    }

    /// Every piece of one turn, until it is whole.
    async fn all_pieces(turn: &mut Box<dyn Turn>) -> Vec<TurnItem> {
        let mut items = Vec::new();
        while let Some(piece) = turn.next().await {
            items.push(piece.expect("the piece holds"));
        }
        items
    }

    #[tokio::test]
    async fn a_plain_answer_streams_as_the_pieces_of_the_stored_stream() {
        let server = FakeModelServer::start(Duration::from_secs(5)).expect("the server starts");
        server.script(a_plain_stream());
        let provider = a_provider(&server, None);

        let mut turn = provider
            .turn(&[a_user_message()], &[], Cancel::new())
            .await
            .expect("the turn starts");
        let items = all_pieces(&mut turn).await;
        assert_eq!(
            items,
            vec![
                TurnItem::Text {
                    text: "Hel".to_owned()
                },
                TurnItem::Text {
                    text: "lo".to_owned()
                },
                TurnItem::Usage {
                    input: 3,
                    output: 2,
                    total: 5,
                    cost_micros: None,
                },
            ]
        );

        let requests = server.requests();
        assert_eq!(requests.len(), 1, "one request was made");
        let request = &requests[0];
        assert_eq!(request.path, "/chat/completions");
        let body: serde_json::Value =
            serde_json::from_slice(&request.body).expect("the body is one JSON object");
        assert_eq!(
            body.get("model").and_then(serde_json::Value::as_str),
            Some("test-model")
        );
        assert!(
            !request
                .headers
                .iter()
                .any(|(name, _)| name == "authorization"),
            "no Authorization without a key"
        );
    }

    #[tokio::test]
    async fn a_key_is_sent_as_a_bearer_header() {
        let server = FakeModelServer::start(Duration::from_secs(5)).expect("the server starts");
        server.script(a_plain_stream());
        let provider = a_provider(&server, Some("test-key"));

        let mut turn = provider
            .turn(&[a_user_message()], &[], Cancel::new())
            .await
            .expect("the turn starts");
        assert!(!all_pieces(&mut turn).await.is_empty(), "the turn streams");

        let request = &server.requests()[0];
        let bearer = request
            .headers
            .iter()
            .find(|(name, _)| name == "authorization")
            .map(|(_, value)| value.as_str());
        assert_eq!(bearer, Some("Bearer test-key"));
    }

    /// Both key variables empty resolve to no key, and no authorization
    /// header goes on the wire.
    #[tokio::test]
    async fn an_empty_key_on_both_names_sends_no_authorization() {
        let server = FakeModelServer::start(Duration::from_secs(5)).expect("the server starts");
        server.script(a_plain_stream());
        let resolved = Settings::resolve(
            &crate::settings::SettingSources {
                flag: Some(format!("http://{}", server.address())),
                file: None,
            },
            &crate::settings::SettingSources {
                flag: Some("test-model".to_owned()),
                file: None,
            },
            |name| match name {
                "OMATIK_API_KEY" | "OPENAI_API_KEY" => Some(String::new()),
                _ => None,
            },
        )
        .expect("the settings resolve");
        assert_eq!(resolved.api_key, None, "an empty key is no key");
        let provider = OpenAiProvider::new(resolved);

        let mut turn = provider
            .turn(&[a_user_message()], &[], Cancel::new())
            .await
            .expect("the turn starts");
        assert!(!all_pieces(&mut turn).await.is_empty(), "the turn streams");
        assert!(
            !server.requests()[0]
                .headers
                .iter()
                .any(|(name, _)| name == "authorization"),
            "no authorization header on the wire"
        );
    }

    /// A key set and the base url plain http on another machine: the
    /// settings do not resolve, with `Config` naming the host and never
    /// the key. The proof ends at `resolve`, so on a red run no request
    /// can be made — a `Settings` with a key and such a base url cannot
    /// be made from outside the crate, since its fields are private and
    /// `resolve` is the only way, which is also why this is not held by
    /// a test that fails to compile.
    #[test]
    fn a_key_and_a_plain_http_base_url_on_another_machine_are_refused_before_anything_is_sent() {
        let error = Settings::resolve(
            &crate::settings::SettingSources {
                flag: Some("http://plain.example/v1".to_owned()),
                file: None,
            },
            &crate::settings::SettingSources {
                flag: Some("test-model".to_owned()),
                file: None,
            },
            |name| match name {
                "OMATIK_API_KEY" => Some("a-made-up-key-word".to_owned()),
                _ => None,
            },
        )
        .expect_err("a key over plain http to another machine is refused");
        let ProviderError::Config(message) = error else {
            panic!("a key over plain http to another machine read as {error:?}");
        };
        assert!(
            message.contains("plain.example"),
            "names the host: {message}"
        );
        assert!(
            !message.contains("a-made-up-key-word"),
            "never carries the key: {message}"
        );
        // The words of the refusal — the rule, what to do, the hosts of
        // this machine — are held in the settings tests, where the
        // refusal stands.
    }

    #[tokio::test]
    async fn a_turn_that_ends_without_the_done_mark_ends_normally() {
        let server = FakeModelServer::start(Duration::from_secs(5)).expect("the server starts");
        server.script(ScriptedResponse {
            before: Duration::ZERO,
            abort: false,
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: vec![Piece {
                delay: Duration::ZERO,
                bytes: a_text_chunk("only"),
            }],
        });
        let provider = a_provider(&server, None);

        let mut turn = provider
            .turn(&[a_user_message()], &[], Cancel::new())
            .await
            .expect("the turn starts");
        let items = all_pieces(&mut turn).await;
        assert_eq!(
            items,
            vec![TurnItem::Text {
                text: "only".to_owned()
            }]
        );
    }

    /// A 200 whose body is one `data:` line with a text delta and no
    /// newline at its end: the parser's end counts that last line, so
    /// the turn streams the text and ends well.
    #[tokio::test]
    async fn a_stream_whose_only_data_line_never_got_its_newline_still_streams() {
        let server = FakeModelServer::start(Duration::from_secs(5)).expect("the server starts");
        server.script(ScriptedResponse {
            before: Duration::ZERO,
            abort: false,
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: vec![Piece {
                delay: Duration::ZERO,
                bytes: br#"data: {"choices":[{"delta":{"content":"only"}}]}"#.to_vec(),
            }],
        });
        let provider = a_provider(&server, None);

        let mut turn = provider
            .turn(&[a_user_message()], &[], Cancel::new())
            .await
            .expect("the turn starts");
        let items = all_pieces(&mut turn).await;
        assert_eq!(
            items,
            vec![TurnItem::Text {
                text: "only".to_owned()
            }]
        );
    }

    /// A stream with a tool call whose arguments are not one JSON
    /// object, and behind it a last line with a text delta that never
    /// gets its newline and no end mark: the text piece comes out first,
    /// then the error that names the arguments.
    #[tokio::test]
    async fn an_error_at_the_very_end_leaves_the_pieces_before_it() {
        let server = FakeModelServer::start(Duration::from_secs(5)).expect("the server starts");
        let mut call_line = br#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"shell","arguments":"{\"command\":"}}]}}]}"#.to_vec();
        call_line.extend_from_slice(b"\n\n");
        let tail_line = br#"data: {"choices":[{"delta":{"content":"tail","tool_calls":[{"index":0,"function":{"arguments":"broken}"}}]}}]}"#;
        let mut body = call_line;
        body.extend_from_slice(tail_line);
        server.script(ScriptedResponse {
            before: Duration::ZERO,
            abort: false,
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: vec![Piece {
                delay: Duration::ZERO,
                bytes: body,
            }],
        });
        let provider = a_provider(&server, None);

        let mut turn = provider
            .turn(&[a_user_message()], &[], Cancel::new())
            .await
            .expect("the turn starts");
        let first = turn.next().await.expect("the turn answers");
        assert_eq!(
            first.expect("the text came through"),
            TurnItem::Text {
                text: "tail".to_owned()
            },
            "the piece before the error is not taken back"
        );
        let piece = turn.next().await.expect("the turn answers the error");
        let AdapterError { message } = piece.expect_err("the turn ends with the error");
        assert!(
            message.contains("not one JSON object"),
            "names the arguments: {message}"
        );
        assert!(message.contains("broken"), "carries what came: {message}");
        assert!(turn.next().await.is_none(), "nothing comes after");
    }

    /// One read holds a good `data:` line with a text delta, and behind
    /// it a `data:` line whose payload is not UTF-8: the text piece comes
    /// out first, then the error. The same lines split over two reads
    /// already keep the piece.
    #[tokio::test]
    async fn the_pieces_of_one_read_that_came_before_a_bad_line_are_kept() {
        let server = FakeModelServer::start(Duration::from_secs(5)).expect("the server starts");
        let mut body = a_text_chunk("so far");
        body.extend_from_slice(b"data: \xff\xfe\n\n");
        server.script(ScriptedResponse {
            before: Duration::ZERO,
            abort: false,
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: vec![Piece {
                delay: Duration::ZERO,
                bytes: body,
            }],
        });
        let provider = a_provider(&server, None);

        let mut turn = provider
            .turn(&[a_user_message()], &[], Cancel::new())
            .await
            .expect("the turn starts");
        let first = turn.next().await.expect("the turn answers");
        assert_eq!(
            first.expect("the text came through"),
            TurnItem::Text {
                text: "so far".to_owned()
            },
            "the piece before the error is not taken back"
        );
        let piece = turn.next().await.expect("the turn answers the error");
        let AdapterError { message } = piece.expect_err("the turn ends with the error");
        assert!(message.contains("UTF-8"), "names what was wrong: {message}");
        assert!(turn.next().await.is_none(), "nothing comes after");
    }

    #[tokio::test]
    async fn a_turn_over_the_json_limit_is_decode() {
        let server = FakeModelServer::start(Duration::from_secs(30)).expect("the server starts");
        // Small lines, each inside the line limit, whose payloads are
        // valid, that together go over the 16 MiB a turn may hold.
        let line: &[u8] = b"data: {\"choices\":[]}\n\n";
        let mut body = Vec::new();
        while body.len() <= TURN_LIMIT_BYTES {
            body.extend_from_slice(line);
        }
        server.script(ScriptedResponse {
            before: Duration::ZERO,
            abort: false,
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: vec![Piece {
                delay: Duration::ZERO,
                bytes: body,
            }],
        });
        let provider = a_provider(&server, None);

        let mut turn = provider
            .turn(&[a_user_message()], &[], Cancel::new())
            .await
            .expect("the turn starts");
        let piece = turn.next().await.expect("the turn answers with an error");
        let AdapterError { message } = piece.expect_err("the turn is over the limit");
        assert!(message.contains("MiB"), "names the limit: {message}");
    }

    /// The number written out, not the crate's constant: a turn of
    /// exactly 16 * 1024 * 1024 bytes of JSON is read whole; one byte
    /// more is `Decode`.
    #[tokio::test]
    async fn a_turn_of_exactly_sixteen_mib_is_read_and_one_byte_more_is_decode() {
        let limit = 16 * 1024 * 1024;
        let line: &[u8] = b"data: {\"choices\":[]}\n\n";
        let mut body = Vec::with_capacity(limit);
        while body.len() + line.len() <= limit {
            body.extend_from_slice(line);
        }
        body.resize(limit, b'\n');
        assert_eq!(body.len(), limit, "the body is exactly the limit");

        let server = FakeModelServer::start(Duration::from_secs(30)).expect("the server starts");
        let answer = |bytes: Vec<u8>| ScriptedResponse {
            before: Duration::ZERO,
            abort: false,
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: vec![Piece {
                delay: Duration::ZERO,
                bytes,
            }],
        };
        server.script(answer(body.clone()));
        let provider = a_slow_provider(format!("http://{}", server.address()));

        let mut turn = provider
            .turn(&[a_user_message()], &[], Cancel::new())
            .await
            .expect("the turn starts");
        while let Some(piece) = turn.next().await {
            piece.expect("a turn of exactly the limit is read whole");
        }

        let mut over = body;
        over.push(b'x');
        server.script(answer(over));
        let mut turn = provider
            .turn(&[a_user_message()], &[], Cancel::new())
            .await
            .expect("the turn starts");
        let piece = turn.next().await.expect("the turn answers");
        let AdapterError { message } = piece.expect_err("one byte more is an error");
        assert!(message.contains("MiB"), "names the limit: {message}");
    }

    /// Starts a turn that must fail, and gives the error it failed with.
    async fn a_failed_turn(provider: &OpenAiProvider) -> AdapterError {
        match provider.turn(&[a_user_message()], &[], Cancel::new()).await {
            Ok(_) => panic!("the turn did not fail"),
            Err(error) => error,
        }
    }

    /// A provider with short time limits, so the tests do not wait.
    fn a_quick_provider(server: &FakeModelServer) -> OpenAiProvider {
        OpenAiProvider::with_time_limits(
            Settings {
                base_url: format!("http://{}", server.address()),
                model: "test-model".to_owned(),
                api_key: None,
            },
            Duration::from_secs(5),
            Duration::from_millis(300),
        )
    }

    /// The server accepts, and sends nothing for three read limits.
    #[tokio::test]
    async fn a_server_that_sends_nothing_gives_timeout_naming_the_read_limit() {
        let server = FakeModelServer::start(Duration::from_secs(10)).expect("the server starts");
        server.script(ScriptedResponse {
            before: Duration::from_millis(900),
            abort: false,
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: vec![Piece {
                delay: Duration::ZERO,
                bytes: a_text_chunk("late"),
            }],
        });
        let provider = a_quick_provider(&server);

        let AdapterError { message } = a_failed_turn(&provider).await;
        assert!(message.contains("read limit"), "names the limit: {message}");
    }

    /// One byte comes, then nothing: idle means without any byte.
    #[tokio::test]
    async fn a_byte_then_nothing_gives_timeout() {
        let server = FakeModelServer::start(Duration::from_secs(10)).expect("the server starts");
        server.script(ScriptedResponse {
            before: Duration::ZERO,
            abort: false,
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: vec![
                Piece {
                    delay: Duration::ZERO,
                    bytes: b"X".to_vec(),
                },
                Piece {
                    delay: Duration::from_millis(900),
                    bytes: a_text_chunk("late"),
                },
            ],
        });
        let provider = a_quick_provider(&server);

        // The headers come at once, so the turn starts; the idle comes
        // while the turn streams.
        let mut turn = provider
            .turn(&[a_user_message()], &[], Cancel::new())
            .await
            .expect("the turn starts");
        let piece = turn.next().await.expect("the turn answers");
        let AdapterError { message } = piece.expect_err("the turn times out");
        assert!(message.contains("read limit"), "names the limit: {message}");
    }

    /// Nothing answers at the address: `Connect`, with the address.
    #[tokio::test]
    async fn a_closed_port_gives_connect_with_the_address() {
        // A listener that is gone: nothing answers at its address.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("it binds");
        let address = listener.local_addr().expect("the address is known");
        drop(listener);

        let provider = OpenAiProvider::with_time_limits(
            Settings {
                base_url: format!("http://{address}"),
                model: "test-model".to_owned(),
                api_key: None,
            },
            Duration::from_millis(500),
            Duration::from_millis(500),
        );
        let AdapterError { message } = a_failed_turn(&provider).await;
        assert!(
            message.contains(address.to_string().as_str()),
            "names the address: {message}"
        );
    }

    /// A provider with short time limits and a sleeper that only records.
    fn a_provider_that_records_waits(
        server: &FakeModelServer,
    ) -> (OpenAiProvider, Arc<Mutex<Vec<Duration>>>) {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&recorded);
        let provider = a_quick_provider(server).with_sleeper(Arc::new(move |duration| {
            sink.lock().expect("the waits lock holds").push(duration);
        }));
        (provider, recorded)
    }

    /// A scripted refusal of one status, with a two-line body.
    fn a_refusal(status: u16) -> ScriptedResponse {
        ScriptedResponse {
            before: Duration::ZERO,
            abort: false,
            status,
            headers: vec![("content-type".to_owned(), "text/plain".to_owned())],
            body: vec![Piece {
                delay: Duration::ZERO,
                bytes: b"the model is overloaded\nsecond line\n".to_vec(),
            }],
        }
    }

    /// A plain stream, for an answer that finally succeeds.
    fn a_success() -> ScriptedResponse {
        let mut stream = a_plain_stream();
        stream.before = Duration::ZERO;
        stream
    }

    #[tokio::test]
    async fn a_500_twice_then_200_succeeds_after_waits_of_one_and_two_seconds() {
        let server = FakeModelServer::start(Duration::from_secs(30)).expect("the server starts");
        server.script(a_refusal(500));
        server.script(a_refusal(500));
        server.script(a_success());
        let (provider, recorded) = a_provider_that_records_waits(&server);

        let mut turn = provider
            .turn(&[a_user_message()], &[], Cancel::new())
            .await
            .expect("the third attempt gives a turn");
        assert!(!all_pieces(&mut turn).await.is_empty(), "the turn streams");
        assert_eq!(server.requests().len(), 3, "three attempts were made");
        // The wait sleeps in slices; the recorder holds every slice, so
        // the totals are compared.
        let waits = recorded.lock().expect("the waits lock holds").clone();
        assert_eq!(
            waits.iter().sum::<Duration>(),
            Duration::from_secs(3),
            "the waits of one and two seconds went by in slices: {waits:?}"
        );
        assert_eq!(
            waits.first().copied(),
            Some(Duration::from_millis(50)),
            "the first wait began with one slice"
        );
    }

    /// The array of waits holds exactly the waits a turn can use: two,
    /// 1 second before the second attempt and 2 seconds before the third
    /// (the owner's answer to question 40 dropped the third wait no turn
    /// could ever reach).
    #[test]
    fn the_retry_waits_are_two_one_second_then_two_seconds() {
        assert_eq!(
            RETRY_WAITS.as_slice(),
            &[Duration::from_secs(1), Duration::from_secs(2)][..],
            "the waits are two: {RETRY_WAITS:?}"
        );
    }

    /// The waits the root doc tells: 1 second before the second attempt
    /// and 2 seconds before the third, with three requests at most. The
    /// recorder reads the request count at each slice, so the slices
    /// group by the attempt they sit between: during the wait after
    /// attempt one, one request has been made, and so on.
    #[tokio::test]
    async fn the_waits_are_one_second_then_two_before_at_most_three_attempts() {
        let server = FakeModelServer::start(Duration::from_secs(30)).expect("the server starts");
        server.script(a_refusal(503));
        server.script(a_refusal(503));
        server.script(a_success());
        let slices = Arc::new(Mutex::new(Vec::<(usize, Duration)>::new()));
        let sink = Arc::clone(&slices);
        let scripted = server.clone();
        let provider = a_quick_provider(&server).with_sleeper(Arc::new(move |duration| {
            let seen = scripted.requests().len();
            sink.lock()
                .expect("the slices lock holds")
                .push((seen, duration));
        }));

        let mut turn = provider
            .turn(&[a_user_message()], &[], Cancel::new())
            .await
            .expect("the third attempt gives a turn");
        assert!(!all_pieces(&mut turn).await.is_empty(), "the turn streams");
        assert_eq!(server.requests().len(), 3, "three requests at most");

        let slices = slices.lock().expect("the slices lock holds").clone();
        let total = |group: usize| -> Duration {
            slices
                .iter()
                .filter(|(seen, _)| *seen == group)
                .map(|(_, duration)| *duration)
                .sum()
        };
        assert_eq!(
            total(1),
            Duration::from_secs(1),
            "one second before the second attempt: {slices:?}"
        );
        assert_eq!(
            total(2),
            Duration::from_secs(2),
            "two seconds before the third attempt: {slices:?}"
        );
        assert!(
            slices.iter().all(|(seen, _)| *seen <= 2),
            "no wait after the third attempt: {slices:?}"
        );
    }

    /// A 429 is retried like a 5xx: the next attempt's 200 is the
    /// answer, one request was made again, and one wait went by.
    #[tokio::test]
    async fn a_429_is_retried_and_the_next_attempts_200_is_the_answer() {
        let server = FakeModelServer::start(Duration::from_secs(30)).expect("the server starts");
        server.script(a_refusal(429));
        server.script(a_success());
        let (provider, recorded) = a_provider_that_records_waits(&server);

        let mut turn = provider
            .turn(&[a_user_message()], &[], Cancel::new())
            .await
            .expect("the second attempt gives a turn");
        assert!(!all_pieces(&mut turn).await.is_empty(), "the turn streams");
        assert_eq!(server.requests().len(), 2, "one retry was made");
        let waits = recorded.lock().expect("the waits lock holds").clone();
        assert_eq!(
            waits.iter().sum::<Duration>(),
            Duration::from_secs(1),
            "one wait of one second went by: {waits:?}"
        );
    }

    #[tokio::test]
    async fn three_500s_give_status_with_the_code_and_the_first_line() {
        let server = FakeModelServer::start(Duration::from_secs(30)).expect("the server starts");
        server.script(a_refusal(500));
        server.script(a_refusal(500));
        server.script(a_refusal(500));
        let (provider, _recorded) = a_provider_that_records_waits(&server);

        let AdapterError { message } = a_failed_turn(&provider).await;
        assert!(message.contains("500"), "names the code: {message}");
        assert!(
            message.contains("the model is overloaded"),
            "carries the first line only: {message}"
        );
        assert!(
            !message.contains("second line"),
            "the first line only: {message}"
        );
        assert_eq!(server.requests().len(), 3, "no fourth attempt");
    }

    #[tokio::test]
    async fn a_401_gives_the_key_hint_and_no_retry() {
        let server = FakeModelServer::start(Duration::from_secs(30)).expect("the server starts");
        server.script(a_refusal(401));
        let (provider, _recorded) = a_provider_that_records_waits(&server);

        let AdapterError { message } = a_failed_turn(&provider).await;
        assert!(message.contains("401"), "names the code: {message}");
        assert!(
            message.contains("key"),
            "says a word about the key: {message}"
        );
        assert_eq!(server.requests().len(), 1, "no retry");
    }

    #[tokio::test]
    async fn a_404_gives_the_base_url_hint_and_no_retry() {
        let server = FakeModelServer::start(Duration::from_secs(30)).expect("the server starts");
        server.script(a_refusal(404));
        let (provider, _recorded) = a_provider_that_records_waits(&server);

        let AdapterError { message } = a_failed_turn(&provider).await;
        assert!(message.contains("404"), "names the code: {message}");
        assert!(
            message.contains("/v1"),
            "says a word about the base url: {message}"
        );
        assert_eq!(server.requests().len(), 1, "no retry");
    }

    /// The server answers and then closes before the body is whole: the
    /// turn fails at once, and no retry is sent.
    #[tokio::test]
    async fn a_stream_that_breaks_after_its_first_byte_is_not_retried() {
        let server = FakeModelServer::start(Duration::from_secs(30)).expect("the server starts");
        server.script(ScriptedResponse {
            before: Duration::ZERO,
            abort: true,
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: vec![
                // One byte arrives; the rest the content-length promised
                // never does.
                Piece {
                    delay: Duration::ZERO,
                    bytes: b"X".to_vec(),
                },
                Piece {
                    delay: Duration::from_millis(200),
                    bytes: b"data: {\"choices\":[]}\n\n".to_vec(),
                },
            ],
        });
        let (provider, recorded) = a_provider_that_records_waits(&server);

        let mut turn = provider
            .turn(&[a_user_message()], &[], Cancel::new())
            .await
            .expect("the turn starts");
        let piece = turn.next().await.expect("the turn answers");
        let AdapterError { .. } = piece.expect_err("the stream broke");
        assert_eq!(server.requests().len(), 1, "one request seen");
        assert!(
            recorded.lock().expect("the waits lock holds").is_empty(),
            "no wait, no retry"
        );
    }

    /// A refusal to connect is retried, three attempts in all.
    #[tokio::test]
    async fn a_failure_to_connect_is_retried_three_times() {
        // A listener that is gone: nothing answers at its address.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("it binds");
        let address = listener.local_addr().expect("the address is known");
        drop(listener);

        let recorded = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&recorded);
        let provider = OpenAiProvider::with_time_limits(
            Settings {
                base_url: format!("http://{address}"),
                model: "test-model".to_owned(),
                api_key: None,
            },
            Duration::from_millis(500),
            Duration::from_millis(500),
        )
        .with_sleeper(Arc::new(move |duration| {
            sink.lock().expect("the waits lock holds").push(duration);
        }));

        let AdapterError { message } = a_failed_turn(&provider).await;
        assert!(
            message.contains(address.to_string().as_str()),
            "names the address: {message}"
        );
        // The waits went by in slices; their totals are the waits.
        let waits = recorded.lock().expect("the waits lock holds").clone();
        assert_eq!(waits.iter().sum::<Duration>(), Duration::from_secs(3));
    }

    /// The server holds its answer; the cancel flag ends the wait. The
    /// provider's read limit is far above the bound the test asserts, so
    /// only the cancel can end the wait inside it, and a loaded machine
    /// cannot turn the proof into the read limit's own timeout.
    #[tokio::test]
    async fn a_cancel_while_the_server_holds_its_answer_gives_cancelled() {
        let server = FakeModelServer::start(Duration::from_secs(30)).expect("the server starts");
        // The headers come at once; the body is held past the bound.
        server.script(ScriptedResponse {
            before: Duration::ZERO,
            abort: false,
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: vec![
                Piece {
                    delay: Duration::from_millis(600),
                    bytes: a_text_chunk("late"),
                },
                Piece {
                    delay: Duration::from_millis(300),
                    bytes: a_text_chunk("later"),
                },
            ],
        });
        // A read limit of thirty seconds against a bound of five: the
        // read limit cannot end the wait inside the bound, so if the
        // assert holds, the cancel ended the wait.
        let provider = OpenAiProvider::with_time_limits(
            Settings {
                base_url: format!("http://{}", server.address()),
                model: "test-model".to_owned(),
                api_key: None,
            },
            Duration::from_secs(5),
            Duration::from_secs(30),
        );
        let cancel = Cancel::new();

        let mut turn = provider
            .turn(&[a_user_message()], &[], cancel.clone())
            .await
            .expect("the turn starts");
        cancel.cancel();
        let started = std::time::Instant::now();
        let piece = turn.next().await.expect("the turn answers the cancel");
        let AdapterError { message } = piece.expect_err("the turn was cancelled");
        let waited = started.elapsed();
        assert!(
            waited < Duration::from_secs(5),
            "the cancel ends the wait, waited {waited:?}"
        );
        assert_eq!(message, "", "nothing is said: the run was cancelled");
        assert!(
            turn.next().await.is_none(),
            "the call after it returns none"
        );

        // The connection is closed: the server, writing its held answer
        // later, sees its client go.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while server.clients_gone() == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(server.clients_gone(), 1, "the server saw its client go");
    }

    /// OpenAI's stream, when usage is asked for: every chunk but the last
    /// carries `"usage":null`, and the last carries the figures with an
    /// empty choices array.
    #[tokio::test]
    async fn a_stream_with_null_usage_until_the_last_chunk_streams_whole() {
        let server = FakeModelServer::start(Duration::from_secs(5)).expect("the server starts");
        let chunk = |json: &str| Piece {
            delay: Duration::ZERO,
            bytes: format!("data: {json}\n\n").into_bytes(),
        };
        server.script(ScriptedResponse {
            before: Duration::ZERO,
            abort: false,
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: vec![
                chunk(r#"{"choices":[{"delta":{"role":"assistant"}}],"usage":null}"#),
                chunk(r#"{"choices":[{"delta":{"content":"He"}}],"usage":null}"#),
                chunk(r#"{"choices":[{"delta":{"content":"llo"}}],"usage":null}"#),
                chunk(r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"shell","arguments":"{\"co"}}]}}],"usage":null}"#),
                chunk(r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"mmand\":\"ls\"}"}}]}}],"usage":null}"#),
                chunk(r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":null}"#),
                chunk(r#"{"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}"#),
                chunk("[DONE]"),
            ],
        });
        let provider = a_provider(&server, None);

        let mut turn = provider
            .turn(&[a_user_message()], &[], Cancel::new())
            .await
            .expect("the turn starts");
        let items = all_pieces(&mut turn).await;
        assert_eq!(
            items,
            vec![
                TurnItem::Text {
                    text: "He".to_owned()
                },
                TurnItem::Text {
                    text: "llo".to_owned()
                },
                TurnItem::Usage {
                    input: 10,
                    output: 5,
                    total: 15,
                    cost_micros: None,
                },
                TurnItem::ToolCall(omatik_core::prelude::CallRequest {
                    call: "call_1".to_owned(),
                    tool: "shell".to_owned(),
                    arguments: [("command".to_owned(), serde_json::json!("ls"))]
                        .into_iter()
                        .collect(),
                }),
            ]
        );
        assert!(turn.next().await.is_none(), "nothing comes after the usage");
    }

    /// A request the endpoint never reads cannot be sent forever: the
    /// attempt ends with `Timeout`, naming the sending. The listener
    /// holds the connection and reads nothing; the conversation is large
    /// enough that the send cannot finish inside the kernel's buffers.
    #[test]
    fn a_request_that_is_never_read_times_out_naming_the_sending() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("it binds");
        let address = listener.local_addr().expect("the address is known");
        let provider = OpenAiProvider::with_time_limits(
            Settings {
                base_url: format!("http://{address}"),
                model: "test-model".to_owned(),
                api_key: None,
            },
            Duration::from_secs(5),
            Duration::from_millis(500),
        );
        let body = "x".repeat(4 * 1024 * 1024);
        let (outcome, ended) = on_own_runtime(async move {
            let conversation = vec![Message {
                role: omatik_core::conversation::Role::User,
                parts: vec![omatik_core::conversation::Part::Text { text: body }],
            }];
            let attempt = tokio::spawn(provider.turn(&conversation, &[], Cancel::new()));
            match tokio::time::timeout(Duration::from_secs(5), attempt).await {
                Ok(joined) => (joined.expect("the turn's task holds"), true),
                Err(_) => (Err(AdapterError::new("the send never ended")), false),
            }
        });
        drop(listener);
        assert!(ended, "the send ends inside the bound");
        let AdapterError { message } = match outcome {
            Ok(_) => panic!("the turn did not fail"),
            Err(error) => error,
        };
        assert!(
            message.contains("could not be sent"),
            "names the sending: {message}"
        );
    }

    /// The helper the proxy test runs again in a child process, with a
    /// proxy variable set for that child alone. The turn must reach the
    /// fake server anyway.
    #[tokio::test]
    async fn helper_the_turn_reaches_the_server() {
        let server = FakeModelServer::start(Duration::from_secs(5)).expect("the server starts");
        server.script(a_plain_stream());
        let provider = a_provider(&server, None);

        let mut turn = provider
            .turn(&[a_user_message()], &[], Cancel::new())
            .await
            .expect("the turn starts");
        assert!(!all_pieces(&mut turn).await.is_empty(), "the turn streams");
    }

    /// The client reads no proxy variable. With one set, the request must
    /// still reach the local server. The variable is set for a child
    /// process of the test binary alone, never for this test's own
    /// process; on a client that reads it, the child's turn fails.
    #[test]
    fn a_proxy_variable_is_not_read() {
        // An address nothing answers at, for the child's proxy to point
        // at.
        let dead = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("it binds");
        let dead_address = dead.local_addr().expect("the address is known");
        drop(dead);
        let dead_proxy = format!("http://{dead_address}");

        let exe = std::env::current_exe().expect("the test binary is known");
        for variable in ["HTTP_PROXY", "ALL_PROXY"] {
            let outcome = std::process::Command::new(&exe)
                .args([
                    "--exact",
                    "client::tests::helper_the_turn_reaches_the_server",
                ])
                .env(variable, &dead_proxy)
                .output()
                .expect("the child runs");
            assert!(
                outcome.status.success(),
                "with {variable} set, the child's turn failed:\n{}",
                String::from_utf8_lossy(&outcome.stdout)
            );
        }
    }

    /// A cancel made during the wait between two attempts ends the wait
    /// before the wait's end, and the next attempt is not made. The
    /// sleeper hands the test the moment the wait begins and holds its
    /// first slice until the test has set the cancel, so no two timers
    /// race on a loaded machine: the cancel is in place before the first
    /// slice returns, and the slices after it are counted.
    #[tokio::test]
    async fn a_cancel_during_the_wait_between_attempts_is_answered_at_once() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let server = FakeModelServer::start(Duration::from_secs(30)).expect("the server starts");
        server.script(a_refusal(503));
        let cancel = Cancel::new();

        let slices = Arc::new(Mutex::new(Vec::new()));
        let begun = Arc::new(AtomicBool::new(false));
        let slices_sink = Arc::clone(&slices);
        let begun_sink = Arc::clone(&begun);
        let hold_cancel = cancel.clone();
        let sleeper: Sleeper = Arc::new(move |duration| {
            let is_first = {
                let mut held = slices_sink.lock().expect("the slices lock holds");
                let is_first = held.is_empty();
                held.push(duration);
                is_first
            };
            if is_first {
                begun_sink.store(true, Ordering::SeqCst);
                // The wait has begun. Hold this slice until the test has
                // set the cancel.
                while !hold_cancel.is_cancelled() {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        });
        let provider = a_quick_provider(&server).with_sleeper(sleeper);

        let attempt = tokio::spawn(provider.turn(&[a_user_message()], &[], cancel.clone()));
        // The 503 is answered at once, so the wait has begun when the
        // sleeper is called; its first slice is held.
        let begun_at = std::time::Instant::now();
        while !begun.load(Ordering::SeqCst) {
            assert!(
                begun_at.elapsed() < Duration::from_secs(5),
                "the wait never began"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        cancel.cancel();
        let outcome = tokio::time::timeout(Duration::from_secs(5), attempt)
            .await
            .expect("the cancel ends the wait inside the wait's length")
            .expect("the turn's task holds");
        let AdapterError { message } = match outcome {
            Ok(_) => panic!("the turn did not end cancelled"),
            Err(error) => error,
        };
        assert_eq!(message, "", "nothing is said: the run was cancelled");
        assert_eq!(server.requests().len(), 1, "the next attempt is not made");
        let slices = slices.lock().expect("the slices lock holds").clone();
        assert!(
            slices.len() <= 2,
            "the cancel ends the wait within a slice or two: {slices:?}"
        );
        assert!(
            slices.iter().all(|slice| *slice <= WAIT_SLICE),
            "the wait sleeps in slices, so a cancel mid-wait is seen: {slices:?}"
        );
    }

    /// An error payload inside a stream of 200 ends the turn with the
    /// error; the pieces before it are not taken back.
    #[tokio::test]
    async fn an_error_inside_a_stream_of_200_ends_the_turn_with_the_error() {
        let server = FakeModelServer::start(Duration::from_secs(5)).expect("the server starts");
        let piece = |bytes: &[u8]| Piece {
            delay: Duration::ZERO,
            bytes: bytes.to_vec(),
        };
        server.script(ScriptedResponse {
            before: Duration::ZERO,
            abort: false,
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: vec![
                piece(a_text_chunk("so far").as_slice()),
                piece(
                    b"data: {\"error\":{\"message\":\"the model is loading\",\"type\":\"server_error\",\"code\":null}}\n\n",
                ),
                piece(b"data: [DONE]\n\n"),
            ],
        });
        let provider = a_provider(&server, None);

        let mut turn = provider
            .turn(&[a_user_message()], &[], Cancel::new())
            .await
            .expect("the turn starts");
        let first = turn.next().await.expect("the turn answers");
        assert_eq!(
            first.expect("the text came through"),
            TurnItem::Text {
                text: "so far".to_owned()
            },
            "the piece before the error is not taken back"
        );
        let piece = turn.next().await.expect("the turn answers the error");
        let AdapterError { message } = piece.expect_err("the turn ends with the error");
        assert!(
            message.contains("the model is loading"),
            "names the server's message: {message}"
        );
    }

    /// A 200 whose content-type is not an event stream is a Decode error
    /// naming the type and the first line of the body.
    #[tokio::test]
    async fn a_200_that_is_not_an_event_stream_is_decode_naming_both() {
        let server = FakeModelServer::start(Duration::from_secs(5)).expect("the server starts");
        server.script(ScriptedResponse {
            before: Duration::ZERO,
            abort: false,
            status: 200,
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body: vec![Piece {
                delay: Duration::ZERO,
                bytes: br#"{"error":{"message":"no such model"}}"#.to_vec(),
            }],
        });
        let provider = a_provider(&server, None);

        let AdapterError { message } = a_failed_turn(&provider).await;
        assert!(
            message.contains("application/json"),
            "names the content type: {message}"
        );
        assert!(
            message.contains("no such model"),
            "names the first line of the body: {message}"
        );
    }

    /// A 200 of event-stream shape that ends without one data line is a
    /// Decode error naming the first line of what came.
    #[tokio::test]
    async fn a_200_that_ends_without_a_data_line_is_decode_naming_what_came() {
        let server = FakeModelServer::start(Duration::from_secs(5)).expect("the server starts");
        server.script(ScriptedResponse {
            before: Duration::ZERO,
            abort: false,
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: vec![Piece {
                delay: Duration::ZERO,
                bytes: br#"{"error":{"message":"no such model"}}"#.to_vec(),
            }],
        });
        let provider = a_provider(&server, None);

        // The failure comes inside the stream: the turn starts, and its
        // pieces end with the error.
        let mut turn = provider
            .turn(&[a_user_message()], &[], Cancel::new())
            .await
            .expect("the turn starts");
        let AdapterError { message } = loop {
            match turn.next().await {
                None => panic!("the turn ended without an error"),
                Some(Ok(_)) => continue,
                Some(Err(error)) => break error,
            }
        };
        assert!(
            message.contains("no such model"),
            "names the first line of what came: {message}"
        );
    }

    /// A turn cancelled before it starts makes no request, and no retry.
    #[tokio::test]
    async fn a_cancelled_turn_sends_no_retry() {
        let server = FakeModelServer::start(Duration::from_secs(30)).expect("the server starts");
        server.script(a_refusal(500));
        server.script(a_success());
        let (provider, recorded) = a_provider_that_records_waits(&server);
        let cancel = Cancel::new();
        cancel.cancel();

        let AdapterError { message } = a_cancelled_turn(&provider, cancel).await;
        assert_eq!(message, "", "nothing is said: the run was cancelled");
        assert_eq!(server.requests().len(), 0, "no request at all");
        assert!(
            recorded.lock().expect("the waits lock holds").is_empty(),
            "no wait, no retry"
        );
    }

    /// Starts a turn that must end cancelled, and gives the empty error.
    async fn a_cancelled_turn(provider: &OpenAiProvider, cancel: Cancel) -> AdapterError {
        match provider.turn(&[a_user_message()], &[], cancel).await {
            Ok(_) => panic!("the turn did not end cancelled"),
            Err(error) => error,
        }
    }

    /// A provider with long limits, so a test's bound is never a limit of
    /// the provider's own.
    fn a_slow_provider(base_url: String) -> OpenAiProvider {
        OpenAiProvider::with_time_limits(
            Settings {
                base_url,
                model: "test-model".to_owned(),
                api_key: None,
            },
            Duration::from_secs(5),
            Duration::from_secs(8),
        )
    }

    /// Runs one async body on a runtime of the test's own, and ends the
    /// runtime without waiting for a parked blocking thread. tokio waits
    /// for blocking tasks when the runtime is dropped
    /// (src/runtime/runtime.rs of tokio 1.54.1, `fn drop` calls the
    /// blocking pool's shutdown, which joins every thread), so the end
    /// goes through `shutdown_timeout`, which bounds the wait instead.
    /// The body must not panic: a panic skips the shutdown and the drop
    /// would wait on the parked thread.
    fn on_own_runtime<F: std::future::Future>(body: F) -> F::Output {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the runtime builds");
        let output = runtime.block_on(body);
        runtime.shutdown_timeout(Duration::from_millis(100));
        output
    }

    /// The cancel 300 ms into the test, with the answer bounded at 3 s:
    /// how the cancel tests below wait.
    const CANCEL_AFTER: Duration = Duration::from_millis(300);
    const CANCEL_BOUND: Duration = Duration::from_secs(3);

    /// A cancel 300 ms into a read the server holds is answered at once.
    /// The first piece is read at once; the second read is the one the
    /// server holds, and the cancel lands inside it.
    #[test]
    fn a_cancel_during_a_held_read_is_answered_at_once() {
        let server = FakeModelServer::start(Duration::from_secs(30)).expect("the server starts");
        server.script(ScriptedResponse {
            before: Duration::ZERO,
            abort: false,
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: vec![
                Piece {
                    delay: Duration::ZERO,
                    bytes: a_text_chunk("first"),
                },
                Piece {
                    delay: Duration::from_secs(30),
                    bytes: b"data: [DONE]\n\n".to_vec(),
                },
            ],
        });
        let provider = a_slow_provider(format!("http://{}", server.address()));
        let (first, second, answered) = on_own_runtime(async move {
            let cancel = Cancel::new();
            let attempt_cancel = cancel.clone();
            let reading = tokio::spawn(async move {
                let mut turn = provider
                    .turn(&[a_user_message()], &[], attempt_cancel)
                    .await
                    .expect("the turn starts");
                let first = turn.next().await;
                let second = turn.next().await;
                (first, second)
            });
            tokio::time::sleep(CANCEL_AFTER).await;
            cancel.cancel();
            match tokio::time::timeout(CANCEL_BOUND, reading).await {
                Ok(joined) => {
                    let (first, second) = joined.expect("the reading task holds");
                    (first, second, true)
                }
                Err(_) => (None, None, false),
            }
        });
        assert!(answered, "the cancel ends the wait inside the bound");
        assert_eq!(
            first
                .expect("the first piece holds")
                .expect("the first piece is text"),
            TurnItem::Text {
                text: "first".to_owned()
            },
            "the piece before the cancel came through"
        );
        let AdapterError { message } = second
            .expect("the turn answers the cancel")
            .expect_err("the turn was cancelled");
        assert_eq!(message, "", "nothing is said: the run was cancelled");
    }

    /// A cancel while the server holds its whole answer (it accepts and
    /// sends nothing) is answered at once, and no second request is made.
    #[test]
    fn a_cancel_during_a_held_whole_answer_is_answered_at_once() {
        let server = FakeModelServer::start(Duration::from_secs(30)).expect("the server starts");
        server.script(ScriptedResponse {
            before: Duration::from_secs(30),
            abort: false,
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: vec![Piece {
                delay: Duration::ZERO,
                bytes: a_text_chunk("never"),
            }],
        });
        let provider = a_slow_provider(format!("http://{}", server.address()));
        let (outcome, answered) = on_own_runtime(async move {
            let cancel = Cancel::new();
            let attempt = tokio::spawn(provider.turn(&[a_user_message()], &[], cancel.clone()));
            tokio::time::sleep(CANCEL_AFTER).await;
            cancel.cancel();
            match tokio::time::timeout(CANCEL_BOUND, attempt).await {
                Ok(joined) => (joined.expect("the turn's task holds"), true),
                Err(_) => (Err(AdapterError::new("the cancel never answered")), false),
            }
        });
        assert!(answered, "the cancel ends the wait inside the bound");
        let AdapterError { message } = match outcome {
            Ok(_) => panic!("the turn did not end cancelled"),
            Err(error) => error,
        };
        assert_eq!(message, "", "nothing is said: the run was cancelled");
        assert_eq!(server.requests().len(), 1, "no further attempt");
    }

    /// A cancel while the request is being sent to a listener that never
    /// reads it is answered at once. The conversation is large enough that
    /// the send cannot finish inside the kernel's buffers.
    #[test]
    fn a_cancel_during_a_request_that_is_never_read_is_answered_at_once() {
        // The listener stays alive the whole test, so the client's
        // connection holds; nothing is ever accepted or read.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("it binds");
        let address = listener.local_addr().expect("the address is known");
        let provider = a_slow_provider(format!("http://{address}"));
        let body = "x".repeat(4 * 1024 * 1024);
        let (outcome, answered) = on_own_runtime(async move {
            let conversation = vec![Message {
                role: omatik_core::conversation::Role::User,
                parts: vec![omatik_core::conversation::Part::Text { text: body }],
            }];
            let cancel = Cancel::new();
            let attempt = tokio::spawn(provider.turn(&conversation, &[], cancel.clone()));
            tokio::time::sleep(CANCEL_AFTER).await;
            cancel.cancel();
            match tokio::time::timeout(CANCEL_BOUND, attempt).await {
                Ok(joined) => (joined.expect("the turn's task holds"), true),
                Err(_) => (Err(AdapterError::new("the cancel never answered")), false),
            }
        });
        assert!(answered, "the cancel ends the wait inside the bound");
        let AdapterError { message } = match outcome {
            Ok(_) => panic!("the turn did not end cancelled"),
            Err(error) => error,
        };
        assert_eq!(message, "", "nothing is said: the run was cancelled");
        drop(listener);
    }
}
