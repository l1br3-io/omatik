//! From the server's chunks to the core's pieces.
//!
//! A chunk of the stream is one JSON object with a `delta` inside. Text
//! comes out as it arrives. The pieces of one tool call arrive a bit at a
//! time under an `index` and are joined here; the whole calls come out at
//! the end of the stream, each with its arguments parsed as one JSON
//! object. Usage comes when the server sends it, and is absent otherwise.
//! When usage is asked for, OpenAI's stream carries `"usage": null` in
//! every chunk but the last, and the last carries the figures with an
//! empty choices array: a usage of null, and a usage object holding none
//! of the three figures, are both the same as no usage.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::collections::BTreeMap;

use omatik_core::prelude::{CallRequest, TurnItem};

use crate::ProviderError;

/// The end mark the stream's last line carries.
const DONE_MARK: &str = "[DONE]";

/// The pieces of one tool call, joined until the call is whole.
#[derive(Debug, Default)]
struct PartialCall {
    /// The id the model gave, when a piece carried one.
    id: Option<String>,
    /// The tool's name, when a piece carried it.
    tool: Option<String>,
    /// The argument pieces, joined in the order they came.
    arguments: String,
}

/// Turns the server's JSON chunks into the core's pieces, one feed at a
/// time.
#[derive(Debug, Default)]
pub struct Decoder {
    /// The calls being joined, by their index in the stream.
    calls: BTreeMap<u64, PartialCall>,
}

