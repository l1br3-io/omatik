//! The `[[hooks]]` table of `omatik.toml`, and its checks.
//!
//! Every other key at the top of the file belongs to another part of it
//! (`model` is `cli`'s, `[[rules]]` is the policy's) and is left alone;
//! the check for a key at the top that nobody knows is `cli`'s. A
//! mistake in a hook is an error that names the hook by its number,
//! counting from 1: a mistake is never a hook that is quietly skipped.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use serde::Deserialize;

use omatik_core::adapter::Moment;

/// The time limit of a hook, in seconds, when the hook gives none.
pub const DEFAULT_TIMEOUT_SECS: u64 = 30;

/// The largest time limit a hook may ask for, in seconds: the limit
/// of the `shell` tool (SPEC-hooks.md, question 53).
pub const MAX_TIMEOUT_SECS: u64 = 3_600;

/// What a reader of `omatik.toml` says for text that is not valid
/// TOML: the first line of the TOML reader's own display, which names
/// the line and the column, and the reason, with the line of the file
/// left out, and the value of a wrong type cut to its kind. The full
/// words are in the doc comment of the first copy,
/// `not_valid_toml_message` in `crates/omatik-policy/src/file.rs`;
/// this crate may not depend on that one (the adapters stand alone),
/// so the shape is repeated here.
fn not_valid_toml_message(error: &toml::de::Error) -> String {
    let whole = error.to_string();
    // The first line of the display is the header, `TOML parse error
    // at line L, column C`, for every error that carries a span and
    // its input; the readers of this workspace read a whole text, so
    // every error they hand back carries both. An error that carries
    // neither shows the message alone: taking the first line then
    // would give the message, and the message again. One such error
    // can be made by hand (serde's `custom`), and none is known to
    // come out of a reader here; the guard is there for one that does.
    match whole.lines().next() {
        Some(header) if header.starts_with("TOML parse error") => {
            format!("{header}: {}", without_value(error.message()))
        }
        // A message made by hand can end in a line break; a message of
        // a reader is one line, and ends in none.
        _ => without_value(whole.trim_end()),
    }
}

/// The reason of a TOML error, with the value of a wrong type or of a
/// value that is not one cut: the kind and the expectation are kept,
/// the value is not. The first copy is beside the one above.
fn without_value(reason: &str) -> String {
    let cut = |kind: &str, rest: &str| {
        let Some(at) = rest.rfind(", expected") else {
            return format!("{kind}: {rest}");
        };
        let kind_of_value = rest
            .get(..at)
            .unwrap_or(rest)
            .split(['`', '"'])
            .next()
            .unwrap_or_default()
            .trim_end();
        let expected = rest.get(at..).unwrap_or(rest);
        format!("{kind}: {kind_of_value}{expected}")
    };
    if let Some(rest) = reason.strip_prefix("invalid type: ") {
        cut("invalid type", rest)
    } else if let Some(rest) = reason.strip_prefix("invalid value: ") {
        cut("invalid value", rest)
    } else {
        reason.to_owned()
    }
}

