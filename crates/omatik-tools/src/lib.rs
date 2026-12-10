//! The tools every install has: read a file, write or edit a file, run a
//! shell command. They fill the core's `Tools` slot
//! (`omatik_core::adapter::Tools`), so a run gets them by handing one
//! [`Builtin`] in as its tools.
//!
//! Every tool takes its arguments as JSON and answers with plain text
//! and an error flag. The arguments come from the model, so they are
//! untrusted input: no file in this crate indexes or unwraps on them,
//! and its arithmetic is checked.
//!
//! A relative path is taken from the run's working directory, which the
//! [`Builtin`] is handed. A cap sits on everything a tool returns.
//!
//! The futures of this crate are polled inside a tokio 1.x runtime with
//! its time driver on (`enable_all`). Polled outside one, every call
//! panics: there is no reactor running.
#![warn(missing_docs)]
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::path::{Path, PathBuf};
use std::time::Instant;

use omatik_core::adapter::{CallRequest, Cancel, ToolOutcome, ToolSpec, Tools, ToolsReady};
use serde_json::Value;

mod edit_file;
mod read_file;
mod shell;
mod write_file;

pub mod env;

#[cfg(test)]
mod testdir;

pub mod prelude {
    //! The items a user of `omatik-tools` almost always names.

    pub use crate::env::command_environment;
    pub use crate::{Builtin, ToolError};
}

/// How many lines one `read_file` call returns at most.
pub(crate) const MAX_LINES: u32 = 2_000;

/// How many bytes one `read_file` answer holds at most.
pub(crate) const BYTE_CAP: usize = 64 * 1024;

/// How many bytes of a file are scanned for a NUL byte before the file
/// is called binary.
pub(crate) const BINARY_SCAN_BYTES: usize = 8 * 1024;

/// Everything a built-in tool can say went wrong.
///
/// The text goes to the model as the tool result's error: it says what
/// was tried and what went wrong, in one sentence, because the model is
/// the one who reads it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ToolError {
    /// A required argument is missing, or is not of the type the tool
    /// reads.
    #[error("{tool}: the argument `{name}` is missing or has the wrong type")]
    MissingArgument {
        /// The tool that missed it.
        tool: &'static str,
        /// The argument's name.
        name: &'static str,
    },
    /// A number the call gave is not a whole number from 1 to the
    /// tool's cap.
    #[error("{tool}: `{name}` must be a whole number from 1 to {max}")]
    Limit {
        /// The tool that read it.
        tool: &'static str,
        /// The argument's name.
        name: &'static str,
        /// The largest value the tool takes.
        max: u64,
    },
    /// A number the call gave is below 1.
    #[error("{tool}: `{name}` must be a whole number of 1 or more")]
    Minimum {
        /// The tool that read it.
        tool: &'static str,
        /// The argument's name.
        name: &'static str,
    },
    /// A path could not be used: what was tried, and what the system
    /// said.
    #[error("{tool}: `{path}`: {cause}")]
    File {
        /// The tool that used the path.
        tool: &'static str,
        /// The path as the call gave it.
        path: String,
        /// What the system said.
        cause: String,
    },
    /// A file holds bytes that are not text: a NUL byte in its first
    /// 8 KiB.
    #[error("{tool}: `{path}` looks like a binary file: there is a NUL byte in its first 8 KiB")]
    BinaryFile {
        /// The tool that read the file.
        tool: &'static str,
        /// The path as the call gave it.
        path: String,
    },
    /// A file is text to look at but is not UTF-8.
    #[error("{tool}: `{path}` is not UTF-8 text")]
    NotUtf8 {
        /// The tool that read the file.
        tool: &'static str,
        /// The path as the call gave it.
        path: String,
    },
    /// `old_string` was not found exactly once and `replace_all` did
    /// not ask for every match: the count is what the file holds.
    #[error(
        "{tool}: `old_string` was found {count} times in `{path}`; \
         the edit changes one place, or every place with replace_all"
    )]
    Matches {
        /// The tool that edits.
        tool: &'static str,
        /// The path as the call gave it.
        path: String,
        /// How many times the text was found.
        count: usize,
    },
    /// A command could not be started at all: what was tried, and what
    /// the system said.
    #[error("{tool}: `{command}` could not start: {cause}")]
    Spawn {
        /// The tool that runs commands.
        tool: &'static str,
        /// The command as the call gave it.
        command: String,
        /// What the system said.
        cause: String,
    },
    /// The run asked for a tool this crate does not have.
    #[error("no built-in tool is named `{name}`")]
    UnknownTool {
        /// The name as the call gave it.
        name: String,
    },
}

