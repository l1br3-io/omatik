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

use std::io::Read;
use std::os::unix::io::FromRawFd;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};

use omatik_core::adapter::{Cancel, ToolSpec};
use serde_json::Value;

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
    environment: &[(String, String)],
    cancel: &Cancel,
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
    execute(command, &dir, timeout_secs, environment, cancel).await
}

/// Runs one command and collects its output.
async fn execute(
    command: &str,
    dir: &Path,
    timeout_secs: u32,
    environment: &[(String, String)],
    cancel: &Cancel,
) -> Result<Answer, ToolError> {
    let mut shell = tokio::process::Command::new("/bin/sh");
    shell.arg("-c").arg(command).current_dir(dir);
    shell.stdin(Stdio::null());
    // What a command sees is handed in, never omatik's whole
    // environment: exactly the filtered list, nothing inherited.
    shell.env_clear().envs(environment.iter().cloned());
    // The child leads a process group of its own, so a time limit can
    // end the command and everything it started together. A dropped
    // call takes its child with it.
    shell.process_group(0);
    shell.kill_on_drop(true);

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
    // The read end is owned from here on: the `File` closes it on every
    // path, including a spawn that fails.
    // SAFETY: `read_fd` is the pipe's read end, open and owned by no
    // one else; the `File` is its only owner from now on.
    let pipe_read = unsafe { std::fs::File::from_raw_fd(read_fd) };
    // SAFETY: `libc::dup` gives a new descriptor for the pipe's write
    // end, or a negative number and no new descriptor to own.
    let second_write = unsafe { libc::dup(write_fd) };
    if second_write < 0 {
        let cause = format!("a second write end: {}", std::io::Error::last_os_error());
        // SAFETY: `write_fd` is the pipe's write end, open and owned by
        // no one else; closing it leaves nothing dangling, and the read
        // end is closed when `pipe_read` drops.
        unsafe {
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

    let mut child = shell.spawn().map_err(|cause| ToolError::Spawn {
        tool: NAME,
        command: command.to_owned(),
        cause: cause.to_string(),
    })?;
    // The `Command` holds the parent's copies of the write ends; they
    // must close now, or reading the pipe never sees its end.
    drop(shell);
    // A dropped call takes the whole group with it, not only the leader.
    let mut guard = GroupOnDrop {
        pid: child.id().and_then(|pid| i32::try_from(pid).ok()),
    };

    // The output is read on its own thread, never on the run: a call
    // that is dropped mid-command cannot hold the host's runtime, and
    // a time limit ends the wait without having to end the reading.
    let collected = Arc::new(Mutex::new(Vec::new()));
    let (read_done, read_finished) = std::sync::mpsc::channel();
    let mut pipe = pipe_read;
    let buffer = Arc::clone(&collected);
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8 * 1024];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    let mut taken = buffer
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    taken.extend_from_slice(chunk.get(..read).unwrap_or_default());
                }
            }
        }
        drop(pipe);
        let _ = read_done.send(());
    });

    // The time limit is around the command, and the run's cancel flag
    // is looked at while the command runs: when either one lands, the
    // whole group is killed and the answer is the output so far. The
    // wait is cut into short slices; `Child::wait` is cancel safe, so
    // no exit status is ever lost between them.
    let limit = std::time::Duration::from_secs(u64::from(timeout_secs));
    let started_at = std::time::Instant::now();
    let poll = std::time::Duration::from_millis(50);
    let mut timed_out = false;
    let mut cancelled = false;
    let status = loop {
        let waited = started_at.elapsed();
        let slice = poll.min(limit.saturating_sub(waited));
        let slice_result = tokio::time::timeout(slice, child.wait()).await;
        match slice_result {
            Ok(result) => {
                break result.map_err(|cause| ToolError::Spawn {
                    tool: NAME,
                    command: command.to_owned(),
                    cause: cause.to_string(),
                })?;
            }
            Err(_slice_over) => {
                if cancel.is_cancelled() {
                    cancelled = true;
                    kill_group(&mut child);
                    break reaped(&mut child, command).await?;
                }
                if waited >= limit {
                    timed_out = true;
                    kill_group(&mut child);
                    break reaped(&mut child, command).await?;
                }
            }
        }
    };
    // The child is reaped: a later drop of the guard must not signal a
    // group whose number another process may hold by then.
    guard.pid = None;

    // Take the output: normally the reader finished when the command
    // did; give it two seconds more, then take what is there.
    let _ = read_finished.recv_timeout(std::time::Duration::from_secs(2));
    let text = {
        let mut taken = collected
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut *taken)
    };
    let text = String::from_utf8_lossy(&text).into_owned();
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
    if cancelled {
        answer.error = Some("the run was cancelled and the command was killed".to_owned());
    } else if timed_out {
        answer.error = Some(format!(
            "the command timed out after {timeout_secs} seconds and was killed"
        ));
    }
    Ok(answer)
}

