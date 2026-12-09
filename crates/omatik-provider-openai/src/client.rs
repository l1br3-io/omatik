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

/// Talks to one OpenAI-compatible endpoint.
#[derive(Debug, Clone)]
pub struct OpenAiProvider {
    agent: ureq::Agent,
    settings: Settings,
}

impl OpenAiProvider {
    /// A provider with these settings.
    pub fn new(settings: Settings) -> Self {
        // Error statuses come back as responses: this crate reads their
        // bodies itself and decides what to say about them.
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .http_status_as_error(false)
                .build(),
        );
        Self { agent, settings }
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
        let conversation = conversation.to_vec();
        let tools = tools.to_vec();
        Box::pin(async move {
            let body = wire::request(&model, &conversation, &tools);
            let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
            let joined =
                tokio::task::spawn_blocking(move || attempt(&agent, &url, &api_key, body)).await;
            match joined {
                Ok(Ok(reader)) => Ok(Box::new(HttpTurn::new(reader, cancel)) as Box<dyn Turn>),
                Ok(Err(error)) => Err(AdapterError::new(error.to_string())),
                Err(join_error) => Err(AdapterError::new(format!(
                    "the turn's task ended early: {join_error}"
                ))),
            }
        })
    }
}

/// One attempt: the request sent, the answer's reader handed back. The
/// reader is `Send`, so it can cross into the turn.
///
/// # Errors
/// When the request cannot be sent or the answer cannot be read at all.
fn attempt(
    agent: &ureq::Agent,
    url: &str,
    api_key: &Option<String>,
    body: String,
) -> Result<ureq::BodyReader<'static>, ProviderError> {
    let mut request = agent.post(url).header("content-type", "application/json");
    if let Some(key) = api_key {
        request = request.header("authorization", format!("Bearer {key}"));
    }
    let response = request.send(body).map_err(|error| {
        // The request text carries no header, so no key can leak here.
        ProviderError::Io(error.to_string())
    })?;
    let (_parts, body) = response.into_parts();
    Ok(body.into_reader())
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
    /// How many bytes of the stream have been read.
    json_bytes: usize,
    cancel: Cancel,
    done: bool,
}

impl HttpTurn {
    fn new(reader: ureq::BodyReader<'static>, cancel: Cancel) -> Self {
        Self {
            reader: Some(reader),
            sse: SseParser::new(),
            decoder: Decoder::new(),
            queue: VecDeque::new(),
            json_bytes: 0,
            cancel,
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
        })
        .await;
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
            // reader closes it.
            Err(error) => {
                self.done = true;
                return Err(ProviderError::Io(error.to_string()));
            }
        };
        if n == 0 {
            // The stream ended: the turn ends with it, with or without the
            // end mark.
            self.reader = None;
            let payloads = self.sse.finish()?;
            self.queue_payloads(payloads)?;
            let items = self.decoder.finish()?;
            self.queue.extend(items);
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
        let payloads = self.sse.feed(&buffer[..n])?;
        self.queue_payloads(payloads)
    }

    /// Feeds the payloads the parser handed out into the decoder and
    /// queues the pieces.
    ///
    /// # Errors
    /// `ProviderError::Decode` from the decoder.
    fn queue_payloads(&mut self, payloads: Vec<String>) -> Result<(), ProviderError> {
        for payload in payloads {
            let items = self.decoder.feed(&payload)?;
            self.queue.extend(items);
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

    #[tokio::test]
    async fn a_turn_that_ends_without_the_done_mark_ends_normally() {
        let server = FakeModelServer::start(Duration::from_secs(5)).expect("the server starts");
        server.script(ScriptedResponse {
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
}