/// What went wrong while reading the hooks.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum HooksError {
    /// The text is not valid TOML. The message names the line, the
    /// column and the reason, and shows no line of the file.
    #[error("omatik.toml is not valid TOML: {}", not_valid_toml_message(.0))]
    Toml(#[from] toml::de::Error),
    /// The `hooks` key is not a list of tables, as `[[hooks]]` writes
    /// it.
    #[error("`hooks` must be a list of tables, as `[[hooks]]` writes it")]
    BadHooks,
    /// Hook `index`: the hook has no `event`, so no moment can ever ask
    /// for it.
    #[error("hook {index}: the hook has no `event`")]
    MissingEvent {
        /// The hook's number, counting from 1.
        index: u32,
    },
    /// Hook `index`: `event` is none of the four words. The value the
    /// file wrote is held on the variant, for a caller that reads it,
    /// and is not in the message: a value a file wrote is not printed
    /// back.
    #[error(
        "hook {index}: unknown event: the event is one of run_started, \
         before_tool, after_tool and run_finished"
    )]
    UnknownEvent {
        /// The hook's number, counting from 1.
        index: u32,
        /// The event as the file wrote it.
        event: String,
    },
    /// Hook `index`: the hook has no `command`.
    #[error("hook {index}: the hook has no `command`")]
    MissingCommand {
        /// The hook's number, counting from 1.
        index: u32,
    },
    /// Hook `index`: `command` is not text, so it names no command.
    #[error("hook {index}: `command` is not a command")]
    BadCommand {
        /// The hook's number, counting from 1.
        index: u32,
    },
    /// Hook `index`: the hook has a key this module does not know.
    #[error("hook {index}: unknown key `{key}`")]
    UnknownKey {
        /// The hook's number, counting from 1.
        index: u32,
        /// The key the hook carries.
        key: String,
    },
    /// Hook `index`: `timeout_s` is not a whole number of seconds, or
    /// is 0 or less.
    #[error(
        "hook {index}: `timeout_s` is {timeout}, but it must be a whole number of seconds from 1 to 3600"
    )]
    BadTimeout {
        /// The hook's number, counting from 1.
        index: u32,
        /// The time limit as the file wrote it.
        timeout: String,
    },
}

/// One hook of the file: a command, the moment that asks for it, and
/// its time limit. It comes out of [`HookList::parse`] only; the parse
/// is where every check lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hook {
    /// The moment that runs the hook.
    pub(crate) event: Moment,
    /// The command, as `/bin/sh -c <command>` runs it.
    pub(crate) command: String,
    /// The hook's own time limit, in seconds.
    pub(crate) timeout_s: u64,
}

/// The `[[hooks]]` tables of `omatik.toml`, in the order of the file.
/// With no table there are no hooks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookList {
    hooks: Vec<Hook>,
}

/// The file's shape, as far as this crate reads it. Every other key at
/// the top is another part's and is left alone.
#[derive(Debug, Default, Deserialize)]
struct Document {
    /// The `hooks` key as the file wrote it, or none: its shape is
    /// checked before any table is read, so a key of the wrong shape
    /// says so by its name.
    #[serde(default)]
    hooks: Option<toml::Value>,
}

/// The keys a hook may carry.
const HOOK_KEYS: [&str; 3] = ["event", "command", "timeout_s"];

/// The four moments, as the file and the hook's JSON spell them.
const MOMENT_WORDS: [(Moment, &str); 4] = [
    (Moment::RunStarted, "run_started"),
    (Moment::BeforeTool, "before_tool"),
    (Moment::AfterTool, "after_tool"),
    (Moment::RunFinished, "run_finished"),
];

/// The moment one of the four words names.
fn moment_from_word(word: &str) -> Option<Moment> {
    MOMENT_WORDS
        .iter()
        .find(|(_, known)| *known == word)
        .map(|(moment, _)| *moment)
}

/// The word one moment is spelled with, in the file and in the JSON a
/// hook is given. The core's `Moment` is a closed list of four, so a
/// `match` on it needs no fallback word.
pub(crate) fn moment_word(moment: Moment) -> &'static str {
    match moment {
        Moment::RunStarted => "run_started",
        Moment::BeforeTool => "before_tool",
        Moment::AfterTool => "after_tool",
        Moment::RunFinished => "run_finished",
    }
}

/// A hook's number, counting from 1, as the errors spell it.
fn hook_number(position: usize) -> u32 {
    // A file with more hooks than fit in 32 bits is beyond absurd; the
    // number of the last of them would be wrong, and the run is out of
    // memory long before.
    u32::try_from(position).map_or(u32::MAX, |position| position.saturating_add(1))
}