impl Decoder {
    /// A decoder with nothing read yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one chunk and returns the pieces it completed. Text comes out
    /// as it arrives; usage when the chunk carries it; a tool call waits
    /// for the end of the stream, where every open call comes out whole.
    ///
    /// # Errors
    /// `ProviderError::Decode` when the chunk is not one JSON object, it
    /// carries an error and no choices, a tool call piece is not usable,
    /// or the usage figures are not there.
    pub fn feed(&mut self, payload: &str) -> Result<Vec<TurnItem>, ProviderError> {
        if payload == DONE_MARK {
            return Ok(Vec::new());
        }
        let value: serde_json::Value = serde_json::from_str(payload).map_err(|error| {
            ProviderError::Decode(format!("a chunk is not one JSON object: {error}"))
        })?;
        // A payload that is one JSON object carrying an error and no
        // choices is the endpoint failing inside its stream of 200. The
        // pieces before it stand; the turn ends with the error. A chunk
        // that carries an error and choices too is read as a normal
        // chunk and its error is dropped: OpenAI does not send that
        // shape.
        if value.get("error").is_some() && value.get("choices").is_none() {
            let reported = value
                .get("error")
                .and_then(|error| error.get("message"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("no message given");
            return Err(ProviderError::Decode(format!(
                "the endpoint reported an error inside the stream: {:.200}",
                reported
            )));
        }
        let delta = value
            .get("choices")
            .and_then(serde_json::Value::as_array)
            .and_then(|choices| choices.first())
            .and_then(|choice| choice.get("delta"));

        let mut items = Vec::new();
        if let Some(text) = delta
            .and_then(|delta| delta.get("content"))
            .and_then(serde_json::Value::as_str)
        {
            // An empty piece carries nothing; there is no piece to hand over.
            if !text.is_empty() {
                items.push(TurnItem::Text {
                    text: text.to_owned(),
                });
            }
        }
        if let Some(pieces) = delta
            .and_then(|delta| delta.get("tool_calls"))
            .and_then(serde_json::Value::as_array)
        {
            for piece in pieces {
                self.join_piece(piece)?;
            }
        }
        if let Some(usage) = value.get("usage") {
            match usage.as_object() {
                Some(usage) => {
                    // An object holding none of the three figures is the
                    // same as no usage; some of them and not all stays an
                    // error in `usage_item`.
                    let carries_a_figure = ["prompt_tokens", "completion_tokens", "total_tokens"]
                        .iter()
                        .any(|name| {
                            usage
                                .get(*name)
                                .and_then(serde_json::Value::as_u64)
                                .is_some()
                        });
                    if carries_a_figure {
                        items.push(usage_item(usage)?);
                    }
                }
                None if usage.is_null() => {
                    // OpenAI's stream carries `"usage": null` in every
                    // chunk but the last: null is the same as no usage.
                }
                None => {
                    return Err(ProviderError::Decode(
                        "the usage is not one JSON object".to_owned(),
                    ));
                }
            }
        }
        Ok(items)
    }

    /// The stream ended: every call that was being joined comes out whole,
    /// in index order, and the decoder is left empty.
    ///
    /// # Errors
    /// `ProviderError::Decode` when a joined call has no name, or its
    /// arguments do not join into one JSON object.
    pub fn finish(&mut self) -> Result<Vec<TurnItem>, ProviderError> {
        let calls = std::mem::take(&mut self.calls);
        let mut items = Vec::new();
        for (index, partial) in calls {
            let tool = partial.tool.ok_or_else(|| {
                ProviderError::Decode("a tool call came through with no name".to_owned())
            })?;
            let arguments: serde_json::Map<String, serde_json::Value> =
                if partial.arguments.is_empty() {
                    serde_json::Map::new()
                } else {
                    serde_json::from_str(&partial.arguments).map_err(|error| {
                        ProviderError::Decode(format!(
                            "a tool call's arguments are not one JSON object: {error}; \
                             it came as {:.200}",
                            partial.arguments
                        ))
                    })?
                };
            let call = partial.id.unwrap_or_else(|| format!("call_{index}"));
            items.push(TurnItem::ToolCall(CallRequest {
                call,
                tool,
                arguments,
            }));
        }
        Ok(items)
    }

    /// Joins one piece of a tool call into the call its `index` names.
    ///
    /// # Errors
    /// `ProviderError::Decode` when the piece is not one JSON object or
    /// has no index, or a field it carries is of the wrong shape.
    fn join_piece(&mut self, piece: &serde_json::Value) -> Result<(), ProviderError> {
        let object = piece.as_object().ok_or_else(|| {
            ProviderError::Decode("a tool call piece is not one JSON object".to_owned())
        })?;
        let index = object
            .get("index")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| ProviderError::Decode("a tool call piece has no index".to_owned()))?;
        let partial = self.calls.entry(index).or_default();
        if let Some(id) = object.get("id").and_then(serde_json::Value::as_str) {
            partial.id = Some(id.to_owned());
        }
        if let Some(name) = object
            .get("function")
            .and_then(|function| function.get("name"))
            .and_then(serde_json::Value::as_str)
        {
            partial.tool = Some(name.to_owned());
        }
        if let Some(arguments) = object
            .get("function")
            .and_then(|function| function.get("arguments"))
            .and_then(serde_json::Value::as_str)
        {
            partial.arguments.push_str(arguments);
        }
        Ok(())
    }
}

/// The usage figures as the core carries them. There is no price list in
/// this build, so the cost is always none.
///
/// # Errors
/// `ProviderError::Decode` when a figure is missing or not a number.
fn usage_item(
    usage: &serde_json::Map<String, serde_json::Value>,
) -> Result<TurnItem, ProviderError> {
    let figure = |name: &str| -> Result<u64, ProviderError> {
        usage
            .get(name)
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| ProviderError::Decode(format!("the usage has no usable `{name}`")))
    };
    Ok(TurnItem::Usage {
        input: figure("prompt_tokens")?,
        output: figure("completion_tokens")?,
        total: figure("total_tokens")?,
        cost_micros: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use omatik_core::prelude::TurnItem;

    /// Feeds every chunk through one decoder, then the end, and collects
    /// all the pieces.
    fn decode_all(chunks: &[&str]) -> Result<Vec<TurnItem>, ProviderError> {
        let mut decoder = Decoder::new();
        let mut items = Vec::new();
        for chunk in chunks {
            items.extend(decoder.feed(chunk)?);
        }
        items.extend(decoder.finish()?);
        Ok(items)
    }

    /// A tool call split over five chunks: its id and name first, then its
    /// arguments a bit at a time.
    #[test]
    fn a_tool_call_over_five_chunks_comes_out_as_one_whole_call() {
        let items = decode_all(&[
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"shell","arguments":"{\"co"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"mma"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"nd"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\":\"ca"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"rgo test\"}"}}]}}]}"#,
        ])
        .expect("the chunks hold one call");
        assert_eq!(
            items,
            vec![TurnItem::ToolCall(omatik_core::prelude::CallRequest {
                call: "call_1".to_owned(),
                tool: "shell".to_owned(),
                arguments: [("command".to_owned(), serde_json::json!("cargo test"))]
                    .into_iter()
                    .collect(),
            })]
        );
    }

    #[test]
    fn two_calls_in_one_turn_come_out_as_two_each_whole() {
        let items = decode_all(&[
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","function":{"name":"shell","arguments":"{}"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"call_b","function":{"name":"read","arguments":"{\"path\":\"a\"}"}}]}}]}"#,
        ])
        .expect("the chunks hold two calls");
        let [first, second] = &items[..] else {
            panic!("two calls came out: {items:?}");
        };
        assert_eq!(
            first,
            &TurnItem::ToolCall(omatik_core::prelude::CallRequest {
                call: "call_a".to_owned(),
                tool: "shell".to_owned(),
                arguments: serde_json::Map::new(),
            })
        );
        assert_eq!(
            second,
            &TurnItem::ToolCall(omatik_core::prelude::CallRequest {
                call: "call_b".to_owned(),
                tool: "read".to_owned(),
                arguments: [("path".to_owned(), serde_json::json!("a"))]
                    .into_iter()
                    .collect(),
            })
        );
    }

    #[test]
    fn arguments_that_are_not_json_after_joining_are_decode() {
        let error = decode_all(&[
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"shell","arguments":"{\"command\":"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"not json}"}}]}}]}"#,
        ])
        .expect_err("arguments that are not one object are an error");
        assert!(
            matches!(error, ProviderError::Decode(_)),
            "read as {error:?}"
        );
    }

    #[test]
    fn text_comes_out_as_it_arrives_and_a_call_at_the_end() {
        let items = decode_all(&[
            r#"{"choices":[{"delta":{"content":"Hel"}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"shell","arguments":"{}"}}]}}]}"#,
            r#"{"choices":[{"delta":{"content":"lo"}}]}"#,
        ])
        .expect("the chunks hold text and a call");
        assert_eq!(
            items,
            vec![
                TurnItem::Text {
                    text: "Hel".to_owned()
                },
                TurnItem::Text {
                    text: "lo".to_owned()
                },
                TurnItem::ToolCall(omatik_core::prelude::CallRequest {
                    call: "call_1".to_owned(),
                    tool: "shell".to_owned(),
                    arguments: serde_json::Map::new(),
                }),
            ]
        );
    }

    #[test]
    fn usage_comes_when_the_server_sends_it_and_not_otherwise() {
        let with_usage = decode_all(&[
            r#"{"choices":[{"delta":{"content":"hi"}}]}"#,
            r#"{"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}"#,
        ])
        .expect("the chunks hold text and usage");
        assert_eq!(
            with_usage,
            vec![
                TurnItem::Text {
                    text: "hi".to_owned()
                },
                TurnItem::Usage {
                    input: 10,
                    output: 5,
                    total: 15,
                    cost_micros: None,
                },
            ]
        );

        let without_usage = decode_all(&[r#"{"choices":[{"delta":{"content":"hi"}}]}"#])
            .expect("the chunk holds text alone");
        assert_eq!(
            without_usage,
            vec![TurnItem::Text {
                text: "hi".to_owned()
            }]
        );
    }

    /// A `usage` of null, as OpenAI's stream carries in every chunk but
    /// the last, is the same as no usage.
    #[test]
    fn a_usage_of_null_is_no_usage() {
        let items = decode_all(&[
            r#"{"choices":[{"delta":{"content":"hi"}}],"usage":null}"#,
            r#"{"choices":[],"usage":null}"#,
        ])
        .expect("null usage carries no error");
        assert_eq!(
            items,
            vec![TurnItem::Text {
                text: "hi".to_owned()
            }]
        );
    }

    /// A usage object holding none of the three figures is the same as no
    /// usage: no usage came.
    #[test]
    fn a_usage_object_with_no_figures_is_no_usage() {
        let items = decode_all(&[
            r#"{"choices":[{"delta":{"content":"hi"}}]}"#,
            r#"{"choices":[],"usage":{}}"#,
        ])
        .expect("an empty usage object carries no error");
        assert_eq!(
            items,
            vec![TurnItem::Text {
                text: "hi".to_owned()
            }]
        );
    }

    /// A usage object with some of the figures and not all stays an error.
    #[test]
    fn a_usage_with_some_figures_and_not_all_stays_an_error() {
        let error = decode_all(&[r#"{"choices":[],"usage":{"prompt_tokens":10}}"#])
            .expect_err("a partial usage is an error");
        assert!(
            matches!(error, ProviderError::Decode(_)),
            "read as {error:?}"
        );
    }

    /// A payload that is a JSON object carrying an error and no choices
    /// is a Decode error naming the server's message.
    #[test]
    fn an_error_payload_inside_a_stream_is_decode_naming_the_message() {
        let error = decode_all(&[
            r#"{"choices":[{"delta":{"content":"so far"}}]}"#,
            r#"{"error":{"message":"the model is loading","type":"server_error","code":null}}"#,
        ])
        .expect_err("an error payload is an error");
        let ProviderError::Decode(message) = error else {
            panic!("read as a decode error");
        };
        assert!(
            message.contains("the model is loading"),
            "names the server's message: {message}"
        );
    }

    /// A chunk that carries an error and choices too is read as a normal
    /// chunk: OpenAI does not send that shape, and the error field of a
    /// normal chunk is dropped with the rest of what this crate does not
    /// read.
    #[test]
    fn a_chunk_with_an_error_and_choices_is_read_as_a_normal_chunk() {
        let items = decode_all(&[
            r#"{"error":{"message":"not an error for this crate"},"choices":[{"delta":{"content":"hi"}}]}"#,
        ])
        .expect("a chunk with an error and choices is a normal chunk");
        assert_eq!(
            items,
            vec![TurnItem::Text {
                text: "hi".to_owned()
            }]
        );
    }

    #[test]
    fn the_done_mark_and_empty_text_pieces_carry_nothing() {
        let items = decode_all(&["[DONE]", r#"{"choices":[{"delta":{"content":""}}]}"#])
            .expect("nothing in either");
        assert_eq!(items, Vec::<TurnItem>::new());
    }

    /// A tool call that carries no name is a Decode error that says what
    /// came.
    #[test]
    fn a_tool_call_with_no_name_is_decode() {
        let error = decode_all(&[r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"arguments":"{}"}}]}}]}"#])
            .expect_err("a call with no name is an error");
        let ProviderError::Decode(message) = error else {
            panic!("read as a decode error");
        };
        assert!(message.contains("no name"), "says what came: {message}");
    }

    /// A call piece that carries no index is a Decode error that says
    /// what came.
    #[test]
    fn a_call_piece_with_no_index_is_decode() {
        let error = decode_all(&[r#"{"choices":[{"delta":{"tool_calls":[{"id":"call_1","function":{"name":"shell","arguments":"{}"}}]}}]}"#])
            .expect_err("a piece with no index is an error");
        let ProviderError::Decode(message) = error else {
            panic!("read as a decode error");
        };
        assert!(message.contains("no index"), "says what came: {message}");
    }

    #[test]
    fn a_call_whose_pieces_have_no_id_gets_one_made_up() {
        let items = decode_all(&[r#"{"choices":[{"delta":{"tool_calls":[{"index":2,"function":{"name":"shell","arguments":"{}"}}]}}]}"#])
            .expect("the chunk holds a call without an id");
        assert_eq!(
            items,
            vec![TurnItem::ToolCall(omatik_core::prelude::CallRequest {
                call: "call_2".to_owned(),
                tool: "shell".to_owned(),
                arguments: serde_json::Map::new(),
            })]
        );
    }
}
