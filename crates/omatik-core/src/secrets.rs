//! The list of secret values, and the masking of them.
//!
//! The host hands in the list: the provider key, and the values of the
//! variables named in `[secrets] env`. Before an event reaches any sink,
//! and in what the model is given, every listed value is replaced by `***`
//! on the text, never on the written line: JSON escapes some characters,
//! and then a secret would no longer match.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use crate::event::{
    ErrorEvent, HookRan, Kind, MessageCompleted, MessageDelta, PermissionAnswered, Prompt,
    RunCompleted, RunStarted, ToolDenied, ToolResult, Usage,
};

/// The shortest value that goes on the list: a shorter one would match
/// everywhere.
const MIN_SECRET_LENGTH: usize = 8;

/// The secret values a run masks.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secrets {
    values: Vec<String>,
}

impl std::fmt::Debug for Secrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The values are never shown: a `Debug` of an error or a log line
        // must not carry the secrets it holds.
        f.debug_struct("Secrets")
            .field("values", &self.values.len())
            .finish()
    }
}

impl Secrets {
    /// The list of secret values: a value under 8 characters is not put on
    /// the list, a value that comes twice is listed once, and the longest
    /// values are masked first so that one secret containing another is
    /// still masked whole.
    pub fn new<I>(values: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<String>,
    {
        let mut values: Vec<String> = values
            .into_iter()
            .map(Into::into)
            .filter(|value| value.chars().count() >= MIN_SECRET_LENGTH)
            .collect();
        values.sort();
        values.dedup();
        values.sort_by_key(|value| std::cmp::Reverse(value.chars().count()));
        Self { values }
    }

    /// Whether nothing is on the list.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// The text with every listed value replaced by `***`.
    pub fn mask(&self, text: &str) -> String {
        let mut masked = text.to_owned();
        for value in &self.values {
            if masked.contains(value.as_str()) {
                masked = masked.replace(value.as_str(), "***");
            }
        }
        masked
    }

    /// The JSON value with every listed value replaced by `***` in its
    /// strings and in the keys of its objects, in place.
    pub fn mask_json(&self, value: &mut serde_json::Value) {
        match value {
            serde_json::Value::String(text) => {
                *text = self.mask(text);
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    self.mask_json(item);
                }
            }
            serde_json::Value::Object(fields) => {
                // The keys are masked too: a secret in a key would reach
                // the sinks with the event. The map is rebuilt in its own
                // order, so nothing moves.
                let taken = std::mem::take(fields);
                let mut masked = serde_json::Map::with_capacity(taken.len());
                for (key, mut field) in taken {
                    self.mask_json(&mut field);
                    masked.insert(self.mask(&key), field);
                }
                *fields = masked;
            }
            _ => {}
        }
    }

