//! `edit_file`: one exact piece of text in a file, replaced.
//!
//! `old_string` must appear exactly once in the file, unless
//! `replace_all` is true. Zero matches, or two, is an error and the
//! file is not touched. The answer says how many places were replaced
//! and on which line the first one is.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use omatik_core::adapter::ToolSpec;
use serde_json::Value;

use crate::{Answer, ToolError};

/// The tool's name, as the model spells it in a call.
pub(crate) const NAME: &str = "edit_file";

/// The tool's spec, written by hand.
pub(crate) fn spec() -> ToolSpec {
    ToolSpec {
        name: NAME.to_owned(),
        description: "Replace one exact piece of text in a file. `old_string` must appear \
            exactly once, or every time with replace_all. The answer says how many places \
            were replaced and on which line the first one is."
            .to_owned(),
        schema: schema(),
        read_only: false,
    }
}

/// The tool's arguments, as one JSON schema object.
fn schema() -> Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "path": {
                "type": "string",
                "description": "The file to edit. A relative path is taken from the working directory."
            },
            "old_string": {
                "type": "string",
                "description": "The exact text to replace. It must appear exactly once, unless replace_all is true."
            },
            "new_string": {
                "type": "string",
                "description": "The text that takes its place."
            },
            "replace_all": {
                "type": "boolean",
                "description": "Replace every occurrence instead of exactly one. Default false."
            }
        },
        "required": ["path", "old_string", "new_string"]
    })
}

/// Edits the file the call names.
pub(crate) async fn run(
    arguments: &serde_json::Map<String, Value>,
    cwd: &Path,
) -> Result<Answer, ToolError> {
    let path = crate::string_arg(arguments, NAME, "path")?;
    let old_string = crate::string_arg(arguments, NAME, "old_string")?;
    let new_string = crate::string_arg(arguments, NAME, "new_string")?;
    let replace_all = match arguments.get("replace_all") {
        None => false,
        Some(value) => value.as_bool().ok_or(ToolError::MissingArgument {
            tool: NAME,
            name: "replace_all",
        })?,
    };
    let full = crate::resolve(cwd, path);
    // The file work is blocking: it runs off the caller's loop.
    let shown_path = path.to_owned();
    let old_string = old_string.to_owned();
    let new_string = new_string.to_owned();
    tokio::task::spawn_blocking(move || {
        replace_text(&full, &shown_path, &old_string, &new_string, replace_all)
    })
    .await
    .map_err(|cause| ToolError::File {
        tool: NAME,
        path: path.to_owned(),
        cause: cause.to_string(),
    })?
}

