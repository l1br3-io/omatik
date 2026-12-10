//! `read_file`: a text file's lines, each with its number.
//!
//! Text only: a file with a NUL byte in its first 8 KiB, or one that is
//! not UTF-8, is refused. At most 2,000 lines and 64 KiB in one call;
//! when there is more, the answer says how many lines are left and
//! `truncated` is true, so the model can ask for the next piece with
//! `offset`.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::os::unix::fs::OpenOptionsExt;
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

/// Reads one file: its lines, and the piece the call asked for. The
/// file is checked before it is opened, and read through a reader, so
/// the work a call does does not grow with the file.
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
    // Links are followed by the check: what sits behind a link must be
    // a regular file, or the path is refused without being opened. A
    // fifo would wait for a writer forever, and a device would read.
    if !metadata.is_file() {
        return Err(ToolError::File {
            tool: NAME,
            path: shown_path.to_owned(),
            cause: "it is not a regular file".to_owned(),
        });
    }
    let file = {
        // The open does not wait (O_NONBLOCK), and what was opened is
        // judged too: a path swapped for a fifo between the check and
        // the open cannot hang the call.
        let mut options = std::fs::OpenOptions::new();
        options.read(true).custom_flags(libc::O_NONBLOCK);
        crate::open_regular(full, &options, NAME, shown_path)?
    };
    read_lines_from(file, shown_path, offset, limit)
}

/// How many bytes are pulled from the reader at a time. One call holds
/// at most the answer's cap plus one of these pieces, whatever the
/// file weighs.
const PIECE_BYTES: usize = 8 * 1024;

/// Reads the lines of one already-open reader: the piece the call
/// asked for, with the numbers, and what the caps cut. The lines
/// before `offset` are read and dropped, never held, and a file that
/// is not UTF-8 text is refused while it is read.
fn read_lines_from<R: std::io::Read>(
    mut reader: R,
    shown_path: &str,
    offset: u64,
    limit: usize,
) -> Result<Answer, ToolError> {
    let refused = |cause: &str| ToolError::File {
        tool: NAME,
        path: shown_path.to_owned(),
        cause: cause.to_owned(),
    };
    let mut piece = vec![0u8; PIECE_BYTES];
    let mut scanned: usize = 0;
    let mut pending: Vec<u8> = Vec::new();
    let mut picker = LinePicker::new(offset, limit);
    loop {
        let read = reader
            .read(&mut piece)
            .map_err(|cause| refused(&cause.to_string()))?;
        if read == 0 {
            break;
        }
        let taken = piece.get(..read).unwrap_or_default();
        // The first 8 KiB decide whether the file is text at all, on
        // the raw bytes, before anything else is said about them.
        if scanned < BINARY_SCAN_BYTES {
            let window = BINARY_SCAN_BYTES.saturating_sub(scanned);
            let head = taken.get(..taken.len().min(window)).unwrap_or_default();
            if head.contains(&0) {
                return Err(ToolError::BinaryFile {
                    tool: NAME,
                    path: shown_path.to_owned(),
                });
            }
            scanned = scanned.saturating_add(head.len());
        }
        // Text is checked as it comes: a valid run is handed to the
        // picker, an invalid byte is refused, a character cut by a
        // piece boundary is carried to the next piece.
        pending.extend_from_slice(taken);
        match std::str::from_utf8(&pending) {
            Ok(text) => {
                picker.feed(text);
                pending.clear();
            }
            Err(error) => {
                let valid = error.valid_up_to();
                if valid > 0
                    && let Some(head) = pending.get(..valid)
                    && let Ok(text) = std::str::from_utf8(head)
                {
                    picker.feed(text);
                    pending.drain(..valid);
                }
                if error.error_len().is_some() {
                    return Err(ToolError::NotUtf8 {
                        tool: NAME,
                        path: shown_path.to_owned(),
                    });
                }
                // The piece ends in the middle of a character: the
                // next piece decides.
            }
        }
    }
    // Bytes left over at the end are the start of a character that
    // never was finished: the file is not UTF-8.
    if !pending.is_empty() {
        return Err(ToolError::NotUtf8 {
            tool: NAME,
            path: shown_path.to_owned(),
        });
    }
    picker.finish();
    Ok(picker.answer(offset))
}

/// Where a streamed read stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Lines are read and dropped until the call's `offset` is reached.
    Skip,
    /// Lines are numbered into the answer.
    Show,
    /// The answer can hold no more: lines are counted only.
    Count,
}

