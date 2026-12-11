//! The event: one flat JSON object per line, for everything a run reports.
//!
//! The shape, the kinds and the rules for changing them live in the
//! `events` spec. A reader keeps what it does not know: a kind or a field
//! this build has never seen survives a round trip unchanged, byte for byte.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The format version this build writes. A line whose `v` is not 1 is read
/// as an unknown kind and never interpreted.
const FORMAT_VERSION: u64 = 1;

/// The example run of the `events` spec, byte for byte: ten lines, each one
/// event. The store's test and the docs page read this same text.
pub const EXAMPLE_RUN: &str = include_str!("event/golden/example.jsonl");

/// One event of a run: one flat JSON object per line.
///
/// Build one with [`Event::new`], write it as its line with
/// [`Event::to_line`], and read a line back with [`Event::read`]. The common
/// fields of a written line come first, in the order `v`, `run`, `seq`, `at`,
/// `kind`; then the fields of the kind; then any field this build does not
/// know, kept at the end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// The run's id: 32 hex characters.
    run: String,
    /// 1, 2, 3 and so on inside the run, with no gap.
    seq: u64,
    /// When the event was made, in milliseconds since the epoch.
    at: u64,
    /// Which kind of event this is, with the kind's own fields.
    kind: Kind,
    /// The fields of a kind this build knows that this build does not know.
    /// Kept, never dropped.
    extra: serde_json::Map<String, Value>,
}

/// Which kind of event a line holds. A kind this build does not know is
/// kept, never dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Kind {
    /// The run began: the first event of every run.
    RunStarted(RunStarted),
    /// Text is handed to the model before a turn.
    Prompt(Prompt),
    /// A piece of the model's text arrived.
    MessageDelta(MessageDelta),
    /// The model's text for one turn is whole.
    MessageCompleted(MessageCompleted),
    /// The model asked for a tool call.
    ToolCall(ToolCall),
    /// A call needs a person's answer.
    PermissionAsked(PermissionAsked),
    /// The answer came.
    PermissionAnswered(PermissionAnswered),
    /// The tool ran.
    ToolResult(ToolResult),
    /// The call was not run.
    ToolDenied(ToolDenied),
    /// After each turn.
    Usage(Usage),
    /// One user hook finished.
    HookRan(HookRan),
    /// Something went wrong.
    Error(ErrorEvent),
    /// Last event of every run.
    RunCompleted(RunCompleted),
    /// A kind from a newer omatik, or a line whose `v` is not 1. `raw` is
    /// the whole object, as it came. For a line whose `v` is not 1, the
    /// typed fields of [`Event`] hold nothing; for an unknown kind at
    /// `v` 1, they hold the common fields as usual.
    Unknown {
        /// The kind's name, as the line spells it.
        kind: String,
        /// The whole object, as it came.
        raw: Value,
    },
}

/// The fields of a `run.started` line, after the common ones.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RunStarted {
    /// The working directory the run started in.
    pub cwd: String,
    /// The model the run talks to.
    pub model: String,
    /// The id of the run this one continues, or none.
    pub resumed: Option<String>,
}

/// The fields a `run.started` line holds, after the common ones. The golden
/// tests hold this list to what the written line has.
const RUN_STARTED_FIELDS: &[&str] = &["cwd", "model", "resumed"];

/// Whose text a `prompt` line hands to the model. Only these two arrive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Text the run was given before its first turn, when there is one.
    System,
    /// The user's text.
    User,
}

/// The fields of a `prompt` line, after the common ones.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Prompt {
    /// Whose text this is: only `system` or `user`.
    pub role: Role,
    /// The whole text handed to the model.
    pub text: String,
}

/// The fields a `prompt` line holds, after the common ones. The golden tests
/// hold this list to what the written line has.
const PROMPT_FIELDS: &[&str] = &["role", "text"];

/// The fields of a `message.delta` line, after the common ones.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MessageDelta {
    /// The piece of the model's text that arrived.
    pub text: String,
}

/// The fields a `message.delta` line holds, after the common ones. The
/// golden tests hold this list to what the written line has.
const MESSAGE_DELTA_FIELDS: &[&str] = &["text"];

