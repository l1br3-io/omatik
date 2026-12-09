//! `write_file`: a text file, whole.
//!
//! Missing directories are made, and what was there is overwritten. The
//! path of a directory is an error.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use omatik_core::adapter::ToolSpec;
use serde_json::Value;

use crate::{Answer, ToolError};

/// The tool's name, as the model spells it in a call.
pub(crate) const NAME: &str = "write_file";

/// The tool's spec, written by hand.
pub(crate) fn spec() -> ToolSpec {
    ToolSpec {
        name: NAME.to_owned(),
        description: "Write a text file, whole. Missing directories are made, \
            and what was there is overwritten."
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
                "description": "The file to write. A relative path is taken from the working directory."
            },
            "content": {
                "type": "string",
                "description": "The whole new content of the file."
            }
        },
        "required": ["path", "content"]
    })
}

/// Writes the file the call names.
pub(crate) async fn run(
    arguments: &serde_json::Map<String, Value>,
    cwd: &Path,
) -> Result<Answer, ToolError> {
    let path = crate::string_arg(arguments, NAME, "path")?;
    let content = crate::string_arg(arguments, NAME, "content")?;
    let full = crate::resolve(cwd, path);
    // The file work is blocking: it runs off the caller's loop.
    let shown_path = path.to_owned();
    let content = content.to_owned();
    tokio::task::spawn_blocking(move || write_whole(&full, &shown_path, &content))
        .await
        .map_err(|cause| ToolError::File {
            tool: NAME,
            path: path.to_owned(),
            cause: cause.to_string(),
        })?
}

/// Writes one file whole, making the directories above it.
fn write_whole(full: &Path, shown_path: &str, content: &str) -> Result<Answer, ToolError> {
    // A path that exists and is not a regular file, links followed, is
    // refused before anything is opened: a fifo would wait for a
    // reader forever, and a device would be written.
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
    if let Some(parent) = full.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|cause| ToolError::File {
            tool: NAME,
            path: shown_path.to_owned(),
            cause: cause.to_string(),
        })?;
    }
    let bytes = content.len();
    // The open does not wait (O_NONBLOCK), and what was opened is
    // judged too: a path swapped for a fifo between the check and the
    // open cannot hang the call waiting for a reader.
    let mut options = std::fs::OpenOptions::new();
    options
        .write(true)
        .create(true)
        .truncate(true)
        .custom_flags(libc::O_NONBLOCK);
    let mut file = crate::open_regular(full, &options, NAME, shown_path)?;
    file.write_all(content.as_bytes())
        .map_err(|cause| ToolError::File {
            tool: NAME,
            path: shown_path.to_owned(),
            cause: cause.to_string(),
        })?;
    Ok(Answer::plain(format!(
        "wrote {bytes} bytes to {shown_path}"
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

    fn write(dir: &TestDir, arguments: serde_json::Value) -> Result<Answer, ToolError> {
        block_on(run(&as_map(arguments), dir.path()))
    }

    /// A new file is written, with the directories that were missing.
    #[test]
    fn a_new_file_is_written_with_the_missing_directories() {
        let dir = TestDir::new();
        let answer = write(
            &dir,
            serde_json::json!({ "path": "a/b/notes.txt", "content": "hello" }),
        )
        .expect("the file is written");
        assert_eq!(
            std::fs::read_to_string(dir.file("a/b/notes.txt")).expect("the file exists"),
            "hello"
        );
        assert_eq!(answer.error, None);
        assert!(
            answer.output.contains("5 bytes"),
            "the answer says how much was written: {}",
            answer.output
        );
        assert!(answer.output.contains("a/b/notes.txt"));
    }

    /// An existing file is overwritten, whole: nothing of the old
    /// content is left.
    #[test]
    fn an_existing_file_is_overwritten_whole() {
        let dir = TestDir::new();
        dir.write("notes.txt", "one\ntwo\nthree\n");
        write(
            &dir,
            serde_json::json!({ "path": "notes.txt", "content": "four" }),
        )
        .expect("the file is written");
        assert_eq!(
            std::fs::read_to_string(dir.file("notes.txt")).expect("the file exists"),
            "four"
        );
    }

    /// The path of a directory is an error, and names the path.
    #[test]
    fn a_path_that_is_a_directory_is_an_error() {
        let dir = TestDir::new();
        let error = write(&dir, serde_json::json!({ "path": ".", "content": "hello" }))
            .expect_err("a directory is not written");
        let shown = error.to_string();
        assert!(shown.contains("write_file"), "{shown}");
        assert!(shown.contains('.'), "the path is named: {shown}");
        assert!(shown.contains("directory"), "{shown}");
    }

    /// A path that exists and is not a regular file is refused without
    /// being opened: a fifo would be opened for writing and wait for a
    /// reader forever, so the write runs on its own thread with a time
    /// limit.
    #[test]
    fn a_path_that_is_not_a_regular_file_is_refused() {
        let dir = TestDir::new();
        make_fifo(&dir.file("pipe.fifo"));
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let answer = write(
                &dir,
                serde_json::json!({ "path": "pipe.fifo", "content": "hello" }),
            );
            let _ = sender.send(answer);
        });
        let answer = receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("the fifo is answered at once, not waited on");
        let error = answer.expect_err("a fifo is not written");
        let shown = error.to_string();
        assert!(shown.contains("write_file"), "{shown}");
        assert!(shown.contains("not a regular file"), "{shown}");
        assert!(shown.contains("pipe.fifo"), "the path is named: {shown}");
    }

    /// The directory guard speaks for itself: the error carries the
    /// guard's own message, not only the operating system's.
    #[test]
    fn the_directory_guard_names_itself() {
        let dir = TestDir::new();
        let error = write(&dir, serde_json::json!({ "path": ".", "content": "hello" }))
            .expect_err("not written");
        let shown = error.to_string();
        assert!(shown.contains("it is a directory, not a file"), "{shown}");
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

    /// The schema names exactly `path` and `content`, both required;
    /// the tool is not read-only.
    #[test]
    fn the_schema_names_exactly_path_and_content() {
        let spec = spec();
        assert!(!spec.read_only);
        let object = spec.schema.as_object().expect("the schema is an object");
        let properties = object
            .get("properties")
            .and_then(Value::as_object)
            .expect("the schema names its properties");
        let mut names: Vec<&str> = properties.keys().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["content", "path"]);
        let required: Vec<Option<&str>> = object
            .get("required")
            .and_then(Value::as_array)
            .expect("the schema names its required arguments")
            .iter()
            .map(Value::as_str)
            .collect();
        assert_eq!(required.len(), 2);
        assert!(required.contains(&Some("path")));
        assert!(required.contains(&Some("content")));
    }
}