/// The lines of one read: which are shown, which are counted, and what
/// the answer says. Nothing here grows with the file: the answer holds
/// at most its cap, plus the one line being assembled.
struct LinePicker {
    mode: Mode,
    /// The call's offset: the first line to show, counting from 1.
    offset: u64,
    limit: usize,
    /// Lines that ended while the read went by, whether shown or not.
    lines_done: u64,
    shown: usize,
    output: String,
    /// The line being assembled, before its number.
    carry: String,
    /// The number of the line the cap cut, if one was.
    cut_line: Option<u64>,
    /// The read has ended inside a line: text came with no line ending
    /// after it, and no ending has followed since. That line counts
    /// even when nothing is shown or carried of it.
    tail: bool,
}

impl LinePicker {
    fn new(offset: u64, limit: usize) -> Self {
        Self {
            mode: if offset <= 1 { Mode::Show } else { Mode::Skip },
            offset,
            limit,
            lines_done: 0,
            shown: 0,
            output: String::new(),
            carry: String::new(),
            cut_line: None,
            tail: false,
        }
    }

    /// Takes one run of text: its line endings end lines, and what is
    /// left after the last one starts the next line.
    fn feed(&mut self, text: &str) {
        let mut rest = text;
        while let Some((segment, remainder)) = rest.split_once('\n') {
            rest = remainder;
            self.complete_line(segment);
            self.tail = false;
        }
        if !rest.is_empty() {
            self.tail = true;
            if self.mode == Mode::Show {
                self.carry_into_answer(rest);
            }
        }
    }

    /// One line ended at a line ending. Like `str::lines`, a carriage
    /// return just before the ending is not part of the line.
    fn complete_line(&mut self, segment: &str) {
        self.lines_done = self.lines_done.saturating_add(1);
        match self.mode {
            Mode::Count => {}
            Mode::Skip => {
                if self.lines_done == self.lines_before_offset() {
                    self.mode = Mode::Show;
                }
            }
            Mode::Show => {
                let mut line = std::mem::take(&mut self.carry);
                line.push_str(segment);
                let shown = line.strip_suffix('\r').unwrap_or(line.as_str());
                self.show_line(shown);
            }
        }
    }

    /// The read ended: what is left in the carry is the file's last
    /// line, without a line ending. Like `str::lines`, its carriage
    /// return is kept. The line counts whatever the mode is: a line
    /// skipped or counted only is still a line of the file, and the
    /// count of lines left would miss it.
    fn finish(&mut self) {
        if self.tail {
            self.tail = false;
            self.lines_done = self.lines_done.saturating_add(1);
            if self.mode == Mode::Show && !self.carry.is_empty() {
                let line = std::mem::take(&mut self.carry);
                self.show_line(&line);
            }
        }
    }

    /// How many lines sit before the first shown one.
    fn lines_before_offset(&self) -> u64 {
        // The offset is a whole number of 1 or more, so this never
        // subtracts below zero.
        self.offset.saturating_sub(1)
    }

    /// The first shown line alone is over the byte cap: its first
    /// bytes are what fits, the rest of the line is never held, and
    /// the count alone goes on from here. The cut head ends inside the
    /// line, whole characters only.
    fn cut_over_cap(&mut self, number: u64, line: &str) {
        let piece = format!("{number}: {line}");
        let mut end = 0usize;
        for (at, character) in piece.char_indices() {
            let next = at.saturating_add(character.len_utf8());
            if next > BYTE_CAP {
                break;
            }
            end = next;
        }
        if let Some(head) = piece.get(..end) {
            self.output.push_str(head);
        }
        self.shown = 1;
        self.cut_line = Some(number);
        self.carry.clear();
        self.mode = Mode::Count;
    }

    /// Shows one whole line, or stops showing if the cap or the limit
    /// says the answer is full. One line alone over the cap is cut:
    /// its first bytes are what fits.
    fn show_line(&mut self, line: &str) {
        let number = self.lines_done;
        let piece_len = prefix_len(number)
            .saturating_add(line.len())
            .saturating_add(1);
        if self.shown == 0 && piece_len > BYTE_CAP {
            self.cut_over_cap(number, line);
        } else if self.shown > 0 && self.output.len().saturating_add(piece_len) > BYTE_CAP {
            self.mode = Mode::Count;
        } else {
            self.output.push_str(&format!("{number}: "));
            self.output.push_str(line);
            self.output.push('\n');
            self.shown = self.shown.saturating_add(1);
            if self.shown >= self.limit {
                self.mode = Mode::Count;
            }
        }
    }