/// The fields of a `message.completed` line, after the common ones.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MessageCompleted {
    /// The whole text of the turn.
    pub text: String,
}

/// The fields a `message.completed` line holds, after the common ones. The
/// golden tests hold this list to what the written line has.
const MESSAGE_COMPLETED_FIELDS: &[&str] = &["text"];

/// What a rule that asked about a call is: the rule's number, counting from
/// 1, or the word `default` when no rule matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// The numbered rule that asked.
    Number(u32),
    /// No rule matched; the built-in default asked.
    Default,
}

// The line holds the rule's number, or the word `default`. The derived
// serializer writes a unit variant as null, and the untagged deserializer
// matches a unit variant against null, so both directions are hand-written.
impl Serialize for Rule {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Number(number) => number.serialize(serializer),
            Self::Default => "default".serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for Rule {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RuleVisitor;

        impl serde::de::Visitor<'_> for RuleVisitor {
            type Value = Rule;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a rule number or the word `default`")
            }

            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> {
                match u32::try_from(value) {
                    Ok(0) => Err(serde::de::Error::custom("a rule number counts from 1")),
                    Ok(number) => Ok(Rule::Number(number)),
                    Err(_) => Err(serde::de::Error::custom(format_args!(
                        "a rule number fits 32 bits, got {value}"
                    ))),
                }
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                match value {
                    "default" => Ok(Rule::Default),
                    _ => Err(serde::de::Error::unknown_variant(value, &["default"])),
                }
            }
        }

        deserializer.deserialize_any(RuleVisitor)
    }
}

/// What allowed a tool call to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AllowedBy {
    /// A numbered rule in `omatik.toml` allowed it.
    Rule,
    /// No rule matched; the built-in default allowed it.
    Default,
    /// A person allowed it when asked.
    Ask,
}

/// What stopped a tool call from running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeniedBy {
    /// A rule in `omatik.toml` denied it.
    Policy,
    /// Nobody was there to answer the question.
    Ask,
    /// A hook blocked it.
    Hook,
}

/// The answer to a permission question.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Answer {
    /// The call may run.
    Allow,
    /// The call may not run.
    Deny,
}

/// The fields of a `tool.call` line, after the common ones.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ToolCall {
    /// The call's id: the id the model gave, or `call-<turn>-<number>` when
    /// the model gave none.
    pub call: String,
    /// The tool the model asked for.
    pub tool: String,
    /// The arguments the model gave the tool, as an object.
    pub arguments: serde_json::Map<String, Value>,
}

/// The fields a `tool.call` line holds, after the common ones. The golden
/// tests hold this list to what the written line has.
const TOOL_CALL_FIELDS: &[&str] = &["call", "tool", "arguments"];

/// The fields of a `permission.asked` line, after the common ones.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PermissionAsked {
    /// The call's id.
    pub call: String,
    /// The tool the model asked for.
    pub tool: String,
    /// The arguments the model gave the tool, as an object.
    pub arguments: serde_json::Map<String, Value>,
    /// The rule that asked: its number, counting from 1, or the word
    /// `default` when no rule matched.
    pub rule: Rule,
}

/// The fields a `permission.asked` line holds, after the common ones. The
/// golden tests hold this list to what the written line has.
const PERMISSION_ASKED_FIELDS: &[&str] = &["call", "tool", "arguments", "rule"];

/// The fields of a `permission.answered` line, after the common ones.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PermissionAnswered {
    /// The call's id.
    pub call: String,
    /// What the person answered.
    pub answer: Answer,
}

/// The fields a `permission.answered` line holds, after the common ones. The
/// golden tests hold this list to what the written line has.
const PERMISSION_ANSWERED_FIELDS: &[&str] = &["call", "answer"];

/// The fields of a `tool.result` line, after the common ones.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ToolResult {
    /// The call's id.
    pub call: String,
    /// The tool that ran.
    pub tool: String,
    /// What the tool wrote, with secrets already replaced.
    pub output: String,
    /// What the tool said went wrong, or none.
    pub error: Option<String>,
    /// How long the tool ran, in milliseconds.
    pub duration_ms: u64,
    /// Whether a cap cut the output short.
    pub truncated: bool,
    /// What allowed the call to run.
    pub allowed_by: AllowedBy,
}

