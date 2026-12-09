//! `read_file`: a text file's lines, each with its number.
//!
//! Text only: a file with a NUL byte in its first 8 KiB, or one that is
//! not UTF-8, is refused. At most 2,000 lines and 64 KiB in one call;
//! when there is more, the answer says how many lines are left and
//! `truncated` is true, so the model can ask for the next piece with
//! `offset`.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::path::Path;

use omatik_core::adapter::ToolSpec;
use serde_json::Value;

use crate::{Answer, BINARY_SCAN_BYTES, BYTE_CAP, MAX_LINES, ToolError};

/// The tool's name, as the model spells it in a call.
pub(crate) const NAME: &str = "read_file";

/// The tool's spec, written by hand.
pub(crate) fn spec() -> ToolSpec {
    ToolSpec {
        name: NAME.to_owned(),
        description: "Read a text file. Returns its lines, each with its number. \
            At most 2,000 lines and 64 KiB in one call; when there is more, \
            the answer says how many lines are left."
            .to_owned(),
        schema: schema(),
        read_only: true,
    }
}

/// The tool's arguments, as one JSON schema object.
fn schema() -> Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "path": {
                "type": "string",
                "description": "The file to read. A relative path is taken from the working directory."
            },
            "offset": {
                "type": "integer",
                "minimum": 1,
                "description": "The first line to read, counting from 1. Default 1."
            },
            "limit": {
                "type": "integer",
                "minimum": 1,
                "maximum": 2000,
                "description": "How many lines to read at most. Default 2,000."
            }
        },
        "required": ["path"]
    })
}

/// Reads the file the call names.
pub(crate) async fn run(
    arguments: &serde_json::Map<String, Value>,
    cwd: &Path,
) -> Result<Answer, ToolError> {
    let path = crate::string_arg(arguments, NAME, "path")?;
    let offset = crate::offset_from(arguments.get("offset"), 1, NAME, "offset")?;
    let limit = crate::limit_from(arguments.get("limit"), MAX_LINES, MAX_LINES, NAME, "limit")?;
    let full = crate::resolve(cwd, path);
    // The file work is blocking: it runs off the caller's loop.
    let shown_path = path.to_owned();
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    tokio::task::spawn_blocking(move || read_lines(&full, &shown_path, offset, limit))
        .await
        .map_err(|cause| ToolError::File {
            tool: NAME,
            path: path.to_owned(),
            cause: cause.to_string(),
        })?
}

