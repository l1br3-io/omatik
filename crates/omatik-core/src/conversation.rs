//! Messages and parts: the conversation a run carries, in memory.
//!
//! A message is a list of parts, and each part has a kind. A part of a kind
//! this build does not know is kept whole, as it came: in memory, in the
//! store and in events. Nothing in this file does I/O.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::event::{Event, Kind};

/// Whose text a message holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Text the run was given before its first turn, when there is one.
    System,
    /// The user's text.
    User,
    /// The model's text.
    Assistant,
    /// A tool's answer to the model.
    Tool,
}

/// One part of a message.
///
/// The kinds this build knows are text, a tool call the model asked for, and
/// the result of a call. Anything else reads back as [`Part::Unknown`], which
/// keeps the kind's name and the whole JSON value as it came, and writes that
/// value back unchanged, byte for byte as it arrived.
#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    /// A piece of text.
    Text {
        /// The text itself.
        text: String,
    },
    /// A tool call the model asked for.
    ToolCall {
        /// The call's id.
        call: String,
        /// The tool the model asked for.
        tool: String,
        /// The arguments the model gave the tool, as an object.
        arguments: serde_json::Map<String, Value>,
    },
    /// The result of a tool call, as the model is given it.
    ToolResult {
        /// The call's id.
        call: String,
        /// What the tool wrote.
        output: String,
        /// What the tool said went wrong, or none.
        error: Option<String>,
    },
    /// A part of a kind this build does not know. `raw` is the whole value
    /// as it came, the kind's name included in it.
    Unknown {
        /// The kind's name, as it came.
        kind: String,
        /// The whole value, as it came.
        raw: Value,
    },
}

/// Everything that can go wrong while reading a part. The text an error
/// shows names only the kind and the field; it repeats no value from the
/// part, because a part comes from the model and is untrusted.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PartError {
    /// The part is not one JSON object.
    NotAnObject,
    /// The part has no kind a reader can name.
    NoKind,
    /// A field the kind must have is missing or not the right shape.
    BadField {
        /// The kind the part names.
        kind: String,
        /// The field that is missing or unusable.
        field: &'static str,
    },
}

impl std::fmt::Display for PartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAnObject => write!(f, "a part is not one JSON object"),
            Self::NoKind => write!(f, "a part has no kind a reader can name"),
            Self::BadField { kind, field } => {
                write!(f, "a part of kind `{kind}` has no usable `{field}`")
            }
        }
    }
}

impl Part {
    /// Which kind of part this is, as its name spells it: `text`,
    /// `tool.call` or `tool.result`, or, for an unknown kind, the name as
    /// it came.
    pub fn kind(&self) -> &str {
        match self {
            Self::Text { .. } => "text",
            Self::ToolCall { .. } => "tool.call",
            Self::ToolResult { .. } => "tool.result",
            Self::Unknown { kind, .. } => kind,
        }
    }

    /// Reads a part out of its JSON value. A kind this build does not know
    /// comes back as [`Part::Unknown`], whole.
    ///
    /// # Errors
    /// When the value is not one JSON object, has no kind a reader can name,
    /// or is a known kind missing a field it must have.
    pub fn from_value(value: Value) -> Result<Self, PartError> {
        let object = value.as_object().ok_or(PartError::NotAnObject)?;
        let kind = object
            .get("kind")
            .and_then(Value::as_str)
            .ok_or(PartError::NoKind)?;
        match kind {
            "text" => {
                let text =
                    object
                        .get("text")
                        .and_then(Value::as_str)
                        .ok_or(PartError::BadField {
                            kind: kind.to_owned(),
                            field: "text",
                        })?;
                Ok(Self::Text {
                    text: text.to_owned(),
                })
            }
            "tool.call" => {
                let call = Self::string_field(object, kind, "call")?;
                let tool = Self::string_field(object, kind, "tool")?;
                let arguments = object
                    .get("arguments")
                    .and_then(Value::as_object)
                    .ok_or(PartError::BadField {
                        kind: kind.to_owned(),
                        field: "arguments",
                    })?
                    .clone();
                Ok(Self::ToolCall {
                    call,
                    tool,
                    arguments,
                })
            }
            "tool.result" => {
                let call = Self::string_field(object, kind, "call")?;
                let output = Self::string_field(object, kind, "output")?;
                let error = match object.get("error") {
                    Some(Value::Null) => None,
                    Some(value) => {
                        let text = value.as_str().ok_or(PartError::BadField {
                            kind: kind.to_owned(),
                            field: "error",
                        })?;
                        Some(text.to_owned())
                    }
                    None => {
                        return Err(PartError::BadField {
                            kind: kind.to_owned(),
                            field: "error",
                        });
                    }
                };
                Ok(Self::ToolResult {
                    call,
                    output,
                    error,
                })
            }
            other => Ok(Self::Unknown {
                kind: other.to_owned(),
                raw: value,
            }),
        }
    }