/// The fields a `tool.result` line holds, after the common ones. The golden
/// tests hold this list to what the written line has.
const TOOL_RESULT_FIELDS: &[&str] = &[
    "call",
    "tool",
    "output",
    "error",
    "duration_ms",
    "truncated",
    "allowed_by",
];

/// The fields of a `tool.denied` line, after the common ones.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ToolDenied {
    /// The call's id.
    pub call: String,
    /// The tool the model asked for.
    pub tool: String,
    /// What stopped the call.
    pub by: DeniedBy,
    /// Why the call was stopped.
    pub reason: String,
}

/// The fields a `tool.denied` line holds, after the common ones. The golden
/// tests hold this list to what the written line has.
const TOOL_DENIED_FIELDS: &[&str] = &["call", "tool", "by", "reason"];

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunStatus {
    /// The run ran to its end.
    Completed,
    /// The run was stopped: Ctrl-C, or a cancel through `omatik serve`.
    Stopped,
    /// The run stopped at the turn limit.
    Limit,
    /// The run failed.
    Failed,
}

/// The fields of a `usage` line, after the common ones.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Usage {
    /// The tokens the turn took in.
    pub input: u64,
    /// The tokens the turn wrote.
    pub output: u64,
    /// The two together.
    pub total: u64,
    /// What the turn cost, in millionths of a dollar, or none when no price
    /// is set.
    pub cost_micros: Option<u64>,
}

/// The fields a `usage` line holds, after the common ones. The golden tests
/// hold this list to what the written line has.
const USAGE_FIELDS: &[&str] = &["input", "output", "total", "cost_micros"];

/// The fields of a `hook.ran` line, after the common ones.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct HookRan {
    /// The hook's command.
    pub hook: String,
    /// The moment the hook ran for.
    pub event: String,
    /// Whether the hook blocked the action.
    pub blocked: bool,
    /// What the hook said went wrong, or none.
    pub error: Option<String>,
    /// How long the hook ran, in milliseconds.
    pub duration_ms: u64,
}

/// The fields a `hook.ran` line holds, after the common ones. The golden
/// tests hold this list to what the written line has.
const HOOK_RAN_FIELDS: &[&str] = &["hook", "event", "blocked", "error", "duration_ms"];

/// The fields of an `error` line, after the common ones.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ErrorEvent {
    /// What went wrong.
    pub message: String,
    /// Whether the run could not go on.
    pub fatal: bool,
}

/// The fields an `error` line holds, after the common ones. The golden tests
/// hold this list to what the written line has.
const ERROR_FIELDS: &[&str] = &["message", "fatal"];

/// The fields of a `run.completed` line, after the common ones.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RunCompleted {
    /// How the run ended.
    pub status: RunStatus,
    /// Why the run ended the way it did, or none.
    pub reason: Option<String>,
    /// How many turns the run took.
    pub turns: u64,
    /// How many tool calls the run made.
    pub calls: u64,
    /// How many tool calls were denied.
    pub denied: u64,
    /// The tokens the whole run took in.
    pub input: u64,
    /// The tokens the whole run wrote.
    pub output: u64,
    /// What the whole run cost, in millionths of a dollar, or none when no
    /// price is set.
    pub cost_micros: Option<u64>,
}

/// The fields a `run.completed` line holds, after the common ones. The
/// golden tests hold this list to what the written line has.
const RUN_COMPLETED_FIELDS: &[&str] = &[
    "status",
    "reason",
    "turns",
    "calls",
    "denied",
    "input",
    "output",
    "cost_micros",
];