/// Reads one file: its bytes, its lines, and the piece the call asked
/// for.
fn read_lines(
    full: &Path,
    shown_path: &str,
    offset: u64,
    limit: usize,
) -> Result<Answer, ToolError> {
    let metadata = std::fs::metadata(full).map_err(|cause| ToolError::File {
        tool: NAME,
        path: shown_path.to_owned(),
        cause: cause.to_string(),
    })?;
    if metadata.is_dir() {
        return Err(ToolError::File {
            tool: NAME,
            path: shown_path.to_owned(),
            cause: "it is a directory, not a file".to_owned(),
        });
    }
    let bytes = std::fs::read(full).map_err(|cause| ToolError::File {
        tool: NAME,
        path: shown_path.to_owned(),
        cause: cause.to_string(),
    })?;
    let scanned = bytes.len().min(BINARY_SCAN_BYTES);
    if bytes.get(..scanned).is_some_and(|head| head.contains(&0)) {
        return Err(ToolError::BinaryFile {
            tool: NAME,
            path: shown_path.to_owned(),
        });
    }
    let text = String::from_utf8(bytes).map_err(|_| ToolError::NotUtf8 {
        tool: NAME,
        path: shown_path.to_owned(),
    })?;

    let total = text.lines().count();
    let start = usize::try_from(offset.saturating_sub(1)).unwrap_or(usize::MAX);
    let mut output = String::new();
    let mut shown = 0usize;
    for (index, line) in text.lines().enumerate().skip(start).take(limit) {
        let number = index.checked_add(1).expect("a line number fits usize");
        let piece = format!("{number}: {line}\n");
        if shown == 0 && piece.len() > BYTE_CAP {
            // One line alone is over the byte cap: its first bytes are
            // what fits, so the model still sees the beginning.
            let mut end = 0usize;
            for (at, character) in piece.char_indices() {
                let next = at.saturating_add(character.len_utf8());
                if next > BYTE_CAP {
                    break;
                }
                end = next;
            }
            if let Some(head) = piece.get(..end) {
                output.push_str(head);
            }
        } else if shown > 0 && output.len().saturating_add(piece.len()) > BYTE_CAP {
            // Another whole line would pass the byte cap.
            break;
        } else {
            output.push_str(&piece);
        }
        shown = shown.saturating_add(1);
    }

    let shown = u64::try_from(shown).unwrap_or(u64::MAX);
    let left = total
        .saturating_sub(start)
        .saturating_sub(usize::try_from(shown).unwrap_or(usize::MAX));
    let mut answer = Answer::plain(output);
    if left > 0 {
        let next_offset = offset.saturating_add(shown);
        answer.output.push_str(&format!(
            "[truncated: {left} more lines in the file; call again with offset {next_offset}]\n"
        ));
        answer.truncated = true;
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::{TestDir, block_on};

    fn as_map(arguments: serde_json::Value) -> serde_json::Map<String, Value> {
        arguments
            .as_object()
            .cloned()
            .expect("the test arguments are an object")
    }

    fn read(dir: &TestDir, arguments: serde_json::Value) -> Result<Answer, ToolError> {
        block_on(run(&as_map(arguments), dir.path()))
    }

    /// A short file comes back with its lines numbered from 1.
    #[test]
    fn a_short_file_comes_back_with_line_numbers() {
        let dir = TestDir::new();
        dir.write("notes.txt", "alpha\nbeta\n");
        let answer =
            read(&dir, serde_json::json!({ "path": "notes.txt" })).expect("the file is read");
        assert_eq!(answer.output, "1: alpha\n2: beta\n");
        assert!(!answer.truncated);
        assert_eq!(answer.error, None);
    }

    /// `offset` and `limit` pick a piece: line 2, one line long. The
    /// file has more than the piece, so the answer says so and names
    /// the next offset.
    #[test]
    fn offset_and_limit_pick_a_piece() {
        let dir = TestDir::new();
        dir.write("notes.txt", "alpha\nbeta\ngamma\n");
        let answer = read(
            &dir,
            serde_json::json!({ "path": "notes.txt", "offset": 2, "limit": 1 }),
        )
        .expect("the file is read");
        assert_eq!(
            answer.output,
            "2: beta\n[truncated: 1 more lines in the file; call again with offset 3]\n"
        );
        assert!(answer.truncated);
    }

    /// A directory is an error, and the error names the path and says
    /// what was tried.
    #[test]
    fn a_directory_is_an_error() {
        let dir = TestDir::new();
        let error =
            read(&dir, serde_json::json!({ "path": "." })).expect_err("a directory is not read");
        let shown = error.to_string();
        assert!(shown.contains("read_file"), "{shown}");
        assert!(shown.contains('.'), "the path is named: {shown}");
        assert!(shown.contains("directory"), "{shown}");
    }

    /// A file that does not exist is an error that names the path.
    #[test]
    fn a_missing_file_is_an_error() {
        let dir = TestDir::new();
        let error = read(&dir, serde_json::json!({ "path": "nope.txt" }))
            .expect_err("a missing file is not read");
        let shown = error.to_string();
        assert!(shown.contains("read_file"), "{shown}");
        assert!(shown.contains("nope.txt"), "the path is named: {shown}");
    }

    /// A file with a NUL byte in its first 8 KiB is a binary file, and
    /// is refused.
    #[test]
    fn a_binary_file_is_an_error() {
        let dir = TestDir::new();
        let path = dir.file("bin.txt");
        std::fs::write(&path, [b'A', 0, b'B']).expect("the test file is written");
        let error = read(&dir, serde_json::json!({ "path": "bin.txt" }))
            .expect_err("a binary file is not read");
        let shown = error.to_string();
        assert!(shown.contains("binary"), "{shown}");
        assert!(shown.contains("bin.txt"), "{shown}");
    }

    /// Text that is not UTF-8 is refused.
    #[test]
    fn a_file_that_is_not_utf8_is_an_error() {
        let dir = TestDir::new();
        let path = dir.file("latin.txt");
        std::fs::write(&path, [0xFF, 0xFE]).expect("the test file is written");
        let error = read(&dir, serde_json::json!({ "path": "latin.txt" }))
            .expect_err("text that is not UTF-8 is not read");
        let shown = error.to_string();
        assert!(shown.contains("UTF-8"), "{shown}");
    }

    /// A file over the line cap is cut at 2,000 lines: the answer says
    /// how many lines are left, and `truncated` is true.
    #[test]
    fn a_file_over_the_line_cap_is_cut() {
        let dir = TestDir::new();
        let mut content = String::new();
        for number in 1..=2_500u32 {
            content.push_str("line ");
            content.push_str(&number.to_string());
            content.push('\n');
        }
        dir.write("big.txt", &content);
        let answer =
            read(&dir, serde_json::json!({ "path": "big.txt" })).expect("the file is read");
        assert!(answer.truncated);
        let numbered = answer
            .output
            .lines()
            .filter(|line| !line.starts_with('['))
            .count();
        assert_eq!(
            numbered,
            usize::try_from(MAX_LINES).expect("the cap fits usize")
        );
        assert!(
            answer.output.contains("[truncated: 500 more lines"),
            "the lines left are counted: {}",
            answer.output.lines().next_back().unwrap_or_default()
        );
        assert!(
            answer.output.contains("offset 2001"),
            "the next offset is given: {}",
            answer.output.lines().next_back().unwrap_or_default()
        );
    }

    /// A file over the byte cap is cut at 64 KiB even though its line
    /// count is under the cap: the answer says how many lines are left.
    #[test]
    fn a_file_over_the_byte_cap_is_cut() {
        let dir = TestDir::new();
        let line = "x".repeat(100);
        let mut content = String::new();
        for _ in 0..700 {
            content.push_str(&line);
            content.push('\n');
        }
        dir.write("wide.txt", &content);
        let answer =
            read(&dir, serde_json::json!({ "path": "wide.txt" })).expect("the file is read");
        assert!(answer.truncated);
        assert!(
            answer.output.contains("more lines"),
            "the lines left are counted: {}",
            answer.output.lines().next_back().unwrap_or_default()
        );
        // The numbered lines stop before the cap; the notice line is the
        // last one.
        let numbered = answer
            .output
            .lines()
            .filter(|line| !line.starts_with('['))
            .count();
        assert!(numbered < 700, "the byte cap cut the lines: {numbered}");
        assert!(
            answer.output.starts_with("1: "),
            "the first line is numbered whole"
        );
    }

    /// The schema is an object and names exactly `path`, `offset` and
    /// `limit`; `path` is the one required argument.
    #[test]
    fn the_schema_names_exactly_the_three_arguments() {
        let schema = spec().schema;
        let object = schema.as_object().expect("the schema is an object");
        assert_eq!(object.get("type").and_then(Value::as_str), Some("object"));
        let properties = object
            .get("properties")
            .and_then(Value::as_object)
            .expect("the schema names its properties");
        let mut names: Vec<&str> = properties.keys().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["limit", "offset", "path"]);
        let required = object
            .get("required")
            .and_then(Value::as_array)
            .expect("the schema names its required arguments");
        assert_eq!(
            required
                .iter()
                .map(Value::as_str)
                .collect::<Vec<Option<&str>>>(),
            [Some("path")]
        );
    }
}