    /// The kind with every listed value replaced by `***` in its text
    /// fields, the arguments of the tool kinds included.
    pub fn mask_kind(&self, kind: Kind) -> Kind {
        if self.is_empty() {
            return kind;
        }
        match kind {
            Kind::RunStarted(fields) => Kind::RunStarted(RunStarted {
                cwd: self.mask(&fields.cwd),
                model: self.mask(&fields.model),
                resumed: fields.resumed.map(|text| self.mask(&text)),
            }),
            Kind::Prompt(fields) => Kind::Prompt(Prompt {
                role: fields.role,
                text: self.mask(&fields.text),
            }),
            Kind::MessageDelta(fields) => Kind::MessageDelta(MessageDelta {
                text: self.mask(&fields.text),
            }),
            Kind::MessageCompleted(fields) => Kind::MessageCompleted(MessageCompleted {
                text: self.mask(&fields.text),
            }),
            Kind::ToolCall(mut fields) => {
                fields.call = self.mask(&fields.call);
                fields.tool = self.mask(&fields.tool);
                self.mask_arguments(&mut fields.arguments);
                Kind::ToolCall(fields)
            }
            Kind::PermissionAsked(mut fields) => {
                fields.call = self.mask(&fields.call);
                fields.tool = self.mask(&fields.tool);
                self.mask_arguments(&mut fields.arguments);
                Kind::PermissionAsked(fields)
            }
            Kind::PermissionAnswered(fields) => Kind::PermissionAnswered(PermissionAnswered {
                call: self.mask(&fields.call),
                answer: fields.answer,
            }),
            Kind::ToolResult(fields) => Kind::ToolResult(ToolResult {
                call: self.mask(&fields.call),
                tool: self.mask(&fields.tool),
                output: self.mask(&fields.output),
                error: fields.error.map(|text| self.mask(&text)),
                duration_ms: fields.duration_ms,
                truncated: fields.truncated,
                allowed_by: fields.allowed_by,
            }),
            Kind::ToolDenied(fields) => Kind::ToolDenied(ToolDenied {
                call: self.mask(&fields.call),
                tool: self.mask(&fields.tool),
                by: fields.by,
                reason: self.mask(&fields.reason),
            }),
            Kind::Usage(fields) => Kind::Usage(Usage {
                input: fields.input,
                output: fields.output,
                total: fields.total,
                cost_micros: fields.cost_micros,
            }),
            Kind::HookRan(fields) => Kind::HookRan(HookRan {
                hook: self.mask(&fields.hook),
                event: fields.event,
                blocked: fields.blocked,
                error: fields.error.map(|text| self.mask(&text)),
                duration_ms: fields.duration_ms,
            }),
            Kind::Error(fields) => Kind::Error(ErrorEvent {
                message: self.mask(&fields.message),
                fatal: fields.fatal,
            }),
            Kind::RunCompleted(fields) => Kind::RunCompleted(RunCompleted {
                status: fields.status,
                reason: fields.reason.map(|text| self.mask(&text)),
                turns: fields.turns,
                calls: fields.calls,
                denied: fields.denied,
                input: fields.input,
                output: fields.output,
                cost_micros: fields.cost_micros,
            }),
            Kind::Unknown { kind, mut raw } => {
                // The rules have an event of an unknown kind passed
                // through untouched; the mask wins, because the event
                // reaches sinks.
                self.mask_json(&mut raw);
                Kind::Unknown { kind, raw }
            }
        }
    }