    /// Takes the start of the next line into the carry, and stops
    /// showing when the answer cannot hold it.
    fn carry_into_answer(&mut self, rest: &str) {
        if self.mode != Mode::Show || rest.is_empty() {
            return;
        }
        self.carry.push_str(rest);
        let number = self.lines_done.saturating_add(1);
        let piece_len = prefix_len(number)
            .saturating_add(self.carry.len())
            .saturating_add(1);
        if self.shown == 0 && piece_len > BYTE_CAP {
            // The first shown line is over the cap: cut it here, so
            // the rest of the line is never held.
            let carry = std::mem::take(&mut self.carry);
            self.cut_over_cap(number, &carry);
        } else if self.shown > 0 && self.output.len().saturating_add(piece_len) > BYTE_CAP {
            self.carry.clear();
            self.mode = Mode::Count;
        }
    }

    /// The answer: the lines shown, what the caps cut, and what the
    /// read counted. A cut line is named, and its rest is not offered
    /// to an offset, because no offset reads into a line.
    fn answer(self, offset: u64) -> Answer {
        let cut_line = self.cut_line;
        let left = self
            .lines_done
            .saturating_sub(self.lines_before_offset())
            .saturating_sub(u64::try_from(self.shown).unwrap_or(u64::MAX));
        let mut answer = Answer::plain(self.output);
        let mut truncated = false;
        if self.shown == 0 && left == 0 {
            // The offset named a line the file does not have: say what
            // the file has instead. No line was cut and none is left.
            answer.output.push_str(&format!(
                "[no line {offset}: the file has {} {}]\n",
                self.lines_done,
                if self.lines_done == 1 {
                    "line"
                } else {
                    "lines"
                },
            ));
            return answer;
        }
        if cut_line.is_some() && !answer.output.is_empty() && !answer.output.ends_with('\n') {
            // The cut head ends inside the line: the notice starts on a
            // line of its own.
            answer.output.push('\n');
        }
        if let Some(line) = cut_line {
            answer.output.push_str(&format!(
                "[truncated: line {line} is longer than the 64 KiB cap: only its first part is shown; the rest of the line is not shown]\n"
            ));
            truncated = true;
        }
        if left > 0 {
            let next_offset = offset.saturating_add(u64::try_from(self.shown).unwrap_or(u64::MAX));
            answer.output.push_str(&format!(
                "[truncated: {left} more {} in the file; call again with offset {next_offset}]\n",
                // One line left is said as one line, like the notice of
                // an offset past the end.
                if left == 1 { "line" } else { "lines" },
            ));
            truncated = true;
        }
        answer.truncated = truncated;
        answer
    }
}

