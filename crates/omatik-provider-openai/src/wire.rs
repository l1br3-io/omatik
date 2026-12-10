//! The JSON shapes sent and received.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use omatik_core::conversation::{Message, Part, Role};
use omatik_core::prelude::ToolSpec;

/// The JSON body of one request: the model, the conversation as messages,
/// the tools with `tool_choice: "auto"` when there are tools, and the
/// fixed fields `stream: true` and `stream_options` with `include_usage`
/// on. `tool_choice` picks among `tools`, so it goes out only with them.
///
/// A part of a kind this build does not know is left out of the messages:
/// no endpoint can read it. It stays in the conversation, which is the
/// host's to keep.
pub fn request(model: &str, conversation: &[Message], tools: &[ToolSpec]) -> String {
    let mut body = serde_json::Map::new();
    body.insert("model".to_owned(), serde_json::Value::from(model));
    body.insert("messages".to_owned(), messages(conversation));
    if !tools.is_empty() {
        let listed: Vec<serde_json::Value> = tools.iter().map(tool).collect();
        body.insert("tools".to_owned(), serde_json::Value::from(listed));
        body.insert("tool_choice".to_owned(), serde_json::Value::from("auto"));
    }
    body.insert("stream".to_owned(), serde_json::Value::from(true));
    body.insert(
        "stream_options".to_owned(),
        serde_json::json!({ "include_usage": true }),
    );
    serde_json::Value::Object(body).to_string()
}

/// The conversation as `messages`, each role its own shape. A tool call
/// sits on the assistant message that asked for it; each tool result is
/// one `tool` message.
fn messages(conversation: &[Message]) -> serde_json::Value {
    let mut messages: Vec<serde_json::Value> = Vec::new();
    for message in conversation {
        match message.role {
            Role::System | Role::User => {
                messages.push(serde_json::json!({
                    "role": role_name(message.role),
                    "content": text_of(message),
                }));
            }
            Role::Assistant => {
                let text = text_of(message);
                let mut object = serde_json::Map::new();
                object.insert("role".to_owned(), serde_json::Value::from("assistant"));
                object.insert(
                    "content".to_owned(),
                    if text.is_empty() {
                        serde_json::Value::Null
                    } else {
                        serde_json::Value::from(text)
                    },
                );
                let calls: Vec<serde_json::Value> =
                    message.parts.iter().filter_map(tool_call).collect();
                if !calls.is_empty() {
                    object.insert("tool_calls".to_owned(), serde_json::Value::from(calls));
                }
                messages.push(serde_json::Value::Object(object));
            }
            Role::Tool => {
                for part in &message.parts {
                    let Part::ToolResult {
                        call,
                        output,
                        error,
                    } = part
                    else {
                        continue;
                    };
                    // A result that failed tells the model both: what the
                    // tool wrote, and what went wrong.
                    let content = match error {
                        Some(error) => format!("{output}\nerror: {error}"),
                        None => output.clone(),
                    };
                    messages.push(serde_json::json!({
                        "role": "tool",
                        "tool_call_id": call,
                        "content": content,
                    }));
                }
            }
        }
    }
    serde_json::Value::from(messages)
}

/// The message's text parts, joined over a newline.
fn text_of(message: &Message) -> String {
    let texts: Vec<&str> = message
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    texts.join("\n")
}

/// One tool call as the wire carries it: the arguments one string of JSON.
fn tool_call(part: &Part) -> Option<serde_json::Value> {
    match part {
        Part::ToolCall {
            call,
            tool,
            arguments,
        } => {
            let arguments =
                serde_json::to_string(arguments).expect("an object of JSON values serializes");
            Some(serde_json::json!({
                "id": call,
                "type": "function",
                "function": {
                    "name": tool,
                    "arguments": arguments,
                },
            }))
        }
        _ => None,
    }
}

/// One tool spec as the wire carries it. `read_only` stays home: it is
/// this run's policy flag, not the model's business.
fn tool(spec: &ToolSpec) -> serde_json::Value {
    serde_json::json!({
        "type": "function",
        "function": {
            "name": spec.name,
            "description": spec.description,
            "parameters": spec.schema,
        },
    })
}