impl HookList {
    /// Reads the hooks out of the text of `omatik.toml`. A mistake in
    /// the text is an error, never a hook that is skipped.
    ///
    /// # Errors
    /// When the text is not valid TOML, or when a hook breaks one of
    /// this module's checks; the error names the hook by its number,
    /// counting from 1. A hook is refused when its `event` is missing
    /// or none of the four words, its `command` is missing, not text
    /// or blank, it carries a key this module does not know, or its
    /// `timeout_s` is not a whole number of seconds, is 0 or less, or
    /// is over 3,600.
    pub fn parse(text: &str) -> Result<Self, HooksError> {
        let document: Document = toml::from_str(text)?;
        let tables = match document.hooks {
            // No `[[hooks]]` table: there are no hooks.
            None => Vec::new(),
            Some(toml::Value::Array(tables)) => tables,
            // A key of the wrong shape says so by its name; the file
            // itself is valid TOML.
            Some(_) => return Err(HooksError::BadHooks),
        };
        let mut hooks = Vec::with_capacity(tables.len());
        for (position, table) in tables.into_iter().enumerate() {
            // A member of the list that is not a table is the same
            // wrong shape as a key that is no list at all: the match
            // takes the table as it is consumed, and nothing is
            // cloned.
            let table = match table {
                toml::Value::Table(table) => table,
                _ => return Err(HooksError::BadHooks),
            };
            hooks.push(hook_from_table(table, hook_number(position))?);
        }
        Ok(Self { hooks })
    }

    /// The hooks, in the order of the file.
    pub fn hooks(&self) -> &[Hook] {
        &self.hooks
    }

    /// Whether there are no hooks, so the adapter has nothing to run.
    pub fn is_empty(&self) -> bool {
        self.hooks.is_empty()
    }
}

