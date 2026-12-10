//! One hook run: starting it as `/bin/sh -c <command>` in the run's
//! working directory, the JSON on its standard input, and what its
//! exit code means.
//!
//! Nothing is shown while a hook runs: its two streams are read here,
//! and what they carried is kept as text. Hook output is untrusted
//! input like any other: it is read as bytes, and what is not UTF-8
//! comes back replaced, never panics, and is never parsed.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Stdio;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::config::Hook;

/// What came of one hook that ran, less the hook's own command: the
/// adapter spells the core's outcome out of it.
pub(crate) struct RanHook {
    /// For a block, what the hook wrote on standard error; for a
    /// failure, what went wrong; none when it said nothing.
    pub(crate) reason: Option<String>,
    /// Whether the hook said stop. Only its own exit code 2 says so.
    pub(crate) blocked: bool,
    /// How long the hook ran, in milliseconds.
    pub(crate) duration_ms: u64,
}

/// Runs one hook: `/bin/sh -c <command>` in the working directory, the
/// JSON on standard input, exactly the environment handed in, and
/// nothing of omatik's own. Its two streams are read while it runs and
/// nothing of them is shown; standard output has no say, and standard
/// error is the reason of a block.
///
/// The exit code means what the spec's table says: 0 goes on, 2 blocks
/// with the standard error as the reason, and any other end - another
/// code, a hook that could not start, a wait that failed - is an
/// error, and the action goes on.
pub(crate) async fn run_one(
    hook: &Hook,
    cwd: &Path,
    environment: &[(String, String)],
    input: &[u8],
) -> RanHook {
    let started = std::time::Instant::now();
    let mut shell = tokio::process::Command::new("/bin/sh");
    shell.arg("-c").arg(&hook.command).current_dir(cwd);
    // What a hook sees is handed in, never omatik's whole environment:
    // exactly the filtered list the host built, nothing inherited.
    shell.env_clear().envs(environment.iter().cloned());
    shell.stdin(Stdio::piped());
    shell.stdout(Stdio::piped());
    shell.stderr(Stdio::piped());

    let mut child = match shell.spawn() {
        Ok(child) => child,
        Err(cause) => {
            return RanHook {
                reason: Some(format!("the hook could not start: {cause}")),
                blocked: false,
                duration_ms: elapsed_ms(&started),
            };
        }
    };

    // The JSON goes out on standard input, and its end follows at once,
    // so a hook that reads to the end reads an end. A hook that never
    // reads gets the write's own error, and nothing of it is ours to
    // keep.
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input).await;
    }

    // Both streams are read to their ends while the wait goes on, so a
    // hook that writes a pipeful is never stuck on a full pipe of its
    // own.
    let (stdout_bytes, stderr_bytes, status) = tokio::join!(
        read_pipe(child.stdout.take()),
        read_pipe(child.stderr.take()),
        child.wait(),
    );
    let stderr = String::from_utf8_lossy(&stderr_bytes);
    let (blocked, reason) = match &status {
        Ok(status) => match status.code() {
            Some(0) => (false, None),
            Some(2) => {
                let reason = stderr.trim();
                (true, (!reason.is_empty()).then(|| reason.to_owned()))
            }
            Some(code) => {
                let mut reason = format!("the hook exited with status {code}");
                let said = stderr.trim();
                if !said.is_empty() {
                    reason.push_str(": ");
                    reason.push_str(said);
                }
                (false, Some(reason))
            }
            // A status without a code is a signal on unix; the signal's
            // number is what the system told.
            None => {
                let reason = match status.signal() {
                    Some(signal) => format!("the hook was killed by signal {signal}"),
                    None => String::from("the hook ended without an exit status"),
                };
                (false, Some(reason))
            }
        },
        Err(cause) => (
            false,
            Some(format!("the hook could not be waited for: {cause}")),
        ),
    };
    // Standard output is kept, not used: the spec's table gives it no
    // say at any exit code.
    let _ = stdout_bytes;
    RanHook {
        reason,
        blocked,
        duration_ms: elapsed_ms(&started),
    }
}

