//! The event: one flat JSON object per line, for everything a run reports.
//!
//! The shape, the kinds and the rules for changing them live in the
//! `events` spec. A reader keeps what it does not know: a kind or a field
//! this build has never seen survives a round trip unchanged, byte for byte.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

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
    /// A kind from a newer omatik, or a line whose `v` is not 1. `raw` is
    /// the whole object, as it came; the typed fields of [`Event`] hold
    /// nothing for it.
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

/// Everything that can go wrong while reading or writing an event line.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum EventError {
    /// The line is not valid JSON.
    #[error("event line is not valid JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// The line is not one JSON object.
    #[error("event line is not one JSON object")]
    NotAnObject,
    /// The line has no kind a reader can name.
    #[error("event line has no kind")]
    NoKind,
    /// A common field a known kind must have is missing or not the right shape.
    #[error("event line of kind `{kind}` has no usable `{field}`")]
    MissingField {
        /// The kind the line names.
        kind: String,
        /// The common field that is missing or unusable.
        field: &'static str,
    },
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

    /// The run's id. Nothing for an event of an unknown kind: its whole
    /// object lives in [`Kind::Unknown`].
    pub fn run(&self) -> &str {
        &self.run
    }

    /// The event's number inside the run, counting from 1. Nothing for an
    /// event of an unknown kind.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// When the event was made, in milliseconds since the epoch. Nothing for
    /// an event of an unknown kind.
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
            // The call kinds name their call, one task each.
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
            Kind::Unknown { raw, .. } => {
                return serde_json::to_string(raw).map_err(EventError::Json);
            }
        }
        for (key, field) in &self.extra {
            line.insert(key.clone(), field.clone());
        }
        serde_json::to_string(&Value::Object(line)).map_err(EventError::Json)
    }

    /// Reads one line: one flat JSON object. A line whose `v` is not 1, or
    /// whose kind this build does not know, reads back as [`Kind::Unknown`]
    /// and is never interpreted.
    ///
    /// # Errors
    /// When the line is not one JSON object, has no kind a reader can name,
    /// or is a known kind missing a common field or one of its own.
    pub fn read(line: &str) -> Result<Self, EventError> {
        let value: Value = serde_json::from_str(line)?;
        let object = value.as_object().ok_or(EventError::NotAnObject)?;
        let kind_name = object
            .get("kind")
            .and_then(Value::as_str)
            .ok_or(EventError::NoKind)?
            .to_owned();
        if object.get("v").and_then(Value::as_u64) != Some(FORMAT_VERSION) {
            // A line whose v is not 1 is read as an unknown kind and never
            // interpreted: the whole object is kept, as it came.
            return Ok(Self {
                run: String::new(),
                seq: 0,
                at: 0,
                kind: Kind::Unknown {
                    kind: kind_name.clone(),
                    raw: value,
                },
                extra: serde_json::Map::new(),
            });
        }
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
            _ => Kind::Unknown {
                kind: kind_name.clone(),
                raw: value,
            },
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
