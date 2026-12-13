//! Saves every event of a run and reads a run back: the audit, and
//! sessions that save and resume.
//!
//! Plain text, one file per run under the store's directory:
//! `sessions/<run id>.jsonl`. The lines are exactly the run's event
//! stream, so a session file is the same bytes `omatik run --format json`
//! printed. Nothing is deleted and nothing is changed once it is saved.
//!
//! The directory is handed in; this crate never reads the environment to
//! find it.

#![warn(missing_docs)]

pub mod paths;
pub mod read;

mod write;

#[cfg(test)]
mod testdir;

use std::ops::RangeInclusive;
use std::path::PathBuf;

use omatik_core::adapter::{AdapterError, BoxFut, Store};
use omatik_core::event::Event;

use crate::paths::ensure_dir;

/// Everything that can go wrong in the store. A mistake in a saved line's
/// text is an error, never a run that is quietly left out.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    /// A filesystem operation on `path` failed.
    #[error("{}: {source}", path.display())]
    Io {
        /// The path the operation was on.
        path: PathBuf,
        /// What the operating system said.
        #[source]
        source: std::io::Error,
    },
    /// A path given where a directory was wanted exists and is a file.
    #[error("not a directory: {}", path.display())]
    NotADirectory {
        /// The path that exists and is a file.
        path: PathBuf,
    },
    /// A path where a run's file was wanted exists and is not a regular
    /// file: a directory, a symbolic link, a first-in-first-out file. It
    /// is refused without being opened, so nothing is read through it
    /// and nothing is written through it.
    #[error("not a regular file: {}", path.display())]
    NotARegularFile {
        /// The path that exists and is not a regular file.
        path: PathBuf,
    },
    /// The lookup that finds the default place has neither `OMATIK_HOME`
    /// nor `HOME`.
    #[error("no home directory: neither OMATIK_HOME nor HOME has a value")]
    NoHomeDirectory,
    /// An event that cannot be written as its line. No event of a known
    /// kind today cannot; the shape keeps writing and reading uniform.
    #[error("the event cannot be written as a line: {source}")]
    UnwritableEvent {
        /// Why the event cannot be written.
        #[from]
        source: omatik_core::event::EventError,
    },
    /// The text is not a run id: 32 lower-case hex characters. What the
    /// error shows of the text is cut to 240 characters and has its
    /// control characters and format characters written as their escapes,
    /// the way the events module shows text that came from a line.
    #[error("not a run id: {}", sanitized(run))]
    BadRunId {
        /// The text that is not a run id.
        run: String,
    },
    /// A complete line of a stored run cannot be read.
    #[error("{run}: line {line}: {reason}")]
    BadLine {
        /// The run whose line cannot be read.
        run: String,
        /// The line's number, counting from 1.
        line: u64,
        /// What is wrong with the line.
        reason: String,
    },
    /// A complete line of a stored run is longer than a reader takes.
    #[error("{run}: line {line} is longer than 16 MiB")]
    LineTooLong {
        /// The run whose line is too long.
        run: String,
        /// The line's number, counting from 1.
        line: u64,
    },
    /// The text a resumed run names is not a run id: 32 lower-case hex
    /// characters, so no line of runs can be walked from it. What the
    /// error shows of the text is cut to 240 characters and has its
    /// control characters and format characters written as their escapes,
    /// the way `BadRunId` shows one.
    #[error("not a run id: {}", sanitized(resume))]
    NotARunId {
        /// The text that is not a run id.
        resume: String,
    },
    /// A run of the line of resumed runs is there and still cannot be
    /// read back into a conversation: a damaged store is heard, the
    /// way the cli hears one. A run of the line that is gone is a
    /// normal thing, and ends the walk without a word; a run that is
    /// there and still cannot be read back is this error.
    #[error("{run}: the events do not hold a conversation: {source}")]
    UnreadableConversation {
        /// The run whose events hold no conversation.
        run: String,
        /// Why the events hold no conversation.
        #[source]
        source: omatik_core::conversation::ConversationError,
    },
    /// The run's file ends behind a half line, and nothing is appended
    /// behind one: a line written there would leave the half line in
    /// the middle of the file, and the run could not be read from that
    /// line on. The append is refused and the file is left exactly as
    /// it was; nothing repairs it, and the half line stays the file's
    /// last line, so the run can still be read up to it.
    #[error("{run}: line {line} ends in a half line; nothing is appended behind it")]
    HalfLine {
        /// The run whose file ends in a half line.
        run: String,
        /// The half line's number, counting from 1.
        line: u64,
    },
}

/// The plain-text store. One file per run under its directory:
/// `sessions/<run id>.jsonl`, holding the run's event stream, one event
/// per line. A store never deletes and never changes what is saved.
#[derive(Debug, Clone)]
pub struct SessionStore {
    root: PathBuf,
}

impl SessionStore {
    /// Opens the store at `root`. The directory is created when it is
    /// missing, and its `sessions/` directory under it, each with mode
    /// `0700`: sessions hold prompts, code and outputs, and nobody else is
    /// meant to read them.
    ///
    /// # Errors
    /// When `root` exists and is a file, or a directory cannot be created.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let root = root.into();
        ensure_dir(&root)?;
        ensure_dir(&root.join("sessions"))?;
        Ok(Self { root })
    }
}

pub mod prelude {
    //! The items a user of `omatik-store` almost always names.