/// One hook table of the file, with its number for the errors.
fn hook_from_table(mut table: toml::Table, number: u32) -> Result<Hook, HooksError> {
    for key in table.keys() {
        if !HOOK_KEYS.contains(&key.as_str()) {
            return Err(HooksError::UnknownKey {
                index: number,
                key: key.clone(),
            });
        }
    }
    let word = match table.remove("event") {
        None => return Err(HooksError::MissingEvent { index: number }),
        Some(value) => value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned),
    };
    let event = moment_from_word(&word).ok_or(HooksError::UnknownEvent {
        index: number,
        event: word,
    })?;
    let command = match table.remove("command") {
        None => return Err(HooksError::MissingCommand { index: number }),
        Some(value) => match value.as_str() {
            // A command that is empty or blank names nothing, and is
            // refused like one that is missing.
            Some(command) if !command.trim().is_empty() => command.to_owned(),
            _ => return Err(HooksError::BadCommand { index: number }),
        },
    };
    let timeout_s = match table.remove("timeout_s") {
        None => DEFAULT_TIMEOUT_SECS,
        Some(value) => match value.as_integer() {
            Some(seconds)
                if seconds > 0
                    && seconds <= i64::try_from(MAX_TIMEOUT_SECS).unwrap_or(i64::MAX) =>
            {
                u64::try_from(seconds).map_err(|_| HooksError::BadTimeout {
                    index: number,
                    timeout: value.to_string(),
                })?
            }
            _ => {
                return Err(HooksError::BadTimeout {
                    index: number,
                    timeout: value.to_string(),
                });
            }
        },
    };
    Ok(Hook {
        event,
        command,
        timeout_s,
    })
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_TIMEOUT_SECS, HookList, HooksError};
    use omatik_core::adapter::Moment;

    /// A parse error says where and why, and shows no line of the file:
    /// the broken line holds a command a test made up, and it is not
    /// shown. A slip on a line that holds a key must not print the
    /// line, to a terminal, a log or a client.
    #[test]
    fn a_parse_error_says_where_and_why_and_no_line_of_the_file() {
        let error = HookList::parse(
            "[[hooks]]\nevent = \"run_started\"\ncommand = \"helper FAKE-0123456789\n",
        )
        .expect_err("a line that does not parse is an error");
        let shown = error.to_string();
        assert!(
            shown.contains("TOML parse error at line 3, column"),
            "the line and the column are named: {shown}"
        );
        assert!(
            !shown.contains("FAKE-0123456789"),
            "the made-up text is not shown: {shown}"
        );
        assert!(
            !shown.contains("command ="),
            "the file's own line is not shown: {shown}"
        );
    }

    /// The cut of the copy: `not_valid_toml_message` takes a TOML
    /// error whose reason echoes a wrong-typed value, and the value is
    /// not in what it gives. A wrong type cannot reach the TOML reader
    /// through `parse` (the document holds its one key in any shape),
    /// so the error is read here into a struct of the test's own.
    #[test]
    fn the_cut_takes_the_value_of_a_wrong_type_out() {
        #[derive(Debug, serde::Deserialize)]
        #[allow(dead_code, reason = "the field is named so the key is read")]
        struct Typed {
            timeout_s: Vec<String>,
        }
        let error = toml::from_str::<Typed>("timeout_s = \"FAKE-0123456789\"")
            .expect_err("a string where a list belongs is a type error");
        let shown = super::not_valid_toml_message(&error);
        assert!(
            shown.contains("TOML parse error at line 1, column"),
            "the line and the column are named: {shown}"
        );
        assert!(
            shown.contains("invalid type"),
            "the reason is named: {shown}"
        );
        assert!(
            !shown.contains("FAKE-0123456789"),
            "the value is not shown: {shown}"
        );
    }

    /// An unknown event is named by its hook's number and by the four
    /// events a hook takes, and the value the file wrote is not
    /// repeated: a value a file wrote is not printed back.
    #[test]
    fn an_unknown_event_names_the_accepted_events_and_not_the_value() {
        let error =
            HookList::parse("[[hooks]]\nevent = \"FAKE-0123456789\"\ncommand = \"echo x\"\n")
                .expect_err("an event that is none of the four words is an error");
        let shown = error.to_string();
        assert!(
            shown.contains("hook 1"),
            "the hook is named by its number: {shown}"
        );
        for word in ["run_started", "before_tool", "after_tool", "run_finished"] {
            assert!(
                shown.contains(word),
                "the accepted events are named: {shown}"
            );
        }
        assert!(
            !shown.contains("FAKE-0123456789"),
            "the value the file wrote is not repeated: {shown}"
        );
    }

    /// An `invalid value` reason is cut of its value too: the kind and
    /// the expectation are named, the digits are not. A wrong type
    /// cannot reach the TOML reader through `parse` (the document
    /// holds its one key in any shape), so the error here is one made
    /// by hand, the way serde's `custom` makes one.
    #[test]
    fn an_invalid_value_reason_is_cut_of_its_value_too() {
        use serde::de::Error as _;
        let error =
            toml::de::Error::custom("invalid value: integer `99999999999999999`, expected u32");
        let shown = super::not_valid_toml_message(&error);
        assert!(
            shown.contains("invalid value") && shown.contains("expected u32"),
            "the kind and the expectation are named: {shown}"
        );
        assert!(
            !shown.contains("99999999999999999"),
            "the value is not shown: {shown}"
        );
    }

    /// Three hooks are read with their moment, their command and their
    /// limit; one without `timeout_s` is built with 30.
    #[test]
    fn three_hooks_are_read_with_their_moment_command_and_limit() {
        let text = "\
[[hooks]]
event = \"run_started\"
command = \"echo started\"
timeout_s = 5

[[hooks]]
event = \"before_tool\"
command = \"./guard.sh\"

[[hooks]]
event = \"run_finished\"
command = \"./cleanup.sh\"
timeout_s = 120
";
        let list = HookList::parse(text).expect("the hooks parse");
        let hooks = list.hooks();
        assert_eq!(hooks.len(), 3);
        let first = hooks.first().expect("the first hook");
        assert_eq!(first.event, Moment::RunStarted);
        assert_eq!(first.command, "echo started");
        assert_eq!(first.timeout_s, 5);
        let second = hooks.get(1).expect("the second hook");
        assert_eq!(second.event, Moment::BeforeTool);
        assert_eq!(second.command, "./guard.sh");
        assert_eq!(second.timeout_s, DEFAULT_TIMEOUT_SECS, "no timeout_s is 30");
        let third = hooks.get(2).expect("the third hook");
        assert_eq!(third.event, Moment::RunFinished);
        assert_eq!(third.command, "./cleanup.sh");
        assert_eq!(third.timeout_s, 120);
    }

    /// Each of the four words names its moment.
    #[test]
    fn each_of_the_four_words_names_its_moment() {
        for (word, moment) in [
            ("run_started", Moment::RunStarted),
            ("before_tool", Moment::BeforeTool),
            ("after_tool", Moment::AfterTool),
            ("run_finished", Moment::RunFinished),
        ] {
            let text = format!("[[hooks]]\nevent = \"{word}\"\ncommand = \"echo hi\"\n");
            let list = HookList::parse(&text).expect("the hook parses");
            let hook = list.hooks().first().expect("the one hook");
            assert_eq!(hook.event, moment, "the word {word}");
        }
    }

    /// A mistake in the third of three hooks is an error that says
    /// "hook 3", for each of the four mistakes: an event that is none
    /// of the four words, a missing command, a key the hook does not
    /// know, and a `timeout_s` of 0 or less.
    #[test]
    fn each_mistake_in_the_third_hook_is_an_error_that_says_hook_3() {
        let good = "\
[[hooks]]
event = \"run_started\"
command = \"echo one\"

[[hooks]]
event = \"after_tool\"
command = \"echo two\"

";
        let unknown_event =
            format!("{good}[[hooks]]\nevent = \"whenever\"\ncommand = \"echo x\"\n");
        let error = HookList::parse(&unknown_event).expect_err("an unknown event is an error");
        assert!(matches!(error, HooksError::UnknownEvent { .. }), "{error}");
        assert!(error.to_string().contains("hook 3"), "{error}");

        let no_command = format!("{good}[[hooks]]\nevent = \"before_tool\"\n");
        let error = HookList::parse(&no_command).expect_err("a missing command is an error");
        assert!(
            matches!(error, HooksError::MissingCommand { .. }),
            "{error}"
        );
        assert!(error.to_string().contains("hook 3"), "{error}");

        let unknown_key =
            format!("{good}[[hooks]]\nevent = \"before_tool\"\ncommand = \"echo x\"\nfoo = 1\n");
        let error = HookList::parse(&unknown_key).expect_err("an unknown key is an error");
        assert!(matches!(error, HooksError::UnknownKey { .. }), "{error}");
        assert!(error.to_string().contains("hook 3"), "{error}");

        for seconds in ["0", "-5"] {
            let text = format!(
                "{good}[[hooks]]\nevent = \"before_tool\"\ncommand = \"echo x\"\ntimeout_s = {seconds}\n"
            );
            let error = HookList::parse(&text).expect_err("a time limit of 0 or less is an error");
            assert!(matches!(error, HooksError::BadTimeout { .. }), "{error}");
            assert!(error.to_string().contains("hook 3"), "{error}");
        }
    }

    /// A hook with no `event` is an error too: it can never be asked
    /// about a moment.
    #[test]
    fn a_hook_without_an_event_is_an_error_that_names_the_hook() {
        let error = HookList::parse("[[hooks]]\ncommand = \"echo x\"\n")
            .expect_err("a hook with no event is an error");
        assert!(matches!(error, HooksError::MissingEvent { .. }), "{error}");
        assert!(error.to_string().contains("hook 1"), "{error}");
    }

    /// The other keys are left alone: a document with `model`,
    /// `[[rules]]` and `[[hooks]]` parses, and one with no hooks gives
    /// none.
    #[test]
    fn the_other_keys_are_left_alone() {
        let text = "\
model = \"qwen3:8b\"

[[rules]]
tool = \"shell\"
decision = \"allow\"

[[hooks]]
event = \"before_tool\"
command = \"echo hi\"
";
        let list = HookList::parse(text).expect("the file parses");
        assert_eq!(list.hooks().len(), 1, "the one hook is read");
        let empty = HookList::parse("model = \"qwen3:8b\"\n").expect("the file parses");
        assert!(empty.is_empty(), "no hooks");
        assert!(empty.hooks().is_empty());
    }

    /// A `timeout_s` that is not a whole number of seconds is refused,
    /// naming the hook.
    #[test]
    fn a_timeout_s_that_is_not_a_number_of_seconds_is_refused() {
        let text =
            "[[hooks]]\nevent = \"before_tool\"\ncommand = \"echo x\"\ntimeout_s = \"soon\"\n";
        let error = HookList::parse(text).expect_err("a word is not a time limit");
        assert!(matches!(error, HooksError::BadTimeout { .. }), "{error}");
        assert!(error.to_string().contains("hook 1"), "{error}");
    }

    /// A `command` that is empty or blank names nothing, and is
    /// refused like one that is missing.
    #[test]
    fn an_empty_or_blank_command_is_refused() {
        for command in ["", "   "] {
            let text = format!("[[hooks]]\nevent = \"before_tool\"\ncommand = \"{command}\"\n");
            let error = HookList::parse(&text).expect_err("a blank command is refused");
            assert!(matches!(error, HooksError::BadCommand { .. }), "{error}");
            assert!(error.to_string().contains("hook 1"), "{error}");
        }
    }

    /// `timeout_s` is at most 3,600 seconds, the limit of the `shell`
    /// tool: a larger number is a mistake in that hook's table, the
    /// text naming the limit, and 3,600 itself is accepted.
    #[test]
    fn a_timeout_s_over_the_limit_is_refused_and_the_limit_itself_is_accepted() {
        let over = "[[hooks]]\nevent = \"before_tool\"\ncommand = \"echo x\"\ntimeout_s = 3601\n";
        let error = HookList::parse(over).expect_err("3,601 seconds is over the limit");
        assert!(matches!(error, HooksError::BadTimeout { .. }), "{error}");
        assert!(error.to_string().contains("hook 1"), "{error}");
        assert!(
            error.to_string().contains("3600"),
            "the text names the limit: {error}"
        );
        let at = "[[hooks]]\nevent = \"before_tool\"\ncommand = \"echo x\"\ntimeout_s = 3600\n";
        let list = HookList::parse(at).expect("3,600 seconds is the limit itself");
        assert_eq!(list.hooks().first().expect("the one hook").timeout_s, 3_600);
    }

    /// A `hooks` key that is not a list of tables says so by its name,
    /// instead of the file being called not valid TOML.
    #[test]
    fn a_hooks_key_of_the_wrong_shape_says_what_is_wrong() {
        let error = HookList::parse("hooks = 3\n").expect_err("a number is not a list of tables");
        assert!(
            error.to_string().contains("list of tables"),
            "the error says what is wrong: {error}"
        );
        assert!(
            !error.to_string().contains("not valid TOML"),
            "the file is valid TOML: {error}"
        );
    }

    /// The default time limit is 30 seconds, spelled out once: a hook
    /// without `timeout_s` is built with it.
    #[test]
    fn the_default_time_limit_is_thirty_seconds() {
        assert_eq!(DEFAULT_TIMEOUT_SECS, 30);
        let list = HookList::parse("[[hooks]]\nevent = \"after_tool\"\ncommand = \"echo x\"\n")
            .expect("the hook parses");
        assert_eq!(
            list.hooks().first().expect("the one hook").timeout_s,
            DEFAULT_TIMEOUT_SECS
        );
    }
}