/// Everything that can go wrong while reading or writing an event line.
///
/// The text an error shows holds no control character and no format
/// character and is at most 240 characters: the value a reading error
/// repeats comes from the line, and a program that prints the text should
/// not be fed fake log lines, terminal escapes or a line that reads
/// reversed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum EventError {
    /// The line is not valid JSON.
    Json(#[from] serde_json::Error),
    /// The line is not one JSON object.
    NotAnObject,
    /// The line has no kind a reader can name.
    NoKind,
    /// A common field a known kind must have is missing or not the right shape.
    MissingField {
        /// The kind the line names.
        kind: String,
        /// The common field that is missing or unusable.
        field: &'static str,
    },
}

/// The longest text an error shows, the `...` it ends with when cut included.
const ERROR_TEXT_LIMIT: usize = 240;

/// The characters an error keeps before the `...` it ends with when cut.
const ERROR_TEXT_KEPT: usize = 237;

/// The format characters, the general category `Cf` of Unicode 18.0.0, as
/// the ranges of code points that hold them: 170 characters in 21 ranges,
/// from U+00AD to U+E007F.
///
/// The table is written out because the toolchain keeps its own where a
/// crate cannot read it: `char::escape_debug_ext` is not public, and the
/// public `char::escape_debug` writes a combining mark as an escape too,
/// so it cannot tell the two apart. A toolchain of a later Unicode needs
/// this table read again.
const FORMAT_CHARACTERS: &[RangeInclusive<char>] = &[
    '\u{ad}'..='\u{ad}',
    '\u{600}'..='\u{605}',
    '\u{61c}'..='\u{61c}',
    '\u{6dd}'..='\u{6dd}',
    '\u{70f}'..='\u{70f}',
    '\u{890}'..='\u{891}',
    '\u{8e2}'..='\u{8e2}',
    '\u{180e}'..='\u{180e}',
    '\u{200b}'..='\u{200f}',
    '\u{202a}'..='\u{202e}',
    '\u{2060}'..='\u{2064}',
    '\u{2066}'..='\u{206f}',
    '\u{feff}'..='\u{feff}',
    '\u{fff9}'..='\u{fffb}',
    '\u{110bd}'..='\u{110bd}',
    '\u{110cd}'..='\u{110cd}',
    '\u{13430}'..='\u{1343f}',
    '\u{1bca0}'..='\u{1bca3}',
    '\u{1d173}'..='\u{1d17a}',
    '\u{e0001}'..='\u{e0001}',
    '\u{e0020}'..='\u{e007f}',
];

/// Whether the text of an error writes this character as its escape: a
/// control character, which is the general category `Cc` to
/// [`char::is_control`], or a format character of [`FORMAT_CHARACTERS`].
fn is_escaped(character: char) -> bool {
    character.is_control()
        || FORMAT_CHARACTERS
            .iter()
            .any(|range| range.contains(&character))
}

/// The text an error shows: its control characters and its format
/// characters written as their escape ([`is_escaped`] says which), nothing
/// else changed, and the whole cut to [`ERROR_TEXT_LIMIT`] characters with
/// a `...` at the end when it was cut.
fn sanitized(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if is_escaped(character) {
            escaped.extend(character.escape_debug());
        } else {
            escaped.push(character);
        }
    }
    if escaped.chars().count() <= ERROR_TEXT_LIMIT {
        escaped
    } else {
        let mut cut: String = escaped.chars().take(ERROR_TEXT_KEPT).collect();
        cut.push_str("...");
        cut
    }
}

impl std::fmt::Display for EventError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::Json(e) => format!("event line is not valid JSON: {e}"),
            Self::NotAnObject => "event line is not one JSON object".to_owned(),
            Self::NoKind => "event line has no kind".to_owned(),
            Self::MissingField { kind, field } => {
                format!("event line of kind `{kind}` has no usable `{field}`")
            }
        };
        write!(f, "{}", sanitized(&text))
    }
}

/// The error for a common field a known kind must have and does not have.
fn missing(kind: &str, field: &'static str) -> EventError {
    EventError::MissingField {
        kind: kind.to_owned(),
        field,
    }
}

/// Puts one field of a kind into the line, serialized from its typed value.
fn put(
    line: &mut serde_json::Map<String, Value>,
    key: &str,
    field: &impl serde::Serialize,
) -> Result<(), serde_json::Error> {
    line.insert(key.to_owned(), serde_json::to_value(field)?);
    Ok(())
}