    /// The arguments with every listed value masked, in place. The run
    /// uses it on the copy of a call's arguments that enters the
    /// conversation; the tool runs with the arguments as they came.
    pub(crate) fn mask_arguments(
        &self,
        arguments: &mut serde_json::Map<String, serde_json::Value>,
    ) {
        let mut value = serde_json::Value::Object(std::mem::take(arguments));
        self.mask_json(&mut value);
        if let serde_json::Value::Object(masked) = value {
            *arguments = masked;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Role, ToolCall};

    /// A value of 7 characters is not on the list, and the text keeps it.
    #[test]
    fn a_value_of_7_characters_is_not_on_the_list() {
        let secrets = Secrets::new(["short7k"]);
        assert!(secrets.is_empty());
        assert_eq!(
            secrets.mask("the key is short7k today"),
            "the key is short7k today"
        );
    }

    /// A value that comes twice is listed once.
    #[test]
    fn a_value_that_comes_twice_is_listed_once() {
        let secrets = Secrets::new(["supersecretkey42", "supersecretkey42"]);
        assert_eq!(secrets.values, ["supersecretkey42"]);
    }

    /// A secret that contains a quote or a character outside ASCII is
    /// masked too: the masking is done on the text, where the whole
    /// character is one unit.
    #[test]
    fn a_secret_with_a_quote_or_a_character_outside_ascii_is_masked() {
        let secrets = Secrets::new(["p@ss\"wörd\"123"]);
        assert_eq!(
            secrets.mask("she said the p@ss\"wörd\"123 out loud"),
            "she said the *** out loud"
        );
    }

    /// The longest values are masked first: a secret that contains another
    /// is masked whole, not as `******` plus a leftover.
    #[test]
    fn the_longest_secret_is_masked_first() {
        let secrets = Secrets::new(["abcdefgh", "abcdefghij"]);
        assert_eq!(secrets.mask("abcdefghij and abcdefgh"), "*** and ***");
    }

    /// `Debug` shows the count of the values and no value.
    #[test]
    fn debug_shows_the_count_and_no_value() {
        let secrets = Secrets::new(["firstsecretkey", "secondsecretkey"]);
        let shown = format!("{secrets:?}");
        assert!(shown.contains("2"), "the count is shown: {shown}");
        assert!(
            !shown.contains("firstsecretkey"),
            "no value is shown: {shown}"
        );
        assert!(
            !shown.contains("secondsecretkey"),
            "no value is shown: {shown}"
        );
    }

    /// `mask_json` masks the keys of an object too, not only its string
    /// values, at every depth.
    #[test]
    fn mask_json_masks_the_keys_of_an_object() {
        let secrets = Secrets::new(["supersecretkey42"]);
        let mut value = serde_json::json!({
            "supersecretkey42": "echo supersecretkey42",
            "count": 3,
            "nested": { "supersecretkey42": ["supersecretkey42"] },
        });
        secrets.mask_json(&mut value);
        let object = value.as_object().expect("an object");
        assert!(object.contains_key("***"), "the key is masked");
        assert!(
            !object.contains_key("supersecretkey42"),
            "the raw key is gone"
        );
        assert_eq!(
            object.get("***").and_then(serde_json::Value::as_str),
            Some("echo ***"),
            "the value under it is masked too"
        );
        assert_eq!(object.get("count"), Some(&serde_json::json!(3)));
        let nested = object
            .get("nested")
            .and_then(serde_json::Value::as_object)
            .expect("the nested object");
        assert!(nested.contains_key("***"), "the nested key is masked");
        assert_eq!(
            nested
                .get("***")
                .and_then(serde_json::Value::as_array)
                .map(Vec::as_slice),
            Some([serde_json::json!("***")].as_slice()),
        );
    }

    /// The mask runs inside an event of an unknown kind too: its raw
    /// value's strings and keys are masked, though the rules have such an
    /// event passed through untouched. The mask wins, because the event
    /// reaches sinks.
    #[test]
    fn the_mask_runs_inside_an_unknown_kind() {
        let secrets = Secrets::new(["supersecretkey42"]);
        let kind = Kind::Unknown {
            kind: "future.image".to_owned(),
            raw: serde_json::json!({
                "url": "https://host/supersecretkey42.png",
                "note": { "deep supersecretkey42": 1 },
            }),
        };
        match secrets.mask_kind(kind) {
            Kind::Unknown { kind, raw } => {
                assert_eq!(kind, "future.image");
                let line = raw.to_string();
                assert!(
                    !line.contains("supersecretkey42"),
                    "no raw secret in the value: {line}"
                );
                assert!(line.contains(r#""url":"https://host/***.png""#), "{line}");
                assert!(
                    line.contains(r#""note":{"deep ***":1}"#),
                    "the key inside is masked: {line}"
                );
            }
            other => panic!("the kind changed: {other:?}"),
        }
    }

    /// The masking of a kind: the text fields are masked, the numbers are
    /// not, and the arguments of a tool call are masked in their strings.
    #[test]
    fn the_kind_is_masked_in_its_text_fields() {
        let secrets = Secrets::new(["supersecretkey42"]);
        let prompt = Kind::Prompt(Prompt {
            role: Role::User,
            text: "the key is supersecretkey42".to_owned(),
        });
        match secrets.mask_kind(prompt) {
            Kind::Prompt(fields) => assert_eq!(fields.text, "the key is ***"),
            other => panic!("the kind changed: {other:?}"),
        }

        let mut arguments = serde_json::Map::new();
        arguments.insert(
            "command".to_owned(),
            serde_json::json!("echo supersecretkey42"),
        );
        arguments.insert("count".to_owned(), serde_json::json!(3));
        let call = Kind::ToolCall(ToolCall {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            arguments,
        });
        match secrets.mask_kind(call) {
            Kind::ToolCall(fields) => {
                assert_eq!(
                    fields
                        .arguments
                        .get("command")
                        .and_then(serde_json::Value::as_str),
                    Some("echo ***")
                );
                assert_eq!(
                    fields
                        .arguments
                        .get("count")
                        .and_then(serde_json::Value::as_u64),
                    Some(3)
                );
            }
            other => panic!("the kind changed: {other:?}"),
        }
    }
}