    pub use crate::paths::default_dir;
    pub use crate::read::{RunSummary, SummaryStatus};
    pub use crate::{SessionStore, StoreError};
}

/// The longest text an error shows of caller-supplied text, the `...` it
/// ends with when cut included.
const ERROR_TEXT_LIMIT: usize = 240;

/// The characters an error keeps before the `...` it ends with when cut.
const ERROR_TEXT_KEPT: usize = 237;

/// The format characters, the general category `Cf` of Unicode 18.0.0, as
/// the ranges of code points that hold them: 170 characters in 21 ranges,
/// from U+00AD to U+E007F. A copy of the events module's table, for the
/// reason `sanitized` is a copy: `omatik-core` exports neither.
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

/// The text an error shows of text a caller handed in: its control
/// characters and its format characters written as their escape
/// ([`is_escaped`] says which), nothing else changed, and the whole cut
/// to [`ERROR_TEXT_LIMIT`] characters with a `...` at the end when it was
/// cut. The same shape the events module gives text that came from a
/// line; a copy, because `omatik-core` does not export it.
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

/// The store fills the core's `Store` slot: events are appended to the
/// run's file, and the core reads a run back as its lines.
impl Store for SessionStore {
    fn save(&self, event: &Event) -> BoxFut<'static, Result<(), AdapterError>> {
        let result = self
            .append(event)
            .map_err(|error| AdapterError::new(error.to_string()));
        Box::pin(std::future::ready(result))
    }

    fn lines(&self, run: &str) -> BoxFut<'static, Result<Vec<String>, AdapterError>> {
        let result = self
            .read_lines(run)
            .map_err(|error| AdapterError::new(error.to_string()));
        Box::pin(std::future::ready(result))
    }
}

#[cfg(test)]
mod tests {
    use crate::FORMAT_CHARACTERS;
    use crate::StoreError;

    /// A bad run id comes from a caller, and what an error shows of it
    /// must not carry a terminal escape or 640 bytes of it: the text is
    /// cut and its control characters are written as their escapes, the
    /// way the events module shows text that came from a line.
    #[test]
    fn a_bad_run_id_is_cut_and_its_control_characters_are_escaped() {
        let run = format!("{}\u{1b}[31m", "x".repeat(640));
        let error = StoreError::BadRunId { run };
        let shown = error.to_string();
        assert!(
            !shown.contains('\u{1b}'),
            "the text holds a raw escape: {shown:?}"
        );
        assert!(shown.starts_with("not a run id: "));
        assert!(shown.ends_with("..."), "the text was not cut: {shown:?}");
        assert!(
            shown.chars().count() <= 240 + "not a run id: ".chars().count(),
            "the text is longer than the cut allows: {shown:?}"
        );
    }

    /// What an error shows of a bad run id holds no format character
    /// either, the way the events module shows text that came from a
    /// line: U+202E would read the rest of the line reversed on a
    /// terminal, and U+200B and U+FEFF are characters a reader does not
    /// see. Each comes out as its escape, the way a control character
    /// does.
    #[test]
    fn an_error_text_holds_no_format_character() {
        let error = StoreError::BadRunId {
            run: "pro\u{202e}m\u{200b}p\u{feff}t".to_owned(),
        };
        assert_eq!(
            error.to_string(),
            "not a run id: pro\\u{202e}m\\u{200b}p\\u{feff}t"
        );
    }

    /// A combining mark, a quote and a backslash are no format character
    /// and stay as they are: they are part of honest text, and none of
    /// them changes how a line reads. The error of a resumed run that is
    /// no run id shows the same text.
    #[test]
    fn a_combining_mark_quotes_and_a_backslash_stay_as_they_are() {
        let error = StoreError::NotARunId {
            resume: "caf\u{301} \"x\" \\ y".to_owned(),
        };
        assert_eq!(error.to_string(), "not a run id: caf\u{301} \"x\" \\ y");
    }

    /// The table of format characters is whole, by what the toolchain
    /// says of its own: `unicode_data.rs` names 170 code points in 21
    /// ranges, from U+00AD to the one before U+E0080, and
    /// `char::escape_debug` writes each of them as an escape. A range
    /// taken out of the table, or one put in, turns this red on the
    /// counts, and a character put in that the toolchain prints as it is
    /// turns it red on the escape.
    #[test]
    fn the_table_of_format_characters_is_whole() {
        let characters: Vec<char> = FORMAT_CHARACTERS
            .iter()
            .flat_map(|range| range.clone())
            .collect();
        assert_eq!(FORMAT_CHARACTERS.len(), 21, "ranges");
        assert_eq!(characters.len(), 170, "characters");
        assert_eq!(characters.first(), Some(&'\u{ad}'));
        assert_eq!(characters.last(), Some(&'\u{e007f}'));
        for character in &characters {
            assert_ne!(
                character.escape_debug().collect::<String>(),
                character.to_string(),
                "{character:?} is written as it is"
            );
        }
    }

    /// The no-home message says a value is what is missing, not that the
    /// variables are unset: both set and empty is the case too, and the
    /// cli's own error carries the same words.
    #[test]
    fn the_no_home_message_says_a_value_is_what_is_missing() {
        let shown = StoreError::NoHomeDirectory.to_string();
        assert!(
            shown.contains("has a value"),
            "says what is missing: {shown}"
        );
        assert!(
            shown.contains("OMATIK_HOME") && shown.contains("HOME"),
            "names the two variables: {shown}"
        );
    }
}
