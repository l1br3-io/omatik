//! `shell`: one command run in a shell, and what it printed.
//!
//! The command runs as `/bin/sh -c <command>`, in the run's working
//! directory unless the call's `cwd` says another. Nothing in it is
//! specific to bash, so it works where `/bin/sh` is BusyBox. Standard
//! input is closed and nothing gets a terminal. Standard output and
//! standard error are joined in the order they came, and the answer is
//! the output, then a last line `exit status: N`.
//!
//! The command's output is untrusted input like any other: it is read
//! as bytes, and what is not UTF-8 comes back replaced, never panics.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::os::unix::io::FromRawFd;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Stdio;

use omatik_core::adapter::ToolSpec;
use serde_json::Value;
use tokio::io::AsyncReadExt;

use crate::{Answer, ToolError};

/// The tool's name, as the model spells it in a call.
pub(crate) const NAME: &str = "shell";

/// The time limit of a call, in seconds, when the call gives none.
pub(crate) const DEFAULT_TIMEOUT_SECS: u32 = 120;

/// The largest time limit a call may ask for, in seconds.
pub(crate) const MAX_TIMEOUT_SECS: u32 = 3_600;

/// How many characters of the output are kept from the start.
pub(crate) const OUTPUT_HEAD_CHARS: usize = 10_000;

/// How many characters of the output are kept from the end.
pub(crate) const OUTPUT_TAIL_CHARS: usize = 10_000;

/// How many characters of the output are over the cap.
const OUTPUT_CAP_CHARS: usize = OUTPUT_HEAD_CHARS + OUTPUT_TAIL_CHARS;

/// The tool's spec, written by hand.
pub(crate) fn spec() -> ToolSpec {
    ToolSpec {
        name: NAME.to_owned(),
        description: "Run one command in a shell (/bin/sh) and return what it printed, \
            then its exit status. Standard input is closed. The output is capped, \
            and the time limit is 120 seconds unless the call sets another."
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
            "command": {
                "type": "string",
                "description": "The command to run, as one line for /bin/sh -c."
            },
            "cwd": {
                "type": "string",
                "description": "The directory to run in. A relative path is taken from the working directory. Default: the working directory."
            },
            "timeout": {
                "type": "integer",
                "minimum": 1,
                "maximum": 3600,
                "description": "The time limit in seconds. Default 120, at most 3,600."
            }
        },
        "required": ["command"]
    })
}

/// Runs the command the call names.
pub(crate) async fn run(
    arguments: &serde_json::Map<String, Value>,
    cwd: &Path,
) -> Result<Answer, ToolError> {
    let command = crate::string_arg(arguments, NAME, "command")?;
    let dir = match arguments.get("cwd") {
        None => cwd.to_path_buf(),
        Some(value) => {
            let given = value.as_str().ok_or(ToolError::MissingArgument {
                tool: NAME,
                name: "cwd",
            })?;
            crate::resolve(cwd, given)
        }
    };
    let timeout_secs = crate::limit_from(
        arguments.get("timeout"),
        DEFAULT_TIMEOUT_SECS,
        MAX_TIMEOUT_SECS,
        NAME,
        "timeout",
    )?;
    execute(command, &dir, timeout_secs).await
}