/// Replaces the text in one file. The file is written only after the
/// checks pass, so a refused edit leaves it as it was.
fn replace_text(
    full: &Path,
    shown_path: &str,
    old_string: &str,
    new_string: &str,
    replace_all: bool,
) -> Result<Answer, ToolError> {
    // An empty old_string is found at every character boundary and
    // would insert the new text everywhere: it reads as missing, not
    // as an empty wish.
    if old_string.is_empty() {
        return Err(ToolError::MissingArgument {
            tool: NAME,
            name: "old_string",
        });
    }
    // A path that exists and is not a regular file, links followed, is
    // refused before anything is opened: a fifo would be read and wait
    // for a writer forever, and a device would be read.
    if let Ok(metadata) = std::fs::metadata(full) {
        if metadata.is_dir() {
            return Err(ToolError::File {
                tool: NAME,
                path: shown_path.to_owned(),
                cause: "it is a directory, not a file".to_owned(),
            });
        }
        if !metadata.is_file() {
            return Err(ToolError::File {
                tool: NAME,
                path: shown_path.to_owned(),
                cause: "it is not a regular file".to_owned(),
            });
        }
    }
    // The open does not wait (O_NONBLOCK), and what was opened is
    // judged too: a path swapped for a fifo between the check and the
    // open cannot hang the call waiting for a writer.
    let bytes = {
        let mut options = std::fs::OpenOptions::new();
        options.read(true).custom_flags(libc::O_NONBLOCK);
        let mut file = crate::open_regular(full, &options, NAME, shown_path)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|cause| ToolError::File {
                tool: NAME,
                path: shown_path.to_owned(),
                cause: cause.to_string(),
            })?;
        bytes
    };
    let text = String::from_utf8(bytes).map_err(|_| ToolError::NotUtf8 {
        tool: NAME,
        path: shown_path.to_owned(),
    })?;

    let count = text.matches(old_string).count();
    if count == 0 || (count > 1 && !replace_all) {
        return Err(ToolError::Matches {
            tool: NAME,
            path: shown_path.to_owned(),
            count,
        });
    }
    let first = text.find(old_string).unwrap_or_default();
    let first_line = text
        .get(..first)
        .unwrap_or_default()
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count()
        .checked_add(1)
        .expect("a line number fits usize");

    let edited = if replace_all {
        text.replace(old_string, new_string)
    } else {
        text.replacen(old_string, new_string, 1)
    };
    // The write back is a second open at the same path, judged the
    // same way: it does not wait, and what was opened is a regular
    // file or the call is refused.
    let mut options = std::fs::OpenOptions::new();
    options
        .write(true)
        .create(true)
        .truncate(true)
        .custom_flags(libc::O_NONBLOCK);
    let mut out = crate::open_regular(full, &options, NAME, shown_path)?;
    out.write_all(edited.as_bytes())
        .map_err(|cause| ToolError::File {
            tool: NAME,
            path: shown_path.to_owned(),
            cause: cause.to_string(),
        })?;

    let count = u32::try_from(count).unwrap_or(u32::MAX);
    let places = if count == 1 {
        "1 place".to_owned()
    } else {
        format!("{count} places")
    };
    Ok(Answer::plain(format!(
        "replaced {places}; the first one is on line {first_line}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::{TestDir, block_on};
    use std::time::Duration;

    fn as_map(arguments: serde_json::Value) -> serde_json::Map<String, Value> {
        arguments
            .as_object()
            .cloned()
            .expect("the test arguments are an object")
    }

    fn edit(dir: &TestDir, arguments: serde_json::Value) -> Result<Answer, ToolError> {
        block_on(run(&as_map(arguments), dir.path()))
    }

    /// One match is replaced, and the answer gives the count and the
    /// line of the first one.
    #[test]
    fn one_match_is_replaced_and_the_answer_gives_the_count_and_the_line() {
        let dir = TestDir::new();
        dir.write("notes.txt", "alpha\nbeta\ngamma\n");
        let answer = edit(
            &dir,
            serde_json::json!({
                "path": "notes.txt",
                "old_string": "beta",
                "new_string": "BETA"
            }),
        )
        .expect("the file is edited");
        assert_eq!(
            std::fs::read_to_string(dir.file("notes.txt")).expect("the file exists"),
            "alpha\nBETA\ngamma\n"
        );
        assert!(answer.output.contains("1 place"), "{}", answer.output);
        assert!(answer.output.contains("line 2"), "{}", answer.output);
    }

    /// No match is an error, and the file is as it was.
    #[test]
    fn no_match_is_an_error_and_the_file_is_as_it_was() {
        let dir = TestDir::new();
        dir.write("notes.txt", "alpha\nbeta\n");
        let error = edit(
            &dir,
            serde_json::json!({
                "path": "notes.txt",
                "old_string": "nope",
                "new_string": "anything"
            }),
        )
        .expect_err("nothing to replace is an error");
        let shown = error.to_string();
        assert!(shown.contains("0 times"), "{shown}");
        assert!(shown.contains("notes.txt"), "{shown}");
        assert_eq!(
            std::fs::read_to_string(dir.file("notes.txt")).expect("the file exists"),
            "alpha\nbeta\n"
        );
    }

    /// Two matches are an error without `replace_all`, and the file is
    /// as it was.
    #[test]
    fn two_matches_are_an_error_without_replace_all() {
        let dir = TestDir::new();
        dir.write("notes.txt", "alpha and alpha\n");
        let error = edit(
            &dir,
            serde_json::json!({
                "path": "notes.txt",
                "old_string": "alpha",
                "new_string": "one"
            }),
        )
        .expect_err("two matches are an error");
        let shown = error.to_string();
        assert!(shown.contains("2 times"), "{shown}");
        assert_eq!(
            std::fs::read_to_string(dir.file("notes.txt")).expect("the file exists"),
            "alpha and alpha\n"
        );
    }

    /// `replace_all` replaces every match, and the answer counts them
    /// and names the first one's line.
    #[test]
    fn replace_all_replaces_every_match() {
        let dir = TestDir::new();
        dir.write("notes.txt", "go\ngo\ngo\n");
        let answer = edit(
            &dir,
            serde_json::json!({
                "path": "notes.txt",
                "old_string": "go",
                "new_string": "went",
                "replace_all": true
            }),
        )
        .expect("the file is edited");
        assert_eq!(
            std::fs::read_to_string(dir.file("notes.txt")).expect("the file exists"),
            "went\nwent\nwent\n"
        );
        assert!(answer.output.contains("3 places"), "{}", answer.output);
        assert!(answer.output.contains("line 1"), "{}", answer.output);
    }

    /// An empty `old_string` is refused: it is found everywhere and
    /// would insert the new text at every character.
    #[test]
    fn an_empty_old_string_is_an_error() {
        let dir = TestDir::new();
        dir.write("notes.txt", "alpha\n");
        let error = edit(
            &dir,
            serde_json::json!({
                "path": "notes.txt",
                "old_string": "",
                "new_string": "anything"
            }),
        )
        .expect_err("an empty old_string is an error");
        let shown = error.to_string();
        assert!(shown.contains("old_string"), "{shown}");
        assert_eq!(
            std::fs::read_to_string(dir.file("notes.txt")).expect("the file exists"),
            "alpha\n"
        );
    }

    /// A path that exists and is not a regular file is refused without
    /// being opened: reading a fifo with no writer would wait forever,
    /// so the edit runs on its own thread with a time limit.
    #[test]
    fn a_path_that_is_not_a_regular_file_is_refused() {
        let dir = TestDir::new();
        make_fifo(&dir.file("pipe.fifo"));
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let answer = edit(
                &dir,
                serde_json::json!({
                    "path": "pipe.fifo",
                    "old_string": "a",
                    "new_string": "b"
                }),
            );
            let _ = sender.send(answer);
        });
        let answer = receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("the fifo is answered at once, not waited on");
        let error = answer.expect_err("a fifo is not edited");
        let shown = error.to_string();
        assert!(shown.contains("edit_file"), "{shown}");
        assert!(shown.contains("not a regular file"), "{shown}");
        assert!(shown.contains("pipe.fifo"), "the path is named: {shown}");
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

    /// An empty `old_string` is refused even with `replace_all`: it
    /// would insert the new text at every character boundary, and
    /// `replace_all` does not turn that into a wish.
    #[test]
    fn an_empty_old_string_is_refused_even_with_replace_all() {
        let dir = TestDir::new();
        dir.write("notes.txt", "alpha\n");
        let error = edit(
            &dir,
            serde_json::json!({
                "path": "notes.txt",
                "old_string": "",
                "new_string": "anything",
                "replace_all": true
            }),
        )
        .expect_err("an empty old_string with replace_all is an error");
        let shown = error.to_string();
        assert!(shown.contains("old_string"), "{shown}");
        assert_eq!(
            std::fs::read_to_string(dir.file("notes.txt")).expect("the file exists"),
            "alpha\n",
            "the file is as it was"
        );
    }

    /// The schema names exactly `path`, `old_string`, `new_string` and
    /// `replace_all`; the first three are required, and the tool is not
    /// read-only.
    #[test]
    fn the_schema_names_exactly_the_four_arguments() {
        let spec = spec();
        assert!(!spec.read_only);
        let object = spec.schema.as_object().expect("the schema is an object");
        let properties = object
            .get("properties")
            .and_then(Value::as_object)
            .expect("the schema names its properties");
        let mut names: Vec<&str> = properties.keys().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["new_string", "old_string", "path", "replace_all"]);
        let required: Vec<Option<&str>> = object
            .get("required")
            .and_then(Value::as_array)
            .expect("the schema names its required arguments")
            .iter()
            .map(Value::as_str)
            .collect();
        assert_eq!(required.len(), 3);
        assert!(required.contains(&Some("path")));
        assert!(required.contains(&Some("old_string")));
        assert!(required.contains(&Some("new_string")));
    }
}