/// The role as the wire spells it.
fn role_name(role: Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use omatik_core::conversation::{Message, Part, Role};
    use omatik_core::prelude::ToolSpec;

    /// One tool spec, as a run hands it over.
    fn a_shell_spec() -> ToolSpec {
        ToolSpec {
            name: "shell".to_owned(),
            description: "Run a shell command.".to_owned(),
            schema: serde_json::json!({
                "type": "object",
                "properties": { "command": { "type": "string" } },
            }),
            read_only: false,
        }
    }

    /// A conversation with system text, user text, one tool call and its
    /// result.
    fn a_full_conversation() -> Vec<Message> {
        vec![
            Message {
                role: Role::System,
                parts: vec![Part::Text {
                    text: "You fix tests.".to_owned(),
                }],
            },
            Message {
                role: Role::User,
                parts: vec![Part::Text {
                    text: "Fix the failing test".to_owned(),
                }],
            },
            Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall {
                    call: "call_1".to_owned(),
                    tool: "shell".to_owned(),
                    arguments: [("command".to_owned(), serde_json::json!("cargo test"))]
                        .into_iter()
                        .collect(),
                }],
            },
            Message {
                role: Role::Tool,
                parts: vec![Part::ToolResult {
                    call: "call_1".to_owned(),
                    output: "test result: ok. 5 passed".to_owned(),
                    error: None,
                }],
            },
        ]
    }

    #[test]
    fn a_conversation_builds_exactly_the_stored_request() {
        let request = request("test-model", &a_full_conversation(), &[a_shell_spec()]);
        let stored = r#"{"model":"test-model","messages":[{"role":"system","content":"You fix tests."},{"role":"user","content":"Fix the failing test"},{"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function","function":{"name":"shell","arguments":"{\"command\":\"cargo test\"}"}}]},{"role":"tool","tool_call_id":"call_1","content":"test result: ok. 5 passed"}],"tools":[{"type":"function","function":{"name":"shell","description":"Run a shell command.","parameters":{"type":"object","properties":{"command":{"type":"string"}}}}}],"tool_choice":"auto","stream":true,"stream_options":{"include_usage":true}}"#;
        assert_eq!(request, stored);
    }

    #[test]
    fn the_request_carries_the_fixed_fields() {
        let conversation = vec![Message {
            role: Role::User,
            parts: vec![Part::Text {
                text: "hello".to_owned(),
            }],
        }];
        let request = request("test-model", &conversation, &[]);
        let value: serde_json::Value =
            serde_json::from_str(&request).expect("the request is one JSON value");
        assert_eq!(
            value.get("model").and_then(serde_json::Value::as_str),
            Some("test-model")
        );
        assert!(
            value.get("tool_choice").is_none(),
            "tool_choice picks among tools, and none were sent"
        );
        assert_eq!(
            value.get("stream").and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            value
                .get("stream_options")
                .and_then(|options| options.get("include_usage"))
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert!(value.get("tools").is_none(), "no tools, no tools field");
    }

    /// The text parts of one turn are joined over a newline.
    #[test]
    fn text_parts_of_one_turn_are_joined_over_a_newline() {
        let conversation = vec![Message {
            role: Role::User,
            parts: vec![
                Part::Text {
                    text: "first part".to_owned(),
                },
                Part::Text {
                    text: "second part".to_owned(),
                },
            ],
        }];
        let request = request("test-model", &conversation, &[]);
        let value: serde_json::Value =
            serde_json::from_str(&request).expect("the request is one JSON value");
        let content = value
            .get("messages")
            .and_then(serde_json::Value::as_array)
            .and_then(|messages| messages.first())
            .and_then(|message| message.get("content"))
            .and_then(serde_json::Value::as_str)
            .expect("the user message has content");
        assert_eq!(content, "first part\nsecond part");
    }

    #[test]
    fn an_unknown_part_is_not_in_the_messages() {
        let raw: serde_json::Value =
            serde_json::from_str(r#"{"kind":"future.image","url":"x"}"#).unwrap();
        let conversation = vec![Message {
            role: Role::Assistant,
            parts: vec![
                Part::Text {
                    text: "here".to_owned(),
                },
                Part::Unknown {
                    kind: "future.image".to_owned(),
                    raw,
                },
            ],
        }];
        let request = request("test-model", &conversation, &[]);
        assert!(
            !request.contains("future.image"),
            "the unknown kind is nowhere in the request: {request}"
        );
        assert!(
            !request.contains("\"url\""),
            "the unknown part's fields are nowhere in the request: {request}"
        );
        let value: serde_json::Value = serde_json::from_str(&request).unwrap();
        let messages = value
            .get("messages")
            .and_then(serde_json::Value::as_array)
            .expect("messages is an array");
        assert_eq!(messages.len(), 1, "the assistant message stands");
        assert_eq!(
            messages
                .first()
                .and_then(|message| message.get("content"))
                .and_then(serde_json::Value::as_str),
            Some("here")
        );
    }

    #[test]
    fn a_tool_result_that_carries_an_error_tells_the_model_both() {
        let conversation = vec![Message {
            role: Role::Tool,
            parts: vec![Part::ToolResult {
                call: "call_1".to_owned(),
                output: "partial output".to_owned(),
                error: Some("the command timed out".to_owned()),
            }],
        }];
        let request = request("test-model", &conversation, &[]);
        let value: serde_json::Value = serde_json::from_str(&request).unwrap();
        let content = value
            .get("messages")
            .and_then(serde_json::Value::as_array)
            .and_then(|messages| messages.first())
            .and_then(|message| message.get("content"))
            .and_then(serde_json::Value::as_str)
            .expect("the tool message has content");
        assert_eq!(content, "partial output\nerror: the command timed out");
    }
}