/// Waits the child out after its group was killed, so no zombie is
/// left behind. The group is gone, so the pipe ends at once and the
/// reading thread finishes.
async fn reaped(child: &mut tokio::process::Child, command: &str) -> Result<ExitStatus, ToolError> {
    child.wait().await.map_err(|cause| ToolError::Spawn {
        tool: NAME,
        command: command.to_owned(),
        cause: cause.to_string(),
    })
}

/// Kills the child's whole process group: the command and everything
/// it started.
fn kill_group(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        // The child leads a process group of its own, so the group's
        // number is the child's pid; a negative pid names the group.
        let group = i32::try_from(pid).unwrap_or(i32::MAX).wrapping_neg();
        // SAFETY: sending SIGKILL to the child's process group ends
        // processes; nothing is written through the signal, and the
        // descriptor table is untouched.
        let _ = unsafe { libc::kill(group, libc::SIGKILL) };
    }
}

/// Ends the child's process group when the call goes away without an
/// answer. Tokio kills the leader on drop; a child that outlives its
/// leader does not die with it, so the group is signalled too.
struct GroupOnDrop {
    /// The child's pid while the command runs. `None` once the child
    /// is reaped, so a late drop never signals a reused pid.
    pid: Option<i32>,
}

impl Drop for GroupOnDrop {
    fn drop(&mut self) {
        if let Some(pid) = self.pid {
            // SAFETY: SIGKILL to the child's own group ends the command
            // and everything it started; nothing is written through the
            // signal.
            let _ = unsafe { libc::kill(pid.wrapping_neg(), libc::SIGKILL) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::{TestDir, block_on};
    use omatik_core::adapter::{CallRequest, Cancel, Tools};
    use std::time::Duration;

    fn as_map(arguments: serde_json::Value) -> serde_json::Map<String, Value> {
        arguments
            .as_object()
            .cloned()
            .expect("the test arguments are an object")
    }

    fn run(dir: &Path, arguments: serde_json::Value) -> Result<Answer, ToolError> {
        block_on(super::run(&as_map(arguments), dir, &[], &Cancel::new()))
    }

    /// How many descriptors this process holds, as `/dev/fd` lists
    /// them. The list exists on macOS and on Linux.
    fn count_open_fds() -> usize {
        std::fs::read_dir("/dev/fd")
            .expect("/dev/fd lists the open descriptors")
            .count()
    }

    /// The process id of a process whose command line carries `needle`,
    /// or none. The list comes from `ps`, which ends at once.
    fn pid_with_argument(needle: &str) -> Option<i32> {
        let listed = std::process::Command::new("/bin/ps")
            .arg("-axo")
            .arg("pid=,command=")
            .output()
            .expect("ps lists the processes");
        let text = String::from_utf8_lossy(&listed.stdout);
        for row in text.lines() {
            if !row.contains(needle) {
                continue;
            }
            let pid = row
                .split_whitespace()
                .next()
                .and_then(|word| word.parse::<i32>().ok());
            if pid.is_some() {
                return pid;
            }
        }
        None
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
                    &[],
                    &Cancel::new(),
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

    /// A command that starts a long sleep in the background and waits,
    /// with a one-second limit, returns within a few seconds, and the
    /// sleep is gone: the whole process group is killed.
    #[test]
    fn a_command_over_its_time_limit_is_killed_with_its_group() {
        let dir = TestDir::new();
        let started = std::time::Instant::now();
        let waited = block_on(async {
            tokio::time::timeout(
                Duration::from_secs(15),
                super::run(
                    &as_map(serde_json::json!({
                        "command": "/bin/sleep 3000 & echo $!; wait",
                        "timeout": 1
                    })),
                    dir.path(),
                    &[],
                    &Cancel::new(),
                ),
            )
            .await
        });
        let answer = waited
            .expect("the one-second limit ends the command in a few seconds")
            .expect("the command runs");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(10),
            "the command ended quickly, not after the sleep: {elapsed:?}"
        );
        let error = answer.error.expect("a timeout is an error");
        assert!(error.contains("timed out"), "{error}");
        assert!(
            answer.output.contains("exit status:"),
            "the exit status is still the last line: {}",
            answer.output
        );
        let pid_line = answer.output.lines().next().unwrap_or_default();
        let pid: i32 = pid_line
            .trim()
            .parse()
            .expect("the background sleep's process id is in the output");
        // The sleep is gone: kill with signal 0 asks whether it is
        // there, and the answer is no once it is reaped.
        let mut gone = false;
        for _ in 0..50 {
            // SAFETY: asking the system whether process `pid` exists;
            // signal 0 changes nothing.
            if unsafe { libc::kill(pid, 0) } != 0 {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(gone, "the background sleep is gone");
    }

    /// A command that cannot start leaves no descriptor behind: ten
    /// failed spawns do not add an entry to `/dev/fd`. Other tests run
    /// beside this one, so a round whose count moved by a little is
    /// retried; a real leak adds ten every round.
    #[test]
    fn a_failed_spawn_leaves_no_descriptor_open() {
        let dir = TestDir::new();
        for _ in 0..20 {
            let before = count_open_fds();
            for _ in 0..10 {
                // The call fails: the directory does not exist, so the
                // command cannot start at all.
                let outcome = run(
                    dir.path(),
                    serde_json::json!({ "command": "/bin/true", "cwd": "no-such-directory" }),
                );
                assert!(outcome.is_err(), "a bad cwd cannot run a command");
            }
            let after = count_open_fds();
            if after <= before {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("ten failed spawns left descriptors open");
    }

    /// A call that is dropped while its command runs takes the whole
    /// process group with it, not only the shell that led it: the
    /// command started a sleep, and after the drop no process with the
    /// sleep's unique argument may exist.
    #[test]
    fn a_dropped_call_kills_the_whole_process_group() {
        let dir = TestDir::new();
        // The test's process id is in the sleep's argument, so the
        // process is ours and no other test's.
        let marker = format!("61.{}", std::process::id());
        let command = format!("echo go; /bin/sleep {marker}; echo never");
        // Drop the call 300 milliseconds in: the timeout ends (and so
        // drops) the future while the command is still running.
        let dropped = block_on(async {
            tokio::time::timeout(
                Duration::from_millis(300),
                super::run(
                    &as_map(serde_json::json!({ "command": command })),
                    dir.path(),
                    &[],
                    &Cancel::new(),
                ),
            )
            .await
        });
        assert!(
            dropped.is_err(),
            "the call is dropped while the sleep still runs"
        );
        // Within five seconds nothing with the marker may exist.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut gone = false;
        while std::time::Instant::now() < deadline {
            if pid_with_argument(&marker).is_none() {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        // Whatever the answer, the test ends no process of its own: if
        // something with the marker is still there, kill it by the pid
        // the system named.
        if let Some(pid) = pid_with_argument(&marker) {
            // SAFETY: ending this test's own leftover sleep by its pid;
            // SIGKILL writes nothing.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
        assert!(gone, "the sleep died with the dropped call");
    }

    /// A cancel ends a shell call at once: the call is answered with
    /// the output so far and an error that says the run was cancelled,
    /// and no process of the command is left behind.
    #[test]
    fn a_cancel_ends_a_shell_call_at_once() {
        let dir = TestDir::new();
        // The test's process id is in the sleep's argument, so the
        // process is ours and no other test's.
        let marker = format!("63.{}", std::process::id());
        let command = format!("echo before; /bin/sleep {marker}; echo after");
        let cancel = Cancel::new();
        let thread_cancel = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            thread_cancel.cancel();
        });
        let started = std::time::Instant::now();
        let answered = block_on(async {
            let builtin = crate::Builtin::new(dir.path());
            let call = CallRequest {
                call: "call_1".to_owned(),
                tool: "shell".to_owned(),
                arguments: as_map(serde_json::json!({ "command": command })),
            };
            tokio::time::timeout(Duration::from_secs(5), builtin.run(&call, cancel.clone())).await
        });
        let outcome = answered.expect("the cancelled call answers within five seconds");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the cancel ends the call at once, not after the sleep: {:?}",
            started.elapsed()
        );
        let error = outcome.error.expect("a cancelled call is an error");
        assert!(error.contains("cancel"), "{error}");
        assert!(
            outcome.output.contains("before"),
            "the output so far is the answer: {}",
            outcome.output
        );
        assert!(
            !outcome.output.contains("after"),
            "nothing after the cancel is waited for: {}",
            outcome.output
        );
        // No process is left: within five seconds nothing with the
        // marker may exist, and whatever is found is killed by its pid.
        let mut gone = false;
        for _ in 0..50 {
            if pid_with_argument(&marker).is_none() {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if let Some(pid) = pid_with_argument(&marker) {
            // SAFETY: ending this test's own leftover sleep by its pid;
            // SIGKILL writes nothing.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
        assert!(gone, "no process of the command is left");
    }

    /// A `timeout` over 3,600 is an error.
    #[test]
    fn a_timeout_over_the_cap_is_an_error() {
        let dir = TestDir::new();
        let error = run(
            dir.path(),
            serde_json::json!({ "command": "echo hi", "timeout": 3601 }),
        )
        .expect_err("a timeout over the cap is an error");
        let shown = error.to_string();
        assert!(shown.contains("timeout"), "{shown}");
        assert!(shown.contains("3600"), "{shown}");
    }

    /// A `timeout` of 0 is an error.
    #[test]
    fn a_timeout_of_0_is_an_error() {
        let dir = TestDir::new();
        let error = run(
            dir.path(),
            serde_json::json!({ "command": "echo hi", "timeout": 0 }),
        )
        .expect_err("a timeout of 0 is an error");
        let shown = error.to_string();
        assert!(shown.contains("timeout"), "{shown}");
    }

    /// No `timeout` means 120 seconds.
    #[test]
    fn no_timeout_means_the_default_of_120_seconds() {
        assert_eq!(DEFAULT_TIMEOUT_SECS, 120);
    }

    /// The command sees the filtered environment the host hands the
    /// tool: the key variable and the listed one are not in what it
    /// sees, the unlisted one is.
    #[test]
    fn the_command_sees_the_handed_environment_and_nothing_more() {
        let dir = TestDir::new();
        let given = vec![
            ("OMATIK_API_KEY".to_owned(), "its value".to_owned()),
            ("LISTED_SECRET".to_owned(), "hidden".to_owned()),
            ("MY_TOOL_VAR".to_owned(), "visible".to_owned()),
        ];
        let filtered =
            crate::env::command_environment(given, "OMATIK_API_KEY", &["LISTED_SECRET".to_owned()]);
        let builtin = crate::Builtin::new(dir.path()).with_environment(filtered);
        let call = CallRequest {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            arguments: as_map(serde_json::json!({ "command": "/usr/bin/env" })),
        };
        let outcome = block_on(builtin.run(&call, Cancel::new()));
        assert_eq!(outcome.error, None);
        assert!(
            outcome.output.contains("MY_TOOL_VAR=visible"),
            "the unlisted variable is there: {}",
            outcome.output
        );
        assert!(
            !outcome.output.contains("OMATIK_API_KEY"),
            "the key variable is not in what the command sees: {}",
            outcome.output
        );
        assert!(
            !outcome.output.contains("LISTED_SECRET"),
            "the listed variable is not in what the command sees: {}",
            outcome.output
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