/// How long the `N: ` before a line is, in bytes.
fn prefix_len(number: u64) -> usize {
    let digits = number
        .checked_ilog10()
        .map_or(1, |power| power.saturating_add(1));
    usize::try_from(digits)
        .unwrap_or(usize::MAX)
        .saturating_add(2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::{TestDir, block_on};
    use std::io::Read;
    use std::time::Duration;

    fn as_map(arguments: serde_json::Value) -> serde_json::Map<String, Value> {
        arguments
            .as_object()
            .cloned()
            .expect("the test arguments are an object")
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

    /// A reader that hands out x's from a length it counts down, and
    /// refuses to be asked for more than one piece at a time.
    struct Counting {
        remaining: u64,
        reads: u32,
    }

    impl Read for Counting {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            assert!(buf.len() <= PIECE_BYTES, "reads happen one piece at a time");
            self.reads = self.reads.saturating_add(1);
            if self.remaining == 0 {
                return Ok(0);
            }
            let want = buf.len().min(4096);
            let give = u64::try_from(want).unwrap_or(u64::MAX).min(self.remaining);
            let give = usize::try_from(give).unwrap_or(usize::MAX);
            for byte in buf.iter_mut().take(give) {
                *byte = b'x';
            }
            self.remaining = self
                .remaining
                .saturating_sub(u64::try_from(give).unwrap_or(u64::MAX));
            Ok(give)
        }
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
            "2: beta\n[truncated: 1 more line in the file; call again with offset 3]\n"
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

    /// A first-in-first-out file with no writer is refused at once,
    /// without being opened: opening it for reading would wait for a
    /// writer, so the read runs on its own thread with a time limit.
    #[test]
    fn a_fifo_with_no_writer_is_refused_at_once() {
        let dir = TestDir::new();
        make_fifo(&dir.file("pipe.fifo"));
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let answer = read(&dir, serde_json::json!({ "path": "pipe.fifo" }));
            let _ = sender.send(answer);
        });
        let answer = receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("the fifo is answered at once, not waited on");
        let error = answer.expect_err("a fifo is not read");
        let shown = error.to_string();
        assert!(shown.contains("not a regular file"), "{shown}");
        assert!(shown.contains("pipe.fifo"), "the path is named: {shown}");
    }

    /// A character device like `/dev/null` is refused: it is not a
    /// regular file, so it is not opened and not read.
    #[test]
    fn dev_null_is_refused() {
        let dir = TestDir::new();
        let error = read(&dir, serde_json::json!({ "path": "/dev/null" }))
            .expect_err("/dev/null is not read like a file");
        let shown = error.to_string();
        assert!(shown.contains("not a regular file"), "{shown}");
        assert!(shown.contains("/dev/null"), "the path is named: {shown}");
    }

    /// A link to a regular file still reads: the check follows links,
    /// and what sits behind the link is a regular file.
    #[test]
    fn a_link_to_a_regular_file_is_still_read() {
        let dir = TestDir::new();
        dir.write("real.txt", "linked\n");
        std::os::unix::fs::symlink(dir.file("real.txt"), dir.file("link.txt"))
            .expect("the link is made");
        let answer = read(&dir, serde_json::json!({ "path": "link.txt" }))
            .expect("the file behind the link is read");
        assert_eq!(answer.output, "1: linked\n");
        assert_eq!(answer.error, None);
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

    /// The edge of the binary scan: a NUL as the last byte of the first
    /// 8 KiB is refused. The spec and the page promise exactly that (a
    /// NUL byte in the first 8 KiB makes the file binary). The sizes
    /// here are literals, so a window that moves moves against this
    /// fixed edge.
    #[test]
    fn a_nul_as_the_last_byte_of_the_first_window_is_refused() {
        let dir = TestDir::new();
        let path = dir.file("edge.txt");
        let mut content = vec![b'x'; 8_191];
        content.push(0);
        std::fs::write(&path, &content).expect("the test file is written");
        let error = read(&dir, serde_json::json!({ "path": "edge.txt" }))
            .expect_err("a NUL in the first 8 KiB is not read");
        let shown = error.to_string();
        assert!(shown.contains("binary"), "{shown}");
    }

    /// The other side of the edge: a NUL one byte past the window is
    /// not what makes the file binary. The spec and the page promise a
    /// refusal for a NUL in the first 8 KiB, and nothing for one past
    /// it; what the code does is read the file as text, and the NUL
    /// comes back as the character it is in UTF-8. This pins that.
    #[test]
    fn a_nul_one_byte_past_the_window_does_not_make_the_file_binary() {
        let dir = TestDir::new();
        let path = dir.file("past.txt");
        let mut content = vec![b'x'; 8_192];
        content.push(0);
        std::fs::write(&path, &content).expect("the test file is written");
        let answer = read(&dir, serde_json::json!({ "path": "past.txt" }))
            .expect("a NUL past the window is not a refusal");
        assert_eq!(answer.error, None);
        assert!(!answer.truncated);
        let expected = format!("1: {}\u{0}\n", "x".repeat(8_192));
        assert_eq!(answer.output, expected);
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

    /// Reading a long file takes no more than the answer needs: the
    /// counting reader hands out one piece at a time and counts what
    /// was pulled, and the answer holds about one cap, whatever the
    /// file weighs.
    #[test]
    fn reading_a_long_file_takes_no_more_than_the_answer_needs() {
        // One line of two million x's, then its ending: long enough
        // that a whole-file read would hold megabytes, and the answer
        // needs the first 64 KiB only.
        let total = 2_000_001u64;
        let mut counting = Counting {
            remaining: total,
            reads: 0,
        };
        let limit = usize::try_from(MAX_LINES).unwrap_or(usize::MAX);
        let answer =
            read_lines_from(&mut counting, "long.txt", 1, limit).expect("the long file is read");
        assert!(
            answer.output.starts_with("1: "),
            "{}",
            answer.output.lines().next().unwrap_or_default()
        );
        assert!(
            answer.output.len() <= BYTE_CAP + 256,
            "the answer holds about one cap, not the file: {} bytes",
            answer.output.len()
        );
        assert_eq!(counting.remaining, 0, "the file is pulled once, to its end");
        assert!(
            u64::from(counting.reads) >= total / 4096,
            "the reads were small: {} calls",
            counting.reads
        );
    }

    /// This process's resident memory, in KiB, as `ps` reports it. The
    /// option works on macOS and on Linux.
    fn resident_kib() -> u64 {
        let pid = std::process::id().to_string();
        let listed = std::process::Command::new("/bin/ps")
            .arg("-o")
            .arg("rss=")
            .arg("-p")
            .arg(&pid)
            .output()
            .expect("ps reports this process's memory");
        let text = String::from_utf8_lossy(&listed.stdout);
        text.trim()
            .parse::<u64>()
            .expect("ps reports a number of KiB")
    }

    /// Reading a huge file holds no more than the answer needs, as this
    /// process's own memory tells: the file is read in pieces, so the
    /// resident memory does not grow by the file's size while it is
    /// read, only by about an answer and a piece. This is the bound the
    /// counting reader cannot see: a whole-file read also asks for
    /// small buffers, it just keeps every one of them.
    #[test]
    fn reading_a_huge_file_holds_no_more_than_the_process_needs() {
        let dir = TestDir::new();
        // 128 MiB: a whole-file hold would sit in this process's
        // memory as plainly as the file's own size.
        let chunk = format!("{}\n", "x".repeat(1023));
        {
            use std::io::Write as _;
            let mut out = std::io::BufWriter::new(
                std::fs::File::create(dir.file("huge.txt")).expect("the file is created"),
            );
            for _ in 0..(128 * 1024) {
                out.write_all(chunk.as_bytes())
                    .expect("the file is written");
            }
            out.flush().expect("the file is written");
        }
        let before = resident_kib();
        let answer =
            read(&dir, serde_json::json!({ "path": "huge.txt" })).expect("the huge file is read");
        let after = resident_kib();
        assert!(answer.truncated, "the caps cut a 128 MiB file");
        let grew = after.saturating_sub(before);
        assert!(
            grew <= 16 * 1024,
            "reading a 128 MiB file grew this process's memory by {grew} KiB; \
             holding the file whole would be about the file's own size"
        );
    }

    /// One line alone that is over the byte cap is cut, and the answer
    /// says so: which line was cut, that the rest of the line is not
    /// shown, and `truncated` is true. The notice names no offset: the
    /// rest of a cut line cannot be read with one.
    #[test]
    fn a_line_over_the_cap_is_cut_with_a_notice() {
        let dir = TestDir::new();
        let long = "x".repeat(100_000);
        dir.write("long.txt", &format!("{long}\n"));
        let answer =
            read(&dir, serde_json::json!({ "path": "long.txt" })).expect("the file is read");
        assert!(answer.truncated, "the cap cut the line");
        assert!(answer.output.starts_with("1: "), "the beginning is shown");
        let notice = answer
            .output
            .lines()
            .find(|line| line.starts_with('['))
            .unwrap_or_default();
        assert!(
            notice.contains("line 1"),
            "the notice names the line: {notice}"
        );
        assert!(
            notice.contains("is not shown"),
            "the notice says the rest is not shown: {notice}"
        );
        assert!(
            !notice.contains("offset"),
            "the notice points at no offset: {notice}"
        );
    }

    /// A long first line with lines after it is cut, the answer says
    /// the line was cut, and the count of the lines left names the next
    /// offset, which is the line after the cut one.
    #[test]
    fn a_cut_first_line_still_tells_how_many_lines_are_left() {
        let dir = TestDir::new();
        let long = "x".repeat(100_000);
        dir.write("long.txt", &format!("{long}\nbeta\ngamma\n"));
        let answer =
            read(&dir, serde_json::json!({ "path": "long.txt" })).expect("the file is read");
        assert!(answer.truncated, "the cap cut the line");
        let notice = answer
            .output
            .lines()
            .find(|line| line.starts_with('['))
            .unwrap_or_default();
        assert!(notice.contains("line 1"), "the cut line is named: {notice}");
        assert!(
            answer
                .output
                .contains("[truncated: 2 more lines in the file; call again with offset 2]"),
            "the lines left are counted and the next offset is after the cut line: {}",
            answer.output.lines().next_back().unwrap_or_default()
        );
    }

    /// A file with no newline at its end still shows its last line.
    #[test]
    fn a_last_line_without_a_newline_is_shown() {
        let dir = TestDir::new();
        dir.write("notes.txt", "alpha\nbeta");
        let answer =
            read(&dir, serde_json::json!({ "path": "notes.txt" })).expect("the file is read");
        assert_eq!(answer.output, "1: alpha\n2: beta\n");
    }

    /// An `offset` past a last line without a newline counts that line:
    /// the file has two lines, and the answer says so.
    #[test]
    fn an_offset_past_a_last_line_without_a_newline_counts_it() {
        let dir = TestDir::new();
        dir.write("notes.txt", "alpha\nbeta");
        let answer = read(
            &dir,
            serde_json::json!({ "path": "notes.txt", "offset": 3 }),
        )
        .expect("the answer is not an error");
        assert!(
            answer.output.contains("no line 3"),
            "the answer says there is no such line: {}",
            answer.output
        );
        assert!(
            answer.output.contains("the file has 2 lines"),
            "the last line is counted: {}",
            answer.output
        );
    }

    /// The count of lines says `line` for one line, not `1 lines`.
    #[test]
    fn the_count_of_lines_says_line_for_one() {
        let dir = TestDir::new();
        dir.write("one.txt", "alpha");
        let answer = read(&dir, serde_json::json!({ "path": "one.txt", "offset": 9 }))
            .expect("the answer is not an error");
        assert!(
            answer.output.contains("the file has 1 line]"),
            "one line is said as one line: {}",
            answer.output
        );
        assert!(
            !answer.output.contains("1 lines"),
            "the count does not say '1 lines': {}",
            answer.output
        );
    }

    /// A last line without a newline is counted past the call's limit
    /// too: the answer says the file has an unread line, or the model
    /// would never ask for it.
    #[test]
    fn a_last_line_without_a_newline_is_counted_past_the_limit() {
        let dir = TestDir::new();
        dir.write("three.txt", "a\nb\nc");
        let answer = read(
            &dir,
            serde_json::json!({ "path": "three.txt", "offset": 1, "limit": 2 }),
        )
        .expect("the file is read");
        assert!(answer.truncated, "a line is left unread");
        assert!(
            answer
                .output
                .contains("[truncated: 1 more line in the file; call again with offset 3]"),
            "the unread last line is counted: {}",
            answer.output
        );
    }

    /// An `offset` past the last line is answered with the count of
    /// lines the file has and the word that there is no such line: no
    /// error, and nothing truncated.
    #[test]
    fn an_offset_past_the_last_line_says_how_many_lines_the_file_has() {
        let dir = TestDir::new();
        dir.write("two.txt", "alpha\nbeta\n");
        let answer = read(&dir, serde_json::json!({ "path": "two.txt", "offset": 99 }))
            .expect("the answer is not an error");
        assert_eq!(answer.error, None);
        assert!(!answer.truncated);
        assert!(
            answer.output.contains("no line 99"),
            "the answer says there is no such line: {}",
            answer.output
        );
        assert!(
            answer.output.contains("the file has 2 lines"),
            "the answer says how many lines the file has: {}",
            answer.output
        );
    }

    /// The byte cap is exactly 64 KiB, and the numbered output stays
    /// inside it as tight as whole lines allow: one more line would
    /// not have fit.
    #[test]
    fn the_byte_cap_is_exactly_64_kib_and_the_answer_stays_inside_it() {
        assert_eq!(BYTE_CAP, 65_536, "the cap is 64 KiB");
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
        let (numbered, notice) = answer
            .output
            .split_once("\n[truncated:")
            .expect("the byte cap cut the lines");
        assert!(
            numbered.len() <= BYTE_CAP,
            "the numbered output stays inside the cap: {} bytes",
            numbered.len()
        );
        let lines = numbered.lines().count();
        let next_len = prefix_len(u64::try_from(lines).unwrap_or(u64::MAX) + 1)
            .saturating_add(line.len())
            .saturating_add(1);
        assert!(
            numbered.len().saturating_add(next_len) > BYTE_CAP,
            "the cap is tight: {} bytes held, a line of {next_len} more would fit",
            numbered.len()
        );
        assert!(!notice.is_empty());
        assert!(answer.truncated);
    }

    /// The directory guard speaks for itself: the error carries the
    /// guard's own message, not only the operating system's.
    #[test]
    fn the_directory_guard_names_itself() {
        let dir = TestDir::new();
        let error = read(&dir, serde_json::json!({ "path": "." })).expect_err("not read");
        let shown = error.to_string();
        assert!(shown.contains("it is a directory, not a file"), "{shown}");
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