/// What one tool answered, before the wrapper times it and hands it to
/// the run as a [`ToolOutcome`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Answer {
    /// What the tool wrote.
    pub(crate) output: String,
    /// What the tool said went wrong while it still has an answer, or
    /// none.
    pub(crate) error: Option<String>,
    /// Whether a cap cut the answer short.
    pub(crate) truncated: bool,
}

impl Answer {
    /// An answer with text, no error and nothing cut.
    pub(crate) fn plain(output: String) -> Self {
        Self {
            output,
            error: None,
            truncated: false,
        }
    }
}

/// The built-in tools. They fill the core's `Tools` slot.
pub struct Builtin {
    /// The run's working directory: where a relative path is taken
    /// from.
    cwd: PathBuf,
    /// The environment a command is given, filtered with
    /// [`command_environment`](env::command_environment). Empty means a
    /// command gets none, so a handoff that is forgotten cannot leak
    /// omatik's own environment.
    environment: Vec<(String, String)>,
}

impl Builtin {
    /// The built-in tools working in `cwd`, the run's working
    /// directory.
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            environment: Vec::new(),
        }
    }

    /// The environment a command is given. Hand what
    /// [`command_environment`](env::command_environment) gives; without
    /// it, a command gets an empty environment. With no `PATH` handed,
    /// `/bin/sh` falls back to its own default, which on a Mac ends
    /// with the working directory, so a host always hands a `PATH`.
    pub fn with_environment(mut self, environment: Vec<(String, String)>) -> Self {
        self.environment = environment;
        self
    }

    /// The specs of the tools built so far.
    fn specs(&self) -> Vec<ToolSpec> {
        vec![
            read_file::spec(),
            write_file::spec(),
            edit_file::spec(),
            shell::spec(),
        ]
    }
}

impl Tools for Builtin {
    fn ready(&self) -> omatik_core::adapter::BoxFut<'static, ToolsReady> {
        let tools = self.specs();
        Box::pin(std::future::ready(ToolsReady {
            tools,
            problems: Vec::new(),
        }))
    }

    fn read_only(&self, name: &str) -> bool {
        name == read_file::NAME
    }

    fn run(
        &self,
        request: &CallRequest,
        cancel: Cancel,
    ) -> omatik_core::adapter::BoxFut<'static, ToolOutcome> {
        let started = Instant::now();
        let cwd = self.cwd.clone();
        let environment = self.environment.clone();
        let name = request.tool.clone();
        let arguments = request.arguments.clone();
        Box::pin(async move {
            let answer = run_one(&name, &arguments, &cwd, &environment, &cancel).await;
            let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            match answer {
                Ok(answer) => ToolOutcome {
                    output: answer.output,
                    error: answer.error,
                    duration_ms,
                    truncated: answer.truncated,
                },
                Err(error) => ToolOutcome {
                    output: String::new(),
                    error: Some(error.to_string()),
                    duration_ms,
                    truncated: false,
                },
            }
        })
    }
}

/// Runs one call by name. An unknown name is an error.
async fn run_one(
    name: &str,
    arguments: &serde_json::Map<String, Value>,
    cwd: &Path,
    environment: &[(String, String)],
    cancel: &Cancel,
) -> Result<Answer, ToolError> {
    match name {
        edit_file::NAME => edit_file::run(arguments, cwd).await,
        read_file::NAME => read_file::run(arguments, cwd).await,
        shell::NAME => shell::run(arguments, cwd, environment, cancel).await,
        write_file::NAME => write_file::run(arguments, cwd).await,
        other => Err(ToolError::UnknownTool {
            name: other.to_owned(),
        }),
    }
}

/// One string argument out of the call's arguments.
pub(crate) fn string_arg<'a>(
    arguments: &'a serde_json::Map<String, Value>,
    tool: &'static str,
    name: &'static str,
) -> Result<&'a str, ToolError> {
    arguments
        .get(name)
        .and_then(Value::as_str)
        .ok_or(ToolError::MissingArgument { tool, name })
}