impl Event {
    /// Builds one event of the run `run`. [`Event::call`] gives the id of
    /// the tool call the event is about, when it is about one.
    pub fn new(run: impl Into<String>, seq: u64, at: u64, kind: Kind) -> Self {
        Self {
            run: run.into(),
            seq,
            at,
            kind,
            extra: serde_json::Map::new(),
        }
    }

    /// The run's id. Empty for a line whose `v` is not 1: its whole object
    /// lives in [`Kind::Unknown`].
    pub fn run(&self) -> &str {
        &self.run
    }

    /// The event's number inside the run, counting from 1. 0 for a line
    /// whose `v` is not 1.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// When the event was made, in milliseconds since the epoch. 0 for a
    /// line whose `v` is not 1.
    pub fn at(&self) -> u64 {
        self.at
    }

    /// Which kind of event this is, with the kind's own fields.
    pub fn kind(&self) -> &Kind {
        &self.kind
    }

    /// The id of the tool call this event is about, when it is about one.
    /// It is the id the model gave, or `call-<turn>-<number>` when the model
    /// gave none.
    pub fn call(&self) -> Option<&str> {
        match &self.kind {
            Kind::ToolCall(fields) => Some(&fields.call),
            Kind::PermissionAsked(fields) => Some(&fields.call),
            Kind::PermissionAnswered(fields) => Some(&fields.call),
            Kind::ToolResult(fields) => Some(&fields.call),
            Kind::ToolDenied(fields) => Some(&fields.call),
            _ => None,
        }
    }