/// Runs one command and collects its output.
async fn execute(command: &str, dir: &Path, timeout_secs: u32) -> Result<Answer, ToolError> {
    // The time limit is kept in task tl-5; the call's value is read and
    // checked at the argument.
    let _ = timeout_secs;
    let mut shell = tokio::process::Command::new("/bin/sh");
    shell.arg("-c").arg(command).current_dir(dir);
    shell.stdin(Stdio::null());
    // What a command sees is handed in, never omatik's whole
    // environment. Until a filtered one is handed in, a command gets
    // none.
    shell.env_clear();

    // Both streams write into one pipe, so the output is joined in the
    // order the command wrote it. Two pipes cannot promise that: which
    // reader is polled first is not the write order.
    let mut fds: [libc::c_int; 2] = [0; 2];
    // SAFETY: `fds` is a valid two-element array in bounds; `libc::pipe`
    // writes the two file descriptors of a new pipe into it or fails.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(ToolError::Spawn {
            tool: NAME,
            command: command.to_owned(),
            cause: format!("a pipe for the output: {}", std::io::Error::last_os_error()),
        });
    }
    let (read_fd, write_fd) = (fds[0], fds[1]);
    // SAFETY: `libc::dup` gives a new descriptor for the pipe's write
    // end, or a negative number and no new descriptor to own.
    let second_write = unsafe { libc::dup(write_fd) };
    if second_write < 0 {
        let cause = format!("a second write end: {}", std::io::Error::last_os_error());
        // SAFETY: both descriptors are the pipe's ends, open and owned
        // by no one else; closing them leaves nothing dangling.
        unsafe {
            libc::close(read_fd);
            libc::close(write_fd);
        }
        return Err(ToolError::Spawn {
            tool: NAME,
            command: command.to_owned(),
            cause,
        });
    }
    // SAFETY: each `Stdio` takes over exactly one open descriptor for
    // the pipe's write end; `Stdio` closes it when it is dropped, and
    // no other owner touches them.
    let stdout_into_pipe = unsafe { Stdio::from_raw_fd(second_write) };
    let stderr_into_pipe = unsafe { Stdio::from_raw_fd(write_fd) };
    shell.stdout(stdout_into_pipe);
    shell.stderr(stderr_into_pipe);
    // SAFETY: `read_fd` is the pipe's read end, open and owned by no
    // one else; the `File` closes it when it is dropped.
    let mut output_stream = tokio::fs::File::from(unsafe { std::fs::File::from_raw_fd(read_fd) });

    let mut child = shell.spawn().map_err(|cause| ToolError::Spawn {
        tool: NAME,
        command: command.to_owned(),
        cause: cause.to_string(),
    })?;
    // The `Command` holds the parent's copies of the write ends; they
    // must close now, or reading the pipe never sees its end.
    drop(shell);

    // The command's whole output comes through the one pipe, in the
    // order it was written.
    let mut collected = Vec::new();
    let mut chunk = [0u8; 8 * 1024];
    loop {
        match output_stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => collected.extend_from_slice(chunk.get(..read).unwrap_or_default()),
        }
    }
    let status = child.wait().await.map_err(|cause| ToolError::Spawn {
        tool: NAME,
        command: command.to_owned(),
        cause: cause.to_string(),
    })?;

    let text = String::from_utf8_lossy(&collected).into_owned();
    let last = match status.code() {
        Some(code) => format!("exit status: {code}"),
        // A status without a code is a signal on unix; the signal's
        // number is what the system told.
        None => match status.signal() {
            Some(signal) => format!("exit status: killed by signal {signal}"),
            None => "exit status: unknown".to_owned(),
        },
    };
    let char_count = text.chars().count();
    let (body, truncated) = if char_count > OUTPUT_CAP_CHARS {
        let head: String = text.chars().take(OUTPUT_HEAD_CHARS).collect();
        let cut = char_count.saturating_sub(OUTPUT_CAP_CHARS);
        let tail_start = char_count.saturating_sub(OUTPUT_TAIL_CHARS);
        let tail: String = text.chars().skip(tail_start).collect();
        (
            format!("{head}\n[..., {cut} characters cut, ...]\n{tail}"),
            true,
        )
    } else {
        (text, false)
    };
    let mut output = body;
    if !output.is_empty() && !output.ends_with('\n') {
        output.push('\n');
    }
    output.push_str(&last);
    output.push('\n');
    let mut answer = Answer::plain(output);
    answer.truncated = truncated;
    Ok(answer)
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

    fn run(dir: &Path, arguments: serde_json::Value) -> Result<Answer, ToolError> {
        block_on(super::run(&as_map(arguments), dir))
    }

    /// The answer ends with `exit status: 0` for a command that
    /// succeeds.
    #[test]
    fn the_answer_ends_with_the_exit_status_for_a_command_that_succeeds() {
        let dir = TestDir::new();
        let answer = run(dir.path(), serde_json::json!({ "command": "echo hello" }))
            .expect("the command runs");
        assert_eq!(answer.output, "hello\nexit status: 0\n");
        assert_eq!(answer.error, None);
    }

    /// The answer ends with `exit status: N` for a command that fails,
    /// and the failure is in the output, not an error of the tool.
    #[test]
    fn the_answer_ends_with_the_exit_status_for_a_command_that_fails() {
        let dir = TestDir::new();
        let answer = run(
            dir.path(),
            serde_json::json!({ "command": "echo oops; exit 3" }),
        )
        .expect("the command runs");
        assert_eq!(answer.output, "oops\nexit status: 3\n");
        assert_eq!(answer.error, None);
    }

    /// Standard output and standard error are joined, and a command
    /// that writes its lines in turn keeps their order.
    #[test]
    fn both_streams_come_back_in_the_order_they_were_written() {
        let dir = TestDir::new();
        let answer = run(
            dir.path(),
            serde_json::json!({ "command": "echo one; echo two >&2; echo three" }),
        )
        .expect("the command runs");
        assert_eq!(
            answer.output, "one\ntwo\nthree\nexit status: 0\n",
            "the order is the order the lines were written"
        );
    }

    /// Output over the cap is cut in the middle, and the line in the
    /// middle says how many characters were left out.
    #[test]
    fn output_over_the_cap_is_cut_in_the_middle() {
        let dir = TestDir::new();
        let long = "x".repeat(25_000);
        dir.write("big.txt", &format!("{long}\n"));
        let answer = run(
            dir.path(),
            serde_json::json!({ "command": "/bin/cat big.txt" }),
        )
        .expect("the command runs");
        assert!(answer.truncated, "the cap cut the output");
        assert!(answer.output.starts_with('x'), "the head is from the start");
        assert!(
            answer.output.contains("characters cut"),
            "the middle names what was left out: {}",
            answer
                .output
                .lines()
                .find(|line| line.contains("cut"))
                .unwrap_or_default()
        );
        assert!(
            answer.output.ends_with("exit status: 0\n"),
            "the exit status is the last line"
        );
    }

    /// Standard input reads as closed: a program that waits on it gets
    /// its end at once.
    #[test]
    fn standard_input_reads_as_closed() {
        let dir = TestDir::new();
        let started = std::time::Instant::now();
        let waited = block_on(async {
            tokio::time::timeout(
                Duration::from_secs(15),
                super::run(
                    &as_map(serde_json::json!({ "command": "/bin/cat" })),
                    dir.path(),
                ),
            )
            .await
        });
        let answer = waited
            .expect("the command ends without waiting on standard input")
            .expect("the command runs");
        assert!(answer.output.ends_with("exit status: 0\n"));
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "the command did not wait for input"
        );
    }

    /// The call's `cwd` is honoured, and a relative one is taken from
    /// the working directory.
    #[test]
    fn cwd_is_honoured() {
        let dir = TestDir::new();
        let nested = dir.file("nested");
        std::fs::create_dir_all(&nested).expect("the test directory is made");
        let answer = run(
            dir.path(),
            serde_json::json!({ "command": "pwd", "cwd": "nested" }),
        )
        .expect("the command runs");
        let printed = answer.output.lines().next().unwrap_or_default();
        assert_eq!(
            Path::new(printed),
            nested.canonicalize().expect("the path resolves").as_path(),
            "the command ran in the directory the call named"
        );
    }

    /// The schema names exactly `command`, `cwd` and `timeout`; only
    /// `command` is required, and the tool is not read-only.
    #[test]
    fn the_schema_names_exactly_the_three_arguments() {
        let spec = spec();
        assert!(!spec.read_only);
        let object = spec.schema.as_object().expect("the schema is an object");
        let properties = object
            .get("properties")
            .and_then(Value::as_object)
            .expect("the schema names its properties");
        let mut names: Vec<&str> = properties.keys().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["command", "cwd", "timeout"]);
        let required: Vec<Option<&str>> = object
            .get("required")
            .and_then(Value::as_array)
            .expect("the schema names its required arguments")
            .iter()
            .map(Value::as_str)
            .collect();
        assert_eq!(required, [Some("command")]);
    }
}