/// A number the call gave, or the default: a whole number from 1 to
/// `max`. A value of 0 is refused: a limit of nothing is a mistake,
/// never a wish.
pub(crate) fn limit_from(
    value: Option<&Value>,
    default: u32,
    max: u32,
    tool: &'static str,
    name: &'static str,
) -> Result<u32, ToolError> {
    match value {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .and_then(|number| u32::try_from(number).ok())
            .filter(|number| (1..=max).contains(number))
            .ok_or(ToolError::Limit {
                tool,
                name,
                max: u64::from(max),
            }),
    }
}

/// A whole number of 1 or more the call gave, or the default.
pub(crate) fn offset_from(
    value: Option<&Value>,
    default: u64,
    tool: &'static str,
    name: &'static str,
) -> Result<u64, ToolError> {
    match value {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .filter(|number| *number >= 1)
            .ok_or(ToolError::Minimum { tool, name }),
    }
}

/// A path as the call gave it, taken from the run's working directory
/// when it is relative. An absolute path is used as it is.
pub(crate) fn resolve(cwd: &Path, path: &str) -> PathBuf {
    let given = Path::new(path);
    if given.is_absolute() {
        given.to_path_buf()
    } else {
        cwd.join(given)
    }
}

/// Opens a path without waiting, and refuses what was opened when it
/// is not a regular file. The options carry `O_NONBLOCK`, so the open
/// of a fifo answers at once instead of waiting for the other end;
/// the judgment is made on the file that was opened, so a path
/// swapped for a fifo between the check and the open cannot turn the
/// call into a wait. What the options open is the caller's to say:
/// read, or write with create and truncate.
pub(crate) fn open_regular(
    full: &Path,
    options: &std::fs::OpenOptions,
    tool: &'static str,
    shown_path: &str,
) -> Result<std::fs::File, ToolError> {
    let file = options.open(full).map_err(|cause| ToolError::File {
        tool,
        path: shown_path.to_owned(),
        cause: cause.to_string(),
    })?;
    let metadata = file.metadata().map_err(|cause| ToolError::File {
        tool,
        path: shown_path.to_owned(),
        cause: cause.to_string(),
    })?;
    if metadata.is_dir() {
        return Err(ToolError::File {
            tool,
            path: shown_path.to_owned(),
            cause: "it is a directory, not a file".to_owned(),
        });
    }
    if !metadata.is_file() {
        return Err(ToolError::File {
            tool,
            path: shown_path.to_owned(),
            cause: "it is not a regular file".to_owned(),
        });
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::{TestDir, block_on};
    use std::future::Future;

    /// Runs one future of a test that brings no runtime of its own.
    pub fn wait<T>(future: impl Future<Output = T>) -> T {
        block_on(future)
    }

    fn a_call(tool: &str, arguments: serde_json::Value) -> CallRequest {
        CallRequest {
            call: "call_1".to_owned(),
            tool: tool.to_owned(),
            arguments: arguments.as_object().cloned().unwrap_or_default(),
        }
    }

    fn run_tool(builtin: &Builtin, call: &CallRequest) -> ToolOutcome {
        wait(builtin.run(call, Cancel::new()))
    }

    /// Getting ready lists the tools built so far and no problem.
    #[test]
    fn getting_ready_lists_the_tools_built_so_far_and_no_problem() {
        let builtin = Builtin::new("/tmp");
        let ready = wait(builtin.ready());
        assert_eq!(ready.problems, Vec::<String>::new());
        assert_eq!(ready.tools.len(), 4);
        let read = ready.tools.first().expect("the first tool");
        assert_eq!(read.name, "read_file");
        assert!(read.read_only, "read_file changes nothing it works on");
        assert!(read.schema.is_object(), "the schema is a JSON object");
        let write = ready.tools.get(1).expect("the second tool");
        assert_eq!(write.name, "write_file");
        assert!(!write.read_only, "write_file changes the file it writes");
        let edit = ready.tools.get(2).expect("the third tool");
        assert_eq!(edit.name, "edit_file");
        assert!(!edit.read_only, "edit_file changes the file it edits");
        let shell = ready.tools.get(3).expect("the fourth tool");
        assert_eq!(shell.name, "shell");
        assert!(!shell.read_only, "shell runs a command");
    }

    /// `read_file` is the only read-only tool; every other name reads
    /// as one that changes things.
    #[test]
    fn read_file_is_the_only_read_only_tool() {
        let builtin = Builtin::new("/tmp");
        assert!(builtin.read_only("read_file"));
        assert!(!builtin.read_only("write_file"));
        assert!(!builtin.read_only("nope"));
    }

    /// Every schema is valid JSON and names exactly the arguments its
    /// tool reads; the required arguments are the ones without a
    /// default. One test for the four.
    #[test]
    fn every_schema_names_exactly_the_arguments_its_tool_reads() {
        let expected: &[(&str, &[&str], &[&str])] = &[
            ("read_file", &["limit", "offset", "path"], &["path"]),
            ("write_file", &["content", "path"], &["content", "path"]),
            (
                "edit_file",
                &["new_string", "old_string", "path", "replace_all"],
                &["new_string", "old_string", "path"],
            ),
            ("shell", &["command", "cwd", "timeout"], &["command"]),
        ];
        let builtin = Builtin::new("/tmp");
        let ready = wait(builtin.ready());
        assert_eq!(ready.tools.len(), expected.len());
        for (spec, (name, properties, required)) in ready.tools.iter().zip(expected) {
            assert_eq!(spec.name, *name, "the tools are listed in order");
            let object = spec.schema.as_object().expect("the schema is an object");
            assert_eq!(object.get("type").and_then(Value::as_str), Some("object"));
            let given_properties = object
                .get("properties")
                .and_then(Value::as_object)
                .expect("the schema names its properties");
            let mut property_names: Vec<&str> =
                given_properties.keys().map(String::as_str).collect();
            property_names.sort_unstable();
            assert_eq!(
                property_names, *properties,
                "the schema of {name} names exactly its arguments"
            );
            let mut given_required: Vec<Option<&str>> = object
                .get("required")
                .and_then(Value::as_array)
                .expect("the schema names its required arguments")
                .iter()
                .map(Value::as_str)
                .collect();
            given_required.sort_unstable();
            let wanted_required: Vec<Option<&str>> =
                required.iter().map(|name| Some(*name)).collect();
            assert_eq!(
                given_required, wanted_required,
                "the schema of {name} requires exactly the arguments without a default"
            );
        }
    }

    /// An unknown tool name is an error, and the error names it.
    #[test]
    fn an_unknown_tool_name_is_an_error() {
        let builtin = Builtin::new("/tmp");
        let outcome = run_tool(&builtin, &a_call("nope", serde_json::json!({})));
        let error = outcome.error.expect("an unknown name is an error");
        assert!(error.contains("nope"), "the name is named: {error}");
        assert_eq!(outcome.output, "");
        assert!(!outcome.truncated);
    }

    /// A `read_file` call runs through the dispatch: the file's lines
    /// come back numbered, with no error.
    #[test]
    fn read_file_runs_through_the_dispatch() {
        let dir = TestDir::new();
        dir.write("notes.txt", "alpha\nbeta\n");
        let builtin = Builtin::new(dir.path());
        let outcome = run_tool(
            &builtin,
            &a_call("read_file", serde_json::json!({ "path": "notes.txt" })),
        );
        assert_eq!(outcome.error, None);
        assert_eq!(outcome.output, "1: alpha\n2: beta\n");
        assert!(!outcome.truncated);
    }

    /// A `write_file` call runs through the dispatch: the file is there
    /// after the call.
    #[test]
    fn write_file_runs_through_the_dispatch() {
        let dir = TestDir::new();
        let builtin = Builtin::new(dir.path());
        let outcome = run_tool(
            &builtin,
            &a_call(
                "write_file",
                serde_json::json!({ "path": "made.txt", "content": "made" }),
            ),
        );
        assert_eq!(outcome.error, None);
        assert_eq!(
            std::fs::read_to_string(dir.file("made.txt")).expect("the file exists"),
            "made"
        );
    }

    /// An `edit_file` call runs through the dispatch: the text is
    /// replaced.
    #[test]
    fn edit_file_runs_through_the_dispatch() {
        let dir = TestDir::new();
        dir.write("notes.txt", "one two\n");
        let builtin = Builtin::new(dir.path());
        let outcome = run_tool(
            &builtin,
            &a_call(
                "edit_file",
                serde_json::json!({
                    "path": "notes.txt",
                    "old_string": "two",
                    "new_string": "three"
                }),
            ),
        );
        assert_eq!(outcome.error, None);
        assert_eq!(
            std::fs::read_to_string(dir.file("notes.txt")).expect("the file exists"),
            "one three\n"
        );
    }

    /// A `shell` call runs through the dispatch: what the command
    /// printed comes back with its exit status.
    #[test]
    fn shell_runs_through_the_dispatch() {
        let dir = TestDir::new();
        let builtin = Builtin::new(dir.path());
        let outcome = run_tool(
            &builtin,
            &a_call("shell", serde_json::json!({ "command": "echo through" })),
        );
        assert_eq!(outcome.error, None);
        assert_eq!(outcome.output, "through\nexit status: 0\n");
    }

    /// The duration of a call is measured, not a constant: a call that
    /// sleeps one second reports between 900 and 5,000. The sleep takes
    /// a whole number of seconds: a fractional one is not POSIX, and a
    /// BusyBox sleep without its fancy option errors on it.
    #[test]
    fn the_duration_of_a_call_is_measured() {
        let dir = TestDir::new();
        let builtin = Builtin::new(dir.path());
        let call = a_call("shell", serde_json::json!({ "command": "/bin/sleep 1" }));
        let outcome = wait(builtin.run(&call, Cancel::new()));
        assert_eq!(outcome.error, None);
        assert!(
            outcome.duration_ms >= 900,
            "the duration measures the sleep: {}",
            outcome.duration_ms
        );
        assert!(
            outcome.duration_ms <= 5_000,
            "the duration stays bounded: {}",
            outcome.duration_ms
        );
    }

    /// Makes a first-in-first-out file at the path.
    fn make_fifo(path: &Path) {
        let named = std::ffi::CString::new(path.to_string_lossy().as_bytes())
            .expect("the test path has no NUL byte");
        // SAFETY: makes the fifo node at the test's own path; nothing
        // is read or written through the call.
        let made = unsafe { libc::mkfifo(named.as_ptr(), 0o600) };
        assert_eq!(made, 0, "the fifo is made");
    }

    /// Opens a path the way the file tools open it: reading, without
    /// waiting.
    fn open_as_the_tools_open(full: &Path) -> Result<std::fs::File, ToolError> {
        use std::os::unix::fs::OpenOptionsExt;
        let mut options = std::fs::OpenOptions::new();
        options.read(true).custom_flags(libc::O_NONBLOCK);
        open_regular(full, &options, "read_file", "shown.txt")
    }

    /// The judgment on what was opened stands guard when a path is
    /// swapped for a fifo between the check and the open: a fifo with
    /// no other end, opened the way the tools open it (`O_NONBLOCK`, so
    /// the open answers at once), is refused with the guard's own
    /// words.
    #[test]
    fn what_was_opened_is_judged_a_fifo_is_refused() {
        let dir = TestDir::new();
        make_fifo(&dir.file("swapped.fifo"));
        let error = open_as_the_tools_open(&dir.file("swapped.fifo"))
            .expect_err("a fifo is refused once it is opened");
        let shown = error.to_string();
        assert!(shown.contains("not a regular file"), "{shown}");
    }

    /// A directory opened the way the tools open it is refused by the
    /// same judgment, with its own words.
    #[test]
    fn what_was_opened_is_judged_a_directory_is_refused() {
        let dir = TestDir::new();
        let error = open_as_the_tools_open(dir.path())
            .expect_err("a directory is refused once it is opened");
        let shown = error.to_string();
        assert!(shown.contains("it is a directory, not a file"), "{shown}");
    }

    /// A regular file opened the way the tools open it is given back.
    #[test]
    fn what_was_opened_is_judged_a_regular_file_is_opened() {
        let dir = TestDir::new();
        dir.write("plain.txt", "plain\n");
        let file = open_as_the_tools_open(&dir.file("plain.txt"))
            .expect("a regular file is opened");
        assert!(
            file.metadata().expect("the file is known").is_file(),
            "what came back is the file that was opened"
        );
    }
}