    /// The line this event writes: one flat JSON object, without a trailing
    /// newline. An event of an unknown kind writes the whole object it came
    /// as, unchanged.
    ///
    /// # Errors
    /// When a field of the kind cannot become JSON. No field of any kind
    /// today can; the shape keeps reading and writing uniform.
    pub fn to_line(&self) -> Result<String, EventError> {
        let mut line = serde_json::Map::new();
        line.insert("v".to_owned(), Value::from(FORMAT_VERSION));
        line.insert("run".to_owned(), Value::from(self.run.as_str()));
        line.insert("seq".to_owned(), Value::from(self.seq));
        line.insert("at".to_owned(), Value::from(self.at));
        match &self.kind {
            Kind::RunStarted(fields) => {
                line.insert("kind".to_owned(), Value::from("run.started"));
                put(&mut line, "cwd", &fields.cwd)?;
                put(&mut line, "model", &fields.model)?;
                put(&mut line, "resumed", &fields.resumed)?;
            }
            Kind::Prompt(fields) => {
                line.insert("kind".to_owned(), Value::from("prompt"));
                put(&mut line, "role", &fields.role)?;
                put(&mut line, "text", &fields.text)?;
            }
            Kind::MessageDelta(fields) => {
                line.insert("kind".to_owned(), Value::from("message.delta"));
                put(&mut line, "text", &fields.text)?;
            }
            Kind::MessageCompleted(fields) => {
                line.insert("kind".to_owned(), Value::from("message.completed"));
                put(&mut line, "text", &fields.text)?;
            }
            Kind::ToolCall(fields) => {
                line.insert("kind".to_owned(), Value::from("tool.call"));
                put(&mut line, "call", &fields.call)?;
                put(&mut line, "tool", &fields.tool)?;
                put(&mut line, "arguments", &fields.arguments)?;
            }
            Kind::PermissionAsked(fields) => {
                line.insert("kind".to_owned(), Value::from("permission.asked"));
                put(&mut line, "call", &fields.call)?;
                put(&mut line, "tool", &fields.tool)?;
                put(&mut line, "arguments", &fields.arguments)?;
                put(&mut line, "rule", &fields.rule)?;
            }
            Kind::PermissionAnswered(fields) => {
                line.insert("kind".to_owned(), Value::from("permission.answered"));
                put(&mut line, "call", &fields.call)?;
                put(&mut line, "answer", &fields.answer)?;
            }
            Kind::ToolResult(fields) => {
                line.insert("kind".to_owned(), Value::from("tool.result"));
                put(&mut line, "call", &fields.call)?;
                put(&mut line, "tool", &fields.tool)?;
                put(&mut line, "output", &fields.output)?;
                put(&mut line, "error", &fields.error)?;
                put(&mut line, "duration_ms", &fields.duration_ms)?;
                put(&mut line, "truncated", &fields.truncated)?;
                put(&mut line, "allowed_by", &fields.allowed_by)?;
            }
            Kind::ToolDenied(fields) => {
                line.insert("kind".to_owned(), Value::from("tool.denied"));
                put(&mut line, "call", &fields.call)?;
                put(&mut line, "tool", &fields.tool)?;
                put(&mut line, "by", &fields.by)?;
                put(&mut line, "reason", &fields.reason)?;
            }
            Kind::Usage(fields) => {
                line.insert("kind".to_owned(), Value::from("usage"));
                put(&mut line, "input", &fields.input)?;
                put(&mut line, "output", &fields.output)?;
                put(&mut line, "total", &fields.total)?;
                put(&mut line, "cost_micros", &fields.cost_micros)?;
            }
            Kind::HookRan(fields) => {
                line.insert("kind".to_owned(), Value::from("hook.ran"));
                put(&mut line, "hook", &fields.hook)?;
                put(&mut line, "event", &fields.event)?;
                put(&mut line, "blocked", &fields.blocked)?;
                put(&mut line, "error", &fields.error)?;
                put(&mut line, "duration_ms", &fields.duration_ms)?;
            }
            Kind::Error(fields) => {
                line.insert("kind".to_owned(), Value::from("error"));
                put(&mut line, "message", &fields.message)?;
                put(&mut line, "fatal", &fields.fatal)?;
            }
            Kind::RunCompleted(fields) => {
                line.insert("kind".to_owned(), Value::from("run.completed"));
                put(&mut line, "status", &fields.status)?;
                put(&mut line, "reason", &fields.reason)?;
                put(&mut line, "turns", &fields.turns)?;
                put(&mut line, "calls", &fields.calls)?;
                put(&mut line, "denied", &fields.denied)?;
                put(&mut line, "input", &fields.input)?;
                put(&mut line, "output", &fields.output)?;
                put(&mut line, "cost_micros", &fields.cost_micros)?;
            }
            Kind::Unknown { raw, .. } => {
                return serde_json::to_string(raw).map_err(EventError::Json);
            }
        }
        for (key, field) in &self.extra {
            line.insert(key.clone(), field.clone());
        }
        serde_json::to_string(&Value::Object(line)).map_err(EventError::Json)
    }