    /// A string field a known kind must have, or the error that names it.
    fn string_field(
        object: &serde_json::Map<String, Value>,
        kind: &str,
        field: &'static str,
    ) -> Result<String, PartError> {
        object
            .get(field)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| PartError::BadField {
                kind: kind.to_owned(),
                field,
            })
    }
}

impl Serialize for Part {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Text { text } => {
                serde_json::json!({ "kind": "text", "text": text }).serialize(serializer)
            }
            Self::ToolCall {
                call,
                tool,
                arguments,
            } => serde_json::json!({
                "kind": "tool.call",
                "call": call,
                "tool": tool,
                "arguments": arguments,
            })
            .serialize(serializer),
            Self::ToolResult {
                call,
                output,
                error,
            } => serde_json::json!({
                "kind": "tool.result",
                "call": call,
                "output": output,
                "error": error,
            })
            .serialize(serializer),
            // An unknown kind writes the whole value it came as, unchanged.
            Self::Unknown { raw, .. } => raw.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for Part {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Self::from_value(value).map_err(serde::de::Error::custom)
    }
}

/// One message of a conversation: whose it is, and its parts in the order
/// they were said.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// Whose text this is.
    pub role: Role,
    /// The message's parts, in order.
    pub parts: Vec<Part>,
}

/// Everything that can go wrong while reading a conversation back out of
/// a run's events.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ConversationError {
    /// A tool call came before any message of the model: the events do not
    /// hold a conversation, or this build cannot read the shape they hold.
    #[error("a tool call came before any message of the model")]
    CallWithoutMessage,
}