/// Reads one pipe of a hook to its end, as bytes. A pipe that was not
/// there reads as nothing; a read error leaves what came before it,
/// and is not ours to keep.
async fn read_pipe<R: tokio::io::AsyncRead + Unpin>(pipe: Option<R>) -> Vec<u8> {
    let mut buffer = Vec::new();
    if let Some(mut pipe) = pipe {
        let _ = pipe.read_to_end(&mut buffer).await;
    }
    buffer
}

/// How long since `started`, in milliseconds. A wait longer than a
/// u64 holds is beyond absurd; the answer is the largest number then.
fn elapsed_ms(started: &std::time::Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use omatik_core::adapter::Moment;

    use super::run_one;
    use crate::config::Hook;
    use crate::testdir::{TestDir, block_on};

    /// A hook that copies its standard input to a file in the working
    /// directory, so the test can read what it was given.
    fn copy_input_hook() -> Hook {
        Hook {
            event: Moment::BeforeTool,
            command: String::from("cat > captured.json"),
            timeout_s: 30,
        }
    }

    /// The JSON on standard input has the moment, the run's id, the
    /// directory, and at a tool moment the tool and the arguments.
    #[test]
    fn the_json_on_standard_input_carries_the_moment_run_cwd_tool_and_arguments() {
        let dir = TestDir::new();
        let input = serde_json::json!({
            "event": "before_tool",
            "run": "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b",
            "cwd": dir.path().display().to_string(),
            "tool": "read_file",
            "arguments": { "path": "notes.txt" },
        });
        let ran = block_on(run_one(
            &copy_input_hook(),
            dir.path(),
            &[],
            input.to_string().as_bytes(),
        ));
        assert!(!ran.blocked, "the hook went on: {:?}", ran.reason);
        assert_eq!(ran.reason, None, "nothing went wrong: {:?}", ran.reason);
        let captured =
            std::fs::read_to_string(dir.file("captured.json")).expect("the hook copied its input");
        let given: serde_json::Value =
            serde_json::from_str(&captured).expect("the copy is one JSON object");
        assert_eq!(
            given.get("event"),
            Some(&serde_json::Value::from("before_tool")),
            "the moment: {given}"
        );
        assert_eq!(
            given.get("run"),
            Some(&serde_json::Value::from("3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b")),
            "the run's id: {given}"
        );
        assert_eq!(
            given.get("cwd"),
            Some(&serde_json::Value::from(dir.path().display().to_string())),
            "the directory: {given}"
        );
        assert_eq!(
            given.get("tool"),
            Some(&serde_json::Value::from("read_file")),
            "the tool: {given}"
        );
        assert_eq!(
            given
                .get("arguments")
                .and_then(|arguments| arguments.get("path")),
            Some(&serde_json::Value::from("notes.txt")),
            "the arguments: {given}"
        );
    }

    /// Exit 0 is go on, and standard output has no say in what comes
    /// back.
    #[test]
    fn exit_zero_is_go_on_and_standard_output_is_ignored() {
        let dir = TestDir::new();
        let hook = Hook {
            event: Moment::RunStarted,
            command: String::from("echo hello"),
            timeout_s: 30,
        };
        let ran = block_on(run_one(&hook, dir.path(), &[], b"{}"));
        assert!(!ran.blocked, "exit 0 is go on");
        assert_eq!(ran.reason, None, "the output is ignored: {:?}", ran.reason);
    }

    /// Exit 2 is a block, and its reason is the hook's standard error.
    #[test]
    fn exit_two_is_a_block_whose_reason_is_the_standard_error() {
        let dir = TestDir::new();
        let hook = Hook {
            event: Moment::BeforeTool,
            command: String::from("echo no way >&2; exit 2"),
            timeout_s: 30,
        };
        let ran = block_on(run_one(&hook, dir.path(), &[], b"{}"));
        assert!(ran.blocked, "exit 2 is a block");
        assert_eq!(
            ran.reason.as_deref(),
            Some("no way"),
            "the standard error is the reason: {:?}",
            ran.reason
        );
    }

    /// Exit 1 is an error and never a block.
    #[test]
    fn exit_one_is_an_error_and_never_a_block() {
        let dir = TestDir::new();
        let hook = Hook {
            event: Moment::BeforeTool,
            command: String::from("exit 1"),
            timeout_s: 30,
        };
        let ran = block_on(run_one(&hook, dir.path(), &[], b"{}"));
        assert!(!ran.blocked, "an error is never a block");
        let reason = ran
            .reason
            .expect("an exit code that is not 0 or 2 is an error");
        assert!(
            reason.contains("status 1"),
            "the reason names the exit status: {reason}"
        );
    }

    /// A command that does not exist is an error and never a block.
    #[test]
    fn a_command_that_does_not_exist_is_an_error_and_never_a_block() {
        let dir = TestDir::new();
        let hook = Hook {
            event: Moment::BeforeTool,
            command: String::from("omatik-no-such-command-4f6b"),
            timeout_s: 30,
        };
        let ran = block_on(run_one(&hook, dir.path(), &[], b"{}"));
        assert!(!ran.blocked, "a command that cannot run is never a block");
        let reason = ran.reason.expect("a command that cannot run is an error");
        assert!(
            reason.contains("status"),
            "the reason says how the hook ended: {reason}"
        );
    }

    /// A hook that cannot start at all is an error and never a block:
    /// here the working directory is a file, so `/bin/sh` cannot run in
    /// it.
    #[test]
    fn a_hook_that_cannot_start_is_an_error_and_never_a_block() {
        let dir = TestDir::new();
        let file = dir.write("plain.txt", "not a directory");
        let hook = Hook {
            event: Moment::BeforeTool,
            command: String::from("echo hello"),
            timeout_s: 30,
        };
        let ran = block_on(run_one(&hook, &file, &[], b"{}"));
        assert!(!ran.blocked, "a hook that cannot start is never a block");
        let reason = ran.reason.expect("a hook that cannot start is an error");
        assert!(
            reason.contains("could not start"),
            "the reason says it could not start: {reason}"
        );
    }

    /// The hook runs in the run's working directory, with the
    /// environment it was built with and nothing added: a variable
    /// handed in is there with the value the test invented, and
    /// `HOME`, which was not handed in, is not. The hook says so in
    /// fixed words written to a file, and prints no environment value.
    #[test]
    fn the_hook_runs_in_the_directory_with_the_handed_environment_and_nothing_added() {
        let dir = TestDir::new();
        let hook = Hook {
            event: Moment::RunStarted,
            command: String::from(
                "{\n\
                 if [ \"$OMATIK_HAND_TEST\" = \"the value the test invented\" ]; then\n\
                 echo HANDED_AS_GIVEN\n\
                 else\n\
                 echo HANDED_NOT_AS_GIVEN\n\
                 fi\n\
                 if [ -n \"${HOME+x}\" ]; then\n\
                 echo HOME_SET\n\
                 else\n\
                 echo HOME_UNSET\n\
                 fi\n\
                 } > report.txt\n\
                 pwd > where.txt",
            ),
            timeout_s: 30,
        };
        let environment = vec![(
            String::from("OMATIK_HAND_TEST"),
            String::from("the value the test invented"),
        )];
        let ran = block_on(run_one(&hook, dir.path(), &environment, b"{}"));
        assert!(!ran.blocked, "the hook went on: {:?}", ran.reason);
        assert_eq!(ran.reason, None, "nothing went wrong: {:?}", ran.reason);
        let report = std::fs::read_to_string(dir.file("report.txt")).expect("the hook reported");
        assert_eq!(
            report, "HANDED_AS_GIVEN\nHOME_UNSET\n",
            "the handed variable arrived with its value, and nothing else did: {report:?}"
        );
        let where_it_ran = std::fs::read_to_string(dir.file("where.txt")).expect("pwd is written");
        assert_eq!(
            Path::new(where_it_ran.trim()),
            dir.path()
                .canonicalize()
                .expect("the path resolves")
                .as_path(),
            "the hook ran in the run's working directory: {where_it_ran:?}"
        );
    }
}