    /// Reads one line: one flat JSON object. The version is read before
    /// anything else: a line whose `v` is not 1, or that has no usable `v`,
    /// reads back as [`Kind::Unknown`] and is never interpreted, whatever
    /// its `kind` holds; the kind's name is empty when the line has none a
    /// reader can name. At `v` 1, a kind this build does not know reads
    /// back as [`Kind::Unknown`] too, whole.
    ///
    /// # Errors
    /// When the line is not one JSON object, has no kind a reader can name,
    /// or is a known kind missing a common field or one of its own.
    pub fn read(line: &str) -> Result<Self, EventError> {
        let value: Value = serde_json::from_str(line)?;
        let object = value.as_object().ok_or(EventError::NotAnObject)?;
        if object.get("v").and_then(Value::as_u64) != Some(FORMAT_VERSION) {
            // A line whose v is not 1 is read as an unknown kind and never
            // interpreted: the whole object is kept, as it came, whatever
            // its kind holds.
            return Ok(Self {
                run: String::new(),
                seq: 0,
                at: 0,
                kind: Kind::Unknown {
                    kind: object
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    raw: value,
                },
                extra: serde_json::Map::new(),
            });
        }
        let kind_name = object
            .get("kind")
            .and_then(Value::as_str)
            .ok_or(EventError::NoKind)?
            .to_owned();
        let mut run = None;
        let mut seq = None;
        let mut at = None;
        let mut extra = serde_json::Map::new();
        for (key, field) in object {
            match key.as_str() {
                "v" | "kind" => {}
                "run" => {
                    run = Some(
                        field
                            .as_str()
                            .ok_or_else(|| missing(&kind_name, "run"))?
                            .to_owned(),
                    )
                }
                "seq" => seq = Some(field.as_u64().ok_or_else(|| missing(&kind_name, "seq"))?),
                "at" => at = Some(field.as_u64().ok_or_else(|| missing(&kind_name, "at"))?),
                _ => {
                    extra.insert(key.clone(), field.clone());
                }
            }
        }
        let kind = match kind_name.as_str() {
            "run.started" => {
                let fields = RunStarted::deserialize(&value)?;
                extra.retain(|key, _| !RUN_STARTED_FIELDS.contains(&key.as_str()));
                Kind::RunStarted(fields)
            }
            "prompt" => {
                let fields = Prompt::deserialize(&value)?;
                extra.retain(|key, _| !PROMPT_FIELDS.contains(&key.as_str()));
                Kind::Prompt(fields)
            }
            "message.delta" => {
                let fields = MessageDelta::deserialize(&value)?;
                extra.retain(|key, _| !MESSAGE_DELTA_FIELDS.contains(&key.as_str()));
                Kind::MessageDelta(fields)
            }
            "message.completed" => {
                let fields = MessageCompleted::deserialize(&value)?;
                extra.retain(|key, _| !MESSAGE_COMPLETED_FIELDS.contains(&key.as_str()));
                Kind::MessageCompleted(fields)
            }
            "tool.call" => {
                let fields = ToolCall::deserialize(&value)?;
                extra.retain(|key, _| !TOOL_CALL_FIELDS.contains(&key.as_str()));
                Kind::ToolCall(fields)
            }
            "permission.asked" => {
                let fields = PermissionAsked::deserialize(&value)?;
                extra.retain(|key, _| !PERMISSION_ASKED_FIELDS.contains(&key.as_str()));
                Kind::PermissionAsked(fields)
            }
            "permission.answered" => {
                let fields = PermissionAnswered::deserialize(&value)?;
                extra.retain(|key, _| !PERMISSION_ANSWERED_FIELDS.contains(&key.as_str()));
                Kind::PermissionAnswered(fields)
            }
            "tool.result" => {
                let fields = ToolResult::deserialize(&value)?;
                extra.retain(|key, _| !TOOL_RESULT_FIELDS.contains(&key.as_str()));
                Kind::ToolResult(fields)
            }
            "tool.denied" => {
                let fields = ToolDenied::deserialize(&value)?;
                extra.retain(|key, _| !TOOL_DENIED_FIELDS.contains(&key.as_str()));
                Kind::ToolDenied(fields)
            }
            "usage" => {
                let fields = Usage::deserialize(&value)?;
                extra.retain(|key, _| !USAGE_FIELDS.contains(&key.as_str()));
                Kind::Usage(fields)
            }
            "hook.ran" => {
                let fields = HookRan::deserialize(&value)?;
                extra.retain(|key, _| !HOOK_RAN_FIELDS.contains(&key.as_str()));
                Kind::HookRan(fields)
            }
            "error" => {
                let fields = ErrorEvent::deserialize(&value)?;
                extra.retain(|key, _| !ERROR_FIELDS.contains(&key.as_str()));
                Kind::Error(fields)
            }
            "run.completed" => {
                let fields = RunCompleted::deserialize(&value)?;
                extra.retain(|key, _| !RUN_COMPLETED_FIELDS.contains(&key.as_str()));
                Kind::RunCompleted(fields)
            }
            _ => {
                // An unknown kind keeps its whole object in `raw`; nothing
                // is left over to keep beside it.
                extra.clear();
                Kind::Unknown {
                    kind: kind_name.clone(),
                    raw: value,
                }
            }
        };
        Ok(Self {
            run: run.ok_or_else(|| missing(&kind_name, "run"))?,
            seq: seq.ok_or_else(|| missing(&kind_name, "seq"))?,
            at: at.ok_or_else(|| missing(&kind_name, "at"))?,
            kind,
            extra,
        })
    }
}

#[cfg(test)]
mod tests;