/// Reads a run's events back into the conversation they hold: prompts,
/// completed messages, tool calls, and their results or denials. A denial
/// reads back as the denial the model was given. A call that has neither
/// a result nor a denial reads back with a result that says the run
/// ended before the call had one and that it may have run in part, so
/// the model looks before it tries the call again: the history never
/// holds a call without its answer, and a real endpoint can refuse one
/// that does. The pieces of text (`message.delta`) are not needed for
/// it; the completed text is.
///
/// # Errors
/// When the events do not hold a conversation this build can read.
pub fn from_events(events: &[Event]) -> Result<Vec<Message>, ConversationError> {
    let mut conversation: Vec<Message> = Vec::new();
    // The calls, in the order they were asked for, and the ones that
    // already carry an answer in the conversation.
    let mut calls: Vec<String> = Vec::new();
    let mut answered: std::collections::HashSet<String> = std::collections::HashSet::new();
    for event in events {
        match event.kind() {
            Kind::Prompt(fields) => match fields.role {
                crate::event::Role::User => {
                    conversation.push(Message {
                        role: Role::User,
                        parts: vec![Part::Text {
                            text: fields.text.clone(),
                        }],
                    });
                }
                // The system text is asked of the instructions again on
                // every run; it is not part of the stored conversation.
                crate::event::Role::System => {}
            },
            Kind::MessageCompleted(fields) => {
                let mut parts = Vec::new();
                if !fields.text.is_empty() {
                    parts.push(Part::Text {
                        text: fields.text.clone(),
                    });
                }
                conversation.push(Message {
                    role: Role::Assistant,
                    parts,
                });
            }
            Kind::ToolCall(fields) => {
                calls.push(fields.call.clone());
                let Some(message) = conversation.last_mut() else {
                    return Err(ConversationError::CallWithoutMessage);
                };
                if message.role != Role::Assistant {
                    return Err(ConversationError::CallWithoutMessage);
                }
                message.parts.push(Part::ToolCall {
                    call: fields.call.clone(),
                    tool: fields.tool.clone(),
                    arguments: fields.arguments.clone(),
                });
            }
            Kind::ToolResult(fields) => {
                answered.insert(fields.call.clone());
                conversation.push(Message {
                    role: Role::Tool,
                    parts: vec![Part::ToolResult {
                        call: fields.call.clone(),
                        output: fields.output.clone(),
                        error: fields.error.clone(),
                    }],
                });
            }
            Kind::ToolDenied(fields) => {
                answered.insert(fields.call.clone());
                conversation.push(Message {
                    role: Role::Tool,
                    parts: vec![Part::ToolResult {
                        call: fields.call.clone(),
                        output: fields.reason.clone(),
                        error: None,
                    }],
                });
            }
            // The other kinds carry no conversation: the question of a
            // permission, the token figures, the hooks, the errors, the
            // run's own ends, and the kinds this build does not know.
            _ => {}
        }
    }
    // A call the run stopped or failed on has no result in the events,
    // and a real endpoint can refuse a history that holds a call
    // without its answer. The call may have run in part, so the
    // message tells the model to look before it tries again.
    for call in &calls {
        if answered.contains(call) {
            continue;
        }
        answered.insert(call.clone());
        conversation.push(Message {
            role: Role::Tool,
            parts: vec![Part::ToolResult {
                call: call.clone(),
                output: "the run ended before this call had a result: it may have run in part, \
                     so look at what it did before you try it again"
                    .to_owned(),
                error: None,
            }],
        });
    }
    Ok(conversation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{
        AllowedBy, DeniedBy, MessageCompleted, Prompt, RunStarted, ToolCall, ToolDenied, ToolResult,
    };

    /// A kind this build does not know: a future image part. Its object
    /// holds its keys out of alphabetical order, to show that the order it
    /// came in is the order it keeps.
    fn unknown_part() -> Part {
        let raw: Value =
            serde_json::from_str(r#"{"kind":"future.image","note":{"b":1,"a":2},"url":"x"}"#)
                .unwrap();
        Part::Unknown {
            kind: "future.image".to_owned(),
            raw,
        }
    }

    fn tool_call_part() -> Part {
        Part::ToolCall {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            arguments: [("command".to_owned(), Value::from("cargo test"))]
                .into_iter()
                .collect(),
        }
    }

    fn tool_result_part() -> Part {
        Part::ToolResult {
            call: "call_1".to_owned(),
            output: "test result: ok. 5 passed".to_owned(),
            error: None,
        }
    }

    /// A message holds its parts in the order they were said.
    #[test]
    fn a_message_holds_its_parts_in_order() {
        let message = Message {
            role: Role::Assistant,
            parts: vec![
                Part::Text {
                    text: "Running the tests.".to_owned(),
                },
                tool_call_part(),
                tool_result_part(),
                unknown_part(),
            ],
        };
        assert_eq!(message.role, Role::Assistant);
        assert!(matches!(message.parts.first(), Some(Part::Text { .. })));
        assert!(matches!(message.parts.get(1), Some(Part::ToolCall { .. })));
        assert!(matches!(
            message.parts.get(2),
            Some(Part::ToolResult { .. })
        ));
        assert!(matches!(message.parts.get(3), Some(Part::Unknown { .. })));
    }

    /// Each part tells its kind: the two fixed names of the tools, `text`,
    /// or, for an unknown kind, the name as it came.
    #[test]
    fn each_part_tells_its_kind() {
        assert_eq!(
            Part::Text {
                text: String::new()
            }
            .kind(),
            "text"
        );
        assert_eq!(tool_call_part().kind(), "tool.call");
        assert_eq!(tool_result_part().kind(), "tool.result");
        assert_eq!(unknown_part().kind(), "future.image");
    }

    /// An unknown part, changed to JSON and back, is equal to what it was,
    /// raw value included, keys in the order they came.
    #[test]
    fn an_unknown_part_round_trips_through_json_raw_value_included() {
        let part = unknown_part();
        let Part::Unknown { kind, raw } = &part else {
            panic!("the fixture is an unknown part")
        };
        let written = serde_json::to_value(&part).unwrap();
        let read_back: Part = serde_json::from_value(written.clone()).unwrap();
        assert_eq!(read_back, part);
        assert_eq!(written, *raw);
        assert_eq!(
            read_back,
            Part::Unknown {
                kind: kind.clone(),
                raw: raw.clone()
            }
        );

        let through_text: Part =
            serde_json::from_str(&serde_json::to_string(&part).unwrap()).unwrap();
        assert_eq!(through_text, part);
    }

    /// The parts this build knows round trip through JSON too, an error on
    /// a result included.
    #[test]
    fn the_known_parts_round_trip_through_json() {
        let text = Part::Text {
            text: "line one\n\"quoted\"".to_owned(),
        };
        assert_eq!(
            serde_json::from_value::<Part>(serde_json::to_value(&text).unwrap()).unwrap(),
            text
        );

        let call = tool_call_part();
        assert_eq!(
            serde_json::from_value::<Part>(serde_json::to_value(&call).unwrap()).unwrap(),
            call
        );

        let result = Part::ToolResult {
            call: "call_2".to_owned(),
            output: String::new(),
            error: Some("one test failed".to_owned()),
        };
        assert_eq!(
            serde_json::from_value::<Part>(serde_json::to_value(&result).unwrap()).unwrap(),
            result
        );
    }

    /// A message with its role round trips through JSON: the role as its
    /// lowercase word, the parts in order.
    #[test]
    fn a_message_round_trips_through_json() {
        let message = Message {
            role: Role::User,
            parts: vec![Part::Text {
                text: "Fix the failing test".to_owned(),
            }],
        };
        let written = serde_json::to_value(&message).unwrap();
        assert_eq!(written.get("role").and_then(Value::as_str), Some("user"));
        assert_eq!(serde_json::from_value::<Message>(written).unwrap(), message);
    }

    /// Events with a system prompt read back with no system message: the
    /// system text is asked of the instructions again on every run, and it
    /// is not part of the stored conversation.
    #[test]
    fn a_system_prompt_is_not_read_back_into_the_conversation() {
        let run = "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b";
        let at = 1_765_300_000_000;
        let events = vec![
            Event::new(
                run,
                1,
                at,
                Kind::RunStarted(RunStarted {
                    cwd: "/home/me/app".to_owned(),
                    model: "qwen3:8b".to_owned(),
                    resumed: None,
                }),
            ),
            Event::new(
                run,
                2,
                at,
                Kind::Prompt(Prompt {
                    role: crate::event::Role::System,
                    text: "You fix tests.".to_owned(),
                }),
            ),
            Event::new(
                run,
                3,
                at,
                Kind::Prompt(Prompt {
                    role: crate::event::Role::User,
                    text: "Fix the failing test".to_owned(),
                }),
            ),
            Event::new(
                run,
                4,
                at,
                Kind::MessageCompleted(MessageCompleted {
                    text: "All five tests pass now.".to_owned(),
                }),
            ),
        ];
        let read_back = from_events(&events).expect("the events hold a conversation");
        assert_eq!(
            read_back,
            vec![
                Message {
                    role: Role::User,
                    parts: vec![Part::Text {
                        text: "Fix the failing test".to_owned(),
                    }],
                },
                Message {
                    role: Role::Assistant,
                    parts: vec![Part::Text {
                        text: "All five tests pass now.".to_owned(),
                    }],
                },
            ]
        );
    }

    /// The events of a turn that asked for calls: the user's prompt, the
    /// model's completed text, and the calls.
    fn a_prompt_a_text_and_calls(calls: &[&str]) -> Vec<Event> {
        let run = "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b";
        let at = 1_765_300_000_000;
        let mut events = vec![
            Event::new(
                run,
                1,
                at,
                Kind::Prompt(Prompt {
                    role: crate::event::Role::User,
                    text: "Clean the build.".to_owned(),
                }),
            ),
            Event::new(
                run,
                2,
                at,
                Kind::MessageCompleted(MessageCompleted {
                    text: "I will remove it.".to_owned(),
                }),
            ),
        ];
        let mut seq = 2_u64;
        for call in calls {
            seq = seq.saturating_add(1);
            events.push(Event::new(
                run,
                seq,
                at,
                Kind::ToolCall(ToolCall {
                    call: (*call).to_owned(),
                    tool: "shell".to_owned(),
                    arguments: [("command".to_owned(), Value::from("rm -rf build"))]
                        .into_iter()
                        .collect(),
                }),
            ));
        }
        events
    }

    /// A call whose run ended before anything came of it reads back with
    /// a tool message that says the run ended and the call may have run
    /// in part, so the model looks before it tries the call again. No
    /// error is named.
    #[test]
    fn a_call_with_nothing_after_it_gets_the_run_ended_result() {
        let events = a_prompt_a_text_and_calls(&["call_1"]);
        let conversation = from_events(&events).expect("the events hold a conversation");

        let last = conversation.last().expect("the call's message");
        let Message { role, parts } = last;
        assert_eq!(*role, Role::Tool);
        match parts.first() {
            Some(Part::ToolResult {
                call,
                output,
                error,
            }) => {
                assert_eq!(call, "call_1");
                assert_eq!(error, &None, "no error is named");
                assert!(
                    output.contains("ended") && output.contains("may have run in part"),
                    "says the run ended and the call may have run: {output:?}"
                );
                assert!(
                    output.contains("look"),
                    "tells the model to look first: {output:?}"
                );
            }
            other => panic!("the call's message is {other:?}"),
        }
    }

    /// A call that has its result reads back as it always did: nothing
    /// is added for it.
    #[test]
    fn a_call_with_its_result_gets_no_extra_message() {
        let mut events = a_prompt_a_text_and_calls(&["call_1"]);
        events.push(Event::new(
            "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b",
            4,
            1_765_300_000_000,
            Kind::ToolResult(ToolResult {
                call: "call_1".to_owned(),
                tool: "shell".to_owned(),
                output: "removed".to_owned(),
                error: None,
                duration_ms: 12,
                truncated: false,
                allowed_by: AllowedBy::Rule,
            }),
        ));
        let conversation = from_events(&events).expect("the events hold a conversation");

        assert_eq!(conversation.len(), 3, "no message is added for the call");
        let last = conversation.last().expect("the result's message");
        let Message { role, parts } = last;
        assert_eq!(*role, Role::Tool);
        assert_eq!(
            parts.first(),
            Some(&Part::ToolResult {
                call: "call_1".to_owned(),
                output: "removed".to_owned(),
                error: None,
            }),
            "the result as it was"
        );
    }

    /// Two calls of one turn, one answered and one not: only the
    /// unanswered one gets the message that the run ended, at the end of
    /// the conversation, after the answered one's result.
    #[test]
    fn of_two_calls_only_the_unanswered_one_gets_the_run_ended_result() {
        let mut events = a_prompt_a_text_and_calls(&["call_1", "call_2"]);
        events.push(Event::new(
            "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b",
            5,
            1_765_300_000_000,
            Kind::ToolResult(ToolResult {
                call: "call_1".to_owned(),
                tool: "shell".to_owned(),
                output: "removed".to_owned(),
                error: None,
                duration_ms: 12,
                truncated: false,
                allowed_by: AllowedBy::Rule,
            }),
        ));
        let conversation = from_events(&events).expect("the events hold a conversation");

        assert_eq!(
            conversation.len(),
            4,
            "user, assistant, result, placeholder"
        );
        let fourth = conversation.get(3).expect("the placeholder's message");
        let Message { role, parts } = fourth;
        assert_eq!(*role, Role::Tool);
        match parts.first() {
            Some(Part::ToolResult { call, output, .. }) => {
                assert_eq!(call, "call_2", "the unanswered call");
                assert!(
                    output.contains("ended"),
                    "the run-ended message: {output:?}"
                );
            }
            other => panic!("the fourth message is {other:?}"),
        }
        let third = conversation.get(2).expect("the result's message");
        assert_eq!(
            third.parts.first(),
            Some(&Part::ToolResult {
                call: "call_1".to_owned(),
                output: "removed".to_owned(),
                error: None,
            }),
            "the answered call keeps its result, and nothing is added for it"
        );
    }

    /// A denied call reads back with the reason the model was given in
    /// the run, and nothing is added for it: the denial is the answer.
    #[test]
    fn a_denied_call_reads_back_with_its_reason_and_nothing_more() {
        let mut events = a_prompt_a_text_and_calls(&["call_1"]);
        events.push(Event::new(
            "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b",
            4,
            1_765_300_000_000,
            Kind::ToolDenied(ToolDenied {
                call: "call_1".to_owned(),
                tool: "shell".to_owned(),
                by: DeniedBy::Ask,
                reason: "nobody is there to answer".to_owned(),
            }),
        ));
        let conversation = from_events(&events).expect("the events hold a conversation");

        assert_eq!(conversation.len(), 3, "no message is added for the call");
        let last = conversation.last().expect("the denial's message");
        let Message { role, parts } = last;
        assert_eq!(*role, Role::Tool);
        assert_eq!(
            parts.first(),
            Some(&Part::ToolResult {
                call: "call_1".to_owned(),
                output: "nobody is there to answer".to_owned(),
                error: None,
            }),
            "the denial is the result the model was given"
        );
    }

    /// A part that is not one JSON object is an error.
    #[test]
    fn a_part_that_is_not_an_object_is_an_error() {
        assert!(matches!(
            Part::from_value(Value::from(5)),
            Err(PartError::NotAnObject)
        ));
    }

    /// A part with no kind a reader can name is an error.
    #[test]
    fn a_part_without_a_kind_is_an_error() {
        let no_kind: Value = serde_json::from_str(r#"{"note":"x"}"#).unwrap();
        assert!(matches!(Part::from_value(no_kind), Err(PartError::NoKind)));
    }

    /// A field a known kind must have, missing or of the wrong shape, is an
    /// error that names the kind and the field.
    #[test]
    fn a_known_kind_without_its_field_is_an_error() {
        let no_text: Value = serde_json::from_str(r#"{"kind":"text"}"#).unwrap();
        match Part::from_value(no_text) {
            Err(PartError::BadField { kind, field }) => {
                assert_eq!(kind, "text");
                assert_eq!(field, "text");
            }
            other => panic!("text without text read as {other:?}"),
        }

        let no_arguments: Value =
            serde_json::from_str(r#"{"kind":"tool.call","call":"c","tool":"shell"}"#).unwrap();
        match Part::from_value(no_arguments) {
            Err(PartError::BadField { kind, field }) => {
                assert_eq!(kind, "tool.call");
                assert_eq!(field, "arguments");
            }
            other => panic!("tool.call without arguments read as {other:?}"),
        }

        let error_not_a_string: Value =
            serde_json::from_str(r#"{"kind":"tool.result","call":"c","output":"o","error":5}"#)
                .unwrap();
        match Part::from_value(error_not_a_string) {
            Err(PartError::BadField { kind, field }) => {
                assert_eq!(kind, "tool.result");
                assert_eq!(field, "error");
            }
            other => panic!("tool.result with a numeric error read as {other:?}"),
        }
    }
}
