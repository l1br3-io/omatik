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
use std::sync::atomic::{AtomicBool, Ordering};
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
    // Both ends are marked close-on-exec as soon as they are made: from
    // here to the end of the spawn, and for the read end the whole call
    // long, another thread of the program that embeds this crate can
    // start a child, and a child that inherited an end would keep the
    // pipe open behind the call's back. The ends that go to the command
    // still reach it: the standard library dups them into place in the
    // child, and the dup loses the flag, as it should.
    for fd in [read_fd, write_fd] {
        // SAFETY: F_SETFD on the pipe's own descriptors, owned by no
        // one else yet; only the close-on-exec bit changes.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            let cause = format!(
                "close-on-exec on the pipe: {}",
                std::io::Error::last_os_error()
            );
            // SAFETY: closing the pipe's two ends, owned by no one
            // else; nothing dangling is left, and the read end's `File`
            // below is not reached.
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
    }
    // The read end is owned from here on: the `File` closes it on every
    // path, including a spawn that fails.
    // SAFETY: `read_fd` is the pipe's read end, open and owned by no
    // one else; the `File` is its only owner from now on.
    let pipe_read = unsafe { std::fs::File::from_raw_fd(read_fd) };
    // SAFETY: `dup_cloexec` gives a new descriptor for the pipe's write
    // end, or a negative number and no new descriptor to own.
    let second_write = dup_cloexec(write_fd);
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
    // A dropped call takes the whole group with it, not only the
    // leader, and stops the reading with it.
    let stop = Arc::new(AtomicBool::new(false));
    let mut guard = GroupOnDrop {
        pid: child.id().and_then(|pid| i32::try_from(pid).ok()),
        stop: Arc::clone(&stop),
    };

    // The output is read on its own thread, never on the run: a call
    // that is dropped mid-command cannot hold the host's runtime, and
    // a time limit ends the wait without having to end the reading.
    // The pipe is read without blocking, in small slices, so the
    // reader can stop itself when the stop flag goes up: once the call
    // is answered, a child that still holds the pipe cannot hold the
    // reader too.
    set_nonblocking(&pipe_read, true).map_err(|cause| ToolError::Spawn {
        tool: NAME,
        command: command.to_owned(),
        cause: cause.to_string(),
    })?;
    let kept = Arc::new(Mutex::new(None));
    let (read_done, read_finished) = std::sync::mpsc::channel();
    let mut pipe = pipe_read;
    let buffer = Arc::clone(&kept);
    let thread_stop = Arc::clone(&stop);
    std::thread::spawn(move || {
        reader_started();
        let mut chunk = [0u8; 8 * 1024];
        let mut keeper = OutputKeeper::new();
        let mut pending: Vec<u8> = Vec::new();
        loop {
            if thread_stop.load(Ordering::Relaxed) {
                break;
            }
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => {
                    push_bytes(
                        &mut keeper,
                        &mut pending,
                        chunk.get(..read).unwrap_or_default(),
                    );
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
        if !pending.is_empty() {
            // The stream ended inside a character: the whole-buffer
            // decode would say the same, one replacement.
            keeper.push_char('\u{FFFD}');
            pending.clear();
        }
        let mut taken = buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *taken = Some(keeper);
        drop(taken);
        drop(pipe);
        let _ = read_done.send(());
        reader_stopped();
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
                break result.map(Some).map_err(|cause| ToolError::Spawn {
                    tool: NAME,
                    command: command.to_owned(),
                    cause: cause.to_string(),
                });
            }
            Err(_slice_over) => {
                if cancel.is_cancelled() {
                    cancelled = true;
                    kill_group(&mut child);
                    break reaped(&mut child, command).await;
                }
                if waited >= limit {
                    timed_out = true;
                    kill_group(&mut child);
                    break reaped(&mut child, command).await;
                }
            }
        }
    };
    let status = match status {
        Ok(status) => status,
        // The wait itself failed: whether the child was reaped by now
        // is not known, so the guard is disarmed before the error goes
        // out, and no group is signalled on the way back.
        Err(error) => {
            guard.pid = None;
            return Err(error);
        }
    };
    // The child is reaped: a later drop of the guard must not signal a
    // group whose number another process may hold by then. When the
    // kill has not taken effect within the wait, the leader may still
    // live, so the guard stays armed and the group is signalled once
    // more when the call ends; the child's own kill-on-drop sends the
    // leader another SIGKILL with it.
    if status.is_some() {
        guard.pid = None;
    }

    // Take the output: normally the reader saw the pipe end when the
    // command did. When a child of the command still holds the pipe,
    // the stop flag ends the reading and what was kept is the answer.
    if read_finished
        .recv_timeout(std::time::Duration::from_millis(300))
        .is_err()
    {
        stop.store(true, Ordering::Relaxed);
        let _ = read_finished.recv_timeout(std::time::Duration::from_secs(2));
    }
    let (text, truncated) = {
        let mut taken = kept.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        taken
            .take()
            .map_or_else(|| (String::new(), false), OutputKeeper::finish)
    };
    let (last, error) = last_line_and_error(cancelled, timed_out, timeout_secs, status);
    let mut output = text;
    if !output.is_empty() && !output.ends_with('\n') {
        output.push('\n');
    }
    output.push_str(&last);
    output.push('\n');
    let mut answer = Answer::plain(output);
    answer.truncated = truncated;
    answer.error = error;
    Ok(answer)
}

/// Waits a bounded time for the child to end after its group was
/// killed, so no zombie is left behind. SIGKILL normally lands at
/// once, and the group is gone, so the pipe ends and the reading
/// thread finishes. When the kill cannot take effect (a process stuck
/// in an uninterruptible wait, or a leader the kill could not reach),
/// the wait gives up after two seconds and answers `None`: the caller
/// says the command was told to stop and may still be running, and
/// leaves the leader to the child's own kill-on-drop.
async fn reaped(
    child: &mut tokio::process::Child,
    command: &str,
) -> Result<Option<ExitStatus>, ToolError> {
    let deadline = std::time::Duration::from_secs(2);
    let started = std::time::Instant::now();
    let poll = std::time::Duration::from_millis(50);
    loop {
        let slice = poll.min(deadline.saturating_sub(started.elapsed()));
        match tokio::time::timeout(slice, child.wait()).await {
            Ok(result) => {
                return result.map(Some).map_err(|cause| ToolError::Spawn {
                    tool: NAME,
                    command: command.to_owned(),
                    cause: cause.to_string(),
                });
            }
            Err(_slice_over) if started.elapsed() >= deadline => return Ok(None),
            Err(_slice_over) => {}
        }
    }
}

/// The tail of the answer once the wait is over: the last line, and
/// the error that goes with it, if any. It reads no process — the
/// outcome of the wait is all it needs. When the wait gave up with no
/// status, the kill could not land, so the last line is `exit status:
/// unknown` and the error says the command was told to stop and may
/// still be running; with a status, the last line names the code or
/// the signal, and the error says the command was killed.
fn last_line_and_error(
    cancelled: bool,
    timed_out: bool,
    timeout_secs: u32,
    status: Option<ExitStatus>,
) -> (String, Option<String>) {
    let (last, may_run) = match status {
        Some(status) => (
            match status.code() {
                Some(code) => format!("exit status: {code}"),
                // A status without a code is a signal on unix; the
                // signal's number is what the system told.
                None => match status.signal() {
                    Some(signal) => format!("exit status: killed by signal {signal}"),
                    None => "exit status: unknown".to_owned(),
                },
            },
            false,
        ),
        // The kill was sent and the wait gave up: no status to tell.
        None => ("exit status: unknown".to_owned(), true),
    };
    let error = if cancelled {
        Some(if may_run {
            "the run was cancelled and the command was told to stop; it may still be running"
                .to_owned()
        } else {
            "the run was cancelled and the command was killed".to_owned()
        })
    } else if timed_out {
        Some(if may_run {
            format!(
                "the command timed out after {timeout_secs} seconds and was told to stop; \
                 it may still be running"
            )
        } else {
            format!("the command timed out after {timeout_secs} seconds and was killed")
        })
    } else {
        None
    };
    (last, error)
}

/// Kills the child's whole process group: the command and everything
/// it started. A pid that does not fit the signal call names no group
/// here, exactly as the drop of the guard names none.
fn kill_group(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id()
        && let Ok(pid) = i32::try_from(pid)
    {
        // The child leads a process group of its own, so the group's
        // number is the child's pid; a negative pid names the group.
        let group = pid.wrapping_neg();
        // SAFETY: sending SIGKILL to the child's process group ends
        // processes; nothing is written through the signal, and the
        // descriptor table is untouched.
        let _ = unsafe { libc::kill(group, libc::SIGKILL) };
    }
}

/// Ends the child's process group and the output reading when the call
/// goes away without an answer. Tokio kills the leader on drop; a
/// child that outlives its leader does not die with it, so the group
/// is signalled too.
struct GroupOnDrop {
    /// The child's pid while the command runs. `None` once the child
    /// is reaped, so a late drop never signals a reused pid.
    pid: Option<i32>,
    /// Tells the reading thread to stop, so a dropped call leaves no
    /// thread behind on a pipe that is still open.
    stop: Arc<AtomicBool>,
}

impl Drop for GroupOnDrop {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(pid) = self.pid {
            // SAFETY: SIGKILL to the child's own group ends the command
            // and everything it started; nothing is written through the
            // signal.
            let _ = unsafe { libc::kill(pid.wrapping_neg(), libc::SIGKILL) };
        }
    }
}

/// A new descriptor for one end of the pipe, carrying close-on-exec
/// from the moment it is made: from this call to the end of the spawn,
/// another thread of the program that embeds this crate can start a
/// child, and a child that inherited the end would keep the pipe open
/// behind the call's back. POSIX `F_DUPFD_CLOEXEC`; macOS and Linux
/// both have it.
fn dup_cloexec(fd: libc::c_int) -> libc::c_int {
    // SAFETY: F_DUPFD_CLOEXEC on the pipe's own descriptor, owned by no
    // one else yet: it gives a new descriptor with the flag already
    // set, or a negative number and no new descriptor to own.
    unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) }
}

/// Turns the non-blocking flag of a descriptor on or off.
fn set_nonblocking(file: &std::fs::File, on: bool) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: the standard F_GETFL then F_SETFL pair on the file's own
    // descriptor; the flags are read back and only one bit changes.
    let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let wanted = if on {
        flags | libc::O_NONBLOCK
    } else {
        flags & !libc::O_NONBLOCK
    };
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFL, wanted) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// How many reader threads of shell calls are alive now. Built only
/// for tests: the claim that a call leaves no reader behind needs a
/// count every platform answers the same way, and `ps -M` is a BSD
/// option a Linux `ps` rejects — its output would be empty, the count
/// zero, and the claim would pass unchecked.
#[cfg(test)]
static LIVE_READERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How many reader threads of shell calls are alive now. Built only
/// for tests.
#[cfg(test)]
fn live_readers() -> usize {
    LIVE_READERS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Counts one reader thread in, when the tests are built.
#[cfg(test)]
fn reader_started() {
    LIVE_READERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Counts one reader thread out, when the tests are built.
#[cfg(test)]
fn reader_stopped() {
    LIVE_READERS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
}

/// No count is kept when the tests are not built.
#[cfg(not(test))]
fn reader_started() {}

/// No count is kept when the tests are not built.
#[cfg(not(test))]
fn reader_stopped() {}

/// How many bytes the tail keeps at most: ten thousand characters
/// never take more than this, and the three slack bytes keep the last
/// whole character of the window when the front is trimmed.
const TAIL_BYTE_CAP: usize = OUTPUT_TAIL_CHARS.saturating_mul(4).saturating_add(3);

/// The output of one command: the first ten thousand characters, the
/// last ten thousand, and the count of everything. What is over the
/// caps is read and dropped, never held.
struct OutputKeeper {
    /// The first characters, as they came.
    head: String,
    /// How many characters the head holds.
    head_chars: usize,
    /// The last characters, as bytes, always cut on character
    /// boundaries.
    tail: String,
    /// Characters seen, over the caps included.
    total: usize,
}

impl OutputKeeper {
    fn new() -> Self {
        Self {
            head: String::new(),
            head_chars: 0,
            tail: String::new(),
            total: 0,
        }
    }

    /// Takes one run of text. Plain one-byte-character runs move in
    /// bulk; anything else goes character by character.
    fn push_str(&mut self, text: &str) {
        if text.is_ascii() {
            self.total = self.total.saturating_add(text.len());
            if self.head_chars < OUTPUT_HEAD_CHARS {
                let room = OUTPUT_HEAD_CHARS.saturating_sub(self.head_chars);
                let (fits, rest) = text.split_at(room.min(text.len()));
                self.head.push_str(fits);
                self.head_chars = self.head_chars.saturating_add(fits.len());
                self.push_tail(rest);
            } else {
                self.push_tail(text);
            }
        } else {
            for character in text.chars() {
                self.push_char(character);
            }
        }
    }

    /// Takes one character.
    fn push_char(&mut self, character: char) {
        self.total = self.total.saturating_add(1);
        if self.head_chars < OUTPUT_HEAD_CHARS {
            self.head.push(character);
            self.head_chars = self.head_chars.saturating_add(1);
        } else {
            let mut encoded = [0u8; 4];
            self.push_tail(character.encode_utf8(&mut encoded));
        }
    }

    /// Appends to the tail and trims its front, so it holds the last
    /// characters and nothing more.
    fn push_tail(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.tail.push_str(text);
        let over = self.tail.len().saturating_sub(TAIL_BYTE_CAP);
        if over > 0 {
            let mut drop = over;
            while drop < self.tail.len() && !self.tail.is_char_boundary(drop) {
                drop = drop.saturating_add(1);
            }
            self.tail.drain(..drop);
        }
    }

    /// The answer's text: everything under the caps, or the head, the
    /// notice, and the tail when the caps cut. The flag says whether
    /// they cut.
    fn finish(self) -> (String, bool) {
        if self.total <= OUTPUT_CAP_CHARS {
            let mut body = self.head;
            body.push_str(&self.tail);
            (body, false)
        } else {
            let cut = self.total.saturating_sub(OUTPUT_CAP_CHARS);
            let skip = self.tail.chars().count().saturating_sub(OUTPUT_TAIL_CHARS);
            let tail: String = self.tail.chars().skip(skip).collect();
            (
                format!("{}\n[..., {cut} characters cut, ...]\n{tail}", self.head),
                true,
            )
        }
    }
}

/// Feeds raw bytes to the keeper the way a whole-buffer lossy decode
/// would: valid runs go as they are, every invalid run becomes one
/// replacement character, and a character cut by the end of the stream
/// is carried in `pending` until more bytes come.
fn push_bytes(keeper: &mut OutputKeeper, pending: &mut Vec<u8>, chunk: &[u8]) {
    if pending.is_empty()
        && let Ok(text) = std::str::from_utf8(chunk)
    {
        keeper.push_str(text);
        return;
    }
    pending.extend_from_slice(chunk);
    loop {
        match std::str::from_utf8(pending.as_slice()) {
            Ok(text) => {
                keeper.push_str(text);
                pending.clear();
                break;
            }
            Err(error) => {
                let valid = error.valid_up_to();
                if valid > 0 {
                    if let Some(head) = pending.get(..valid)
                        && let Ok(text) = std::str::from_utf8(head)
                    {
                        keeper.push_str(text);
                    }
                    pending.drain(..valid);
                }
                match error.error_len() {
                    Some(count) => {
                        keeper.push_char('\u{FFFD}');
                        pending.drain(..count);
                    }
                    // The bytes end inside a character: more decide.
                    None => break,
                }
            }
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
                Duration::from_secs(10),
                super::run(
                    &as_map(serde_json::json!({ "command": "/bin/cat; echo read-done" })),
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
        assert!(
            answer.output.ends_with("read-done\nexit status: 0\n"),
            "the command read standard input to its end: {}",
            answer.output
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the read ended at once, whatever the harness holds: {:?}",
            started.elapsed()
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

    /// A command that leaves a child behind holding the pipe is
    /// answered quickly, and the call leaves no reader thread behind
    /// once it has answered: the crate's own count of live readers is
    /// what it was. The count is an atomic in the crate, so the claim
    /// is checked the same way on every platform (`ps -M` is BSD-only;
    /// a Linux `ps` would come back empty and the claim would pass
    /// unchecked). The guard that ends the sleep is built before any
    /// assert, so a failing assert cannot leak the sleep.
    #[test]
    fn a_call_answers_even_when_a_child_holds_the_pipe() {
        let dir = TestDir::new();
        // The sleep's seconds carry this test process's id, so whatever
        // happens the sleep is this test's and can be found again.
        let marker = format!("3000.{}", std::process::id());
        let readers_before = live_readers();
        let started = std::time::Instant::now();
        let outcome = run(
            dir.path(),
            serde_json::json!({ "command": format!("/bin/sleep {marker} & echo $!") }),
        );
        // The guard is built before any assert: a failing assert
        // unwinds through the guard, and the sleep ends with the test.
        let from_output = outcome
            .as_ref()
            .ok()
            .and_then(|answer| answer.output.lines().next())
            .and_then(|line| line.trim().parse::<i32>().ok());
        let ends_the_sleep = EndByMarker::new(from_output, marker.clone());
        let answer = outcome.expect("the command runs");
        assert!(
            started.elapsed() < Duration::from_millis(1800),
            "the call answers on its own, not after the two-second wait: {:?}",
            started.elapsed()
        );
        // The background sleep is the test's: its pid is the first
        // line, and the guard ends it by that pid.
        let pid_line = answer.output.lines().next().unwrap_or_default();
        let sleep_pid: i32 = pid_line
            .trim()
            .parse()
            .expect("the background sleep's pid is in the output");
        let _ = sleep_pid;
        // The reader stopped when the call was answered: within a few
        // seconds the count of live readers is what it was.
        let mut no_thread_left = false;
        for _ in 0..30 {
            if live_readers() <= readers_before {
                no_thread_left = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        drop(ends_the_sleep);
        assert!(no_thread_left, "the reader thread stopped on its own");
    }

    /// Ends the test's background sleep whenever the test ends, a
    /// failing assert included: the pid the answer named if it was
    /// read, and a sweep by the marker for a sleep the answer never
    /// named.
    struct EndByMarker {
        pid: Option<i32>,
        marker: String,
    }

    impl EndByMarker {
        fn new(pid: Option<i32>, marker: String) -> Self {
            Self { pid, marker }
        }
    }

    impl Drop for EndByMarker {
        fn drop(&mut self) {
            if let Some(pid) = self.pid {
                // SAFETY: ends this test's own background sleep by its
                // pid; SIGKILL writes nothing.
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
            // A sleep the answer never named is still this test's: the
            // marker carries this test process's id.
            if let Some(pid) = pid_with_argument(&self.marker) {
                // SAFETY: ends this test's own leftover sleep by the
                // pid the system named; SIGKILL writes nothing.
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        }
    }

    /// The descriptors of this process that are open and lack
    /// close-on-exec, from 3 up to 1023. Descriptors 0 to 2 are the
    /// harness's own stdio, handed over at the exec of the test
    /// binary; everything the standard library opens carries the flag.
    fn open_fds_without_cloexec() -> Vec<i32> {
        let mut found = Vec::new();
        for fd in 3..1024 {
            // SAFETY: F_GETFD reads the flags of one descriptor number
            // in bounds; it changes nothing.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            if flags >= 0 && (flags & libc::FD_CLOEXEC) == 0 {
                found.push(fd);
            }
        }
        found
    }

    /// While a shell call runs, no descriptor the call made stays open
    /// without close-on-exec: another thread of the program that
    /// embeds this crate can start a child in that window, and a
    /// stranger holding the pipe's write end would keep the call
    /// waiting for an end that never comes.
    #[test]
    fn a_running_call_leaves_no_descriptor_without_close_on_exec() {
        let dir = TestDir::new();
        let before = open_fds_without_cloexec();
        let (sender, receiver) = std::sync::mpsc::channel();
        let cwd = dir.path().to_path_buf();
        std::thread::spawn(move || {
            let answer = run(&cwd, serde_json::json!({ "command": "/bin/sleep 1" }));
            let _ = sender.send(answer);
        });
        // The call runs for about a second; the check runs beside it
        // and ends when the call has answered. A descriptor another
        // test thread is building right now can sit without the flag
        // for a moment (a runtime's queue is made first and marked
        // just after); a leaked pipe lasts the whole call. Only an
        // offender seen at two samples in a row is named.
        let mut repeat: Vec<i32> = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            let offenders = open_fds_without_cloexec();
            let leaked: Vec<i32> = offenders
                .iter()
                .filter(|fd| !before.contains(fd) && repeat.contains(fd))
                .copied()
                .collect();
            assert!(
                leaked.is_empty(),
                "descriptor(s) {leaked:?} stayed open without close-on-exec \
                 while a shell call runs"
            );
            repeat = offenders
                .into_iter()
                .filter(|fd| !before.contains(fd))
                .collect();
            if receiver.try_recv().is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the call did not answer within five seconds");
    }

    /// The second write end of the pipe carries close-on-exec from the
    /// moment it is made: a `dup` gives a new descriptor without the
    /// flag, and a child started by another thread in the window
    /// between the dup and the end of the spawn would inherit the pipe
    /// and keep it open behind the call's back.
    #[test]
    fn the_second_write_end_carries_close_on_exec_from_birth() {
        let mut fds: [libc::c_int; 2] = [0; 2];
        // SAFETY: makes a pipe for the test; both ends are closed below.
        assert_eq!(
            unsafe { libc::pipe(fds.as_mut_ptr()) },
            0,
            "the pipe is made"
        );
        let marked = super::dup_cloexec(fds[1]);
        assert!(marked >= 0, "the new descriptor is given");
        // SAFETY: F_GETFD reads the flags of one descriptor number the
        // test owns; it changes nothing.
        let flags = unsafe { libc::fcntl(marked, libc::F_GETFD) };
        assert!(
            flags >= 0 && (flags & libc::FD_CLOEXEC) != 0,
            "the new descriptor carries close-on-exec: flags {flags}"
        );
        // SAFETY: closing the test's own pipe ends; nothing dangling is
        // left.
        unsafe {
            libc::close(marked);
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
    }

    /// The tail of the answer when the wait gave up with no status:
    /// the kill could not land, so the last line is `exit status:
    /// unknown`, and the error is the one the page names, for a cancel
    /// and for the time limit both.
    #[test]
    fn no_status_says_the_kill_could_not_land_for_a_cancel() {
        let (last, error) = super::last_line_and_error(true, false, 30, None);
        assert_eq!(last, "exit status: unknown");
        assert_eq!(
            error.as_deref(),
            Some(
                "the run was cancelled and the command was told to stop; \
                 it may still be running"
            )
        );
    }

    #[test]
    fn no_status_says_the_kill_could_not_land_for_the_time_limit() {
        let (last, error) = super::last_line_and_error(false, true, 30, None);
        assert_eq!(last, "exit status: unknown");
        assert_eq!(
            error.as_deref(),
            Some(
                "the command timed out after 30 seconds and was told to stop; \
                 it may still be running"
            )
        );
    }

    /// A plain exit names its code, and no error goes with it.
    #[test]
    fn a_plain_exit_says_exit_status_0_and_no_error() {
        // SAFETY: a raw wait status of 0 means an exit with code 0; no
        // process is behind it.
        let status = ExitStatus::from_raw(0);
        let (last, error) = super::last_line_and_error(false, false, 30, Some(status));
        assert_eq!(last, "exit status: 0");
        assert_eq!(error, None);
    }

    /// A status with no code is a signal on unix, and the error says
    /// the command was killed, not told to stop.
    #[test]
    fn a_signal_says_killed_by_signal_and_the_error_says_killed() {
        // SAFETY: a raw wait status of 9 means the child died by
        // signal 9; no process is behind it.
        let status = ExitStatus::from_raw(9);
        let (last, error) = super::last_line_and_error(false, true, 30, Some(status));
        assert_eq!(last, "exit status: killed by signal 9");
        assert_eq!(
            error.as_deref(),
            Some("the command timed out after 30 seconds and was killed")
        );
    }

    /// A cancelled run whose command was reaped says the command was
    /// killed, and the status line still names the code.
    #[test]
    fn a_cancelled_command_that_was_reaped_says_it_was_killed() {
        // SAFETY: a raw wait status of 0 means an exit with code 0; no
        // process is behind it.
        let status = ExitStatus::from_raw(0);
        let (last, error) = super::last_line_and_error(true, false, 30, Some(status));
        assert_eq!(last, "exit status: 0");
        assert_eq!(
            error.as_deref(),
            Some("the run was cancelled and the command was killed")
        );
    }

    /// After the kill is sent, the wait for the leader has an end:
    /// with a child that does not answer the kill (here, one that was
    /// never sent one), the wait gives up after two seconds and says
    /// so with no exit status, instead of holding the call past its
    /// own time limit.
    #[test]
    fn the_wait_after_a_kill_gives_up_after_two_seconds() {
        let waited = block_on(async {
            let mut child = tokio::process::Command::new("/bin/sleep")
                .arg("60")
                .spawn()
                .expect("the child starts");
            let started = std::time::Instant::now();
            let outcome = super::reaped(&mut child, "/bin/sleep 60").await;
            (outcome, started.elapsed(), child.id())
        });
        // The child is this test's: whatever the outcome, it ends by
        // the pid the system gave, a failing assert included.
        let _ends_the_child = waited
            .2
            .map(|pid| EndByPid(i32::try_from(pid).unwrap_or(i32::MAX)));
        let (outcome, elapsed, _) = waited;
        let status = outcome.expect("the wait answers");
        assert!(
            status.is_none(),
            "no exit status comes back for a child that did not end"
        );
        assert!(
            elapsed >= Duration::from_millis(1900),
            "the wait gave its two seconds: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(6000),
            "the wait ends soon after the two seconds: {elapsed:?}"
        );
    }

    /// Ends the process by the pid it was given, when it drops.
    struct EndByPid(i32);

    impl Drop for EndByPid {
        fn drop(&mut self) {
            // SAFETY: ends this test's own child by its pid; SIGKILL
            // writes nothing.
            unsafe {
                libc::kill(self.0, libc::SIGKILL);
            }
        }
    }

    /// The command runs under `/bin/sh` and no other shell: `$0` is
    /// exactly the path the tool hands to the system, so a change of
    /// that path shows in the answer. What sits at the path is the
    /// system's business - on a Mac `/bin/sh` is itself bash in its
    /// POSIX mode - so this holds the invocation, which is what the
    /// spec's never-rule names.
    #[test]
    fn the_command_runs_under_bin_sh_and_no_other_shell() {
        let dir = TestDir::new();
        let answer = run(dir.path(), serde_json::json!({ "command": "echo \"$0\"" }))
            .expect("the command runs");
        let first = answer.output.lines().next().unwrap_or_default();
        assert_eq!(
            first, "/bin/sh",
            "the shell is /bin/sh, not another: {first}"
        );
        assert!(
            !answer.output.contains("bash"),
            "no other shell is named in the answer: {}",
            answer.output
        );
    }

    /// The keeper holds a hundred megabytes down to its caps: about
    /// one head and one tail, under 64 KiB, whatever came in.
    #[test]
    fn the_keeper_holds_a_hundred_megabytes_under_the_caps() {
        let mut keeper = OutputKeeper::new();
        let chunk = "x".repeat(8192);
        for _ in 0..12_208 {
            keeper.push_str(&chunk);
        }
        assert!(
            keeper.head.len().saturating_add(keeper.tail.len()) < 65_536,
            "the keeper holds under 64 KiB: {} head, {} tail",
            keeper.head.len(),
            keeper.tail.len()
        );
        let (body, truncated) = keeper.finish();
        assert!(truncated, "a hundred megabytes is over the cap");
        assert!(
            body.len() < 65_536,
            "the answer holds under 64 KiB: {} bytes",
            body.len()
        );
        assert!(body.starts_with('x'), "the head is from the start");
        assert!(body.contains("characters cut"), "the notice names the cut");
    }

    /// The canary the parent test plants in the child's environment.
    /// Its name is fixed, and the child's environment is built by the
    /// test: an empty one and this canary, nothing of this machine's.
    const CANARY_NAME: &str = "OMATIK_CANARY_HARNESS";

    /// The command gets exactly the environment the host hands the
    /// tool. That `env_clear()` is what keeps anything else out is held
    /// in a child test process the parent starts with an empty
    /// environment and the canary alone, running the helper through
    /// `--ignored`, so a plain run of the suite reads nothing of any
    /// environment: everything the child sees was built by the test, so
    /// no path of this test, green or red, prints a variable of this
    /// machine, and a machine whose environment is not UTF-8 does not
    /// matter. The parent also checks libtest's own line that says one
    /// test passed, so a child that runs zero tests cannot pass.
    #[test]
    fn a_command_gets_only_the_handed_environment() {
        let exe = std::env::current_exe().expect("the test binary is known");
        let ran = std::process::Command::new(exe)
            .arg("--exact")
            .arg("shell::tests::helper_a_command_does_not_see_the_harness_canary")
            .arg("--ignored")
            .env_clear()
            .env(CANARY_NAME, "marker")
            .output()
            .expect("the child test process runs");
        let child_output = format!(
            "{}{}",
            String::from_utf8_lossy(&ran.stdout),
            String::from_utf8_lossy(&ran.stderr)
        );
        assert!(
            ran.status.success(),
            "the helper failed loudly: {child_output}"
        );
        assert!(
            child_output.contains("1 passed; 0 failed"),
            "the child did not run the helper; libtest's line must say one test passed: {child_output}"
        );
    }

    /// The helper half of `a_command_gets_only_the_handed_environment`.
    /// It is ignored, so a plain run of the suite runs nothing of it:
    /// it runs only as the child its parent starts with `--ignored`.
    /// It tells it is the child by a plain `/usr/bin/env` of its own,
    /// which inherits this process's environment: the canary in its
    /// output means this process is the child, whose environment the
    /// parent built. Asked for alone, the listing holds no canary,
    /// nothing is printed, and the helper returns at once. No variable
    /// of the environment is read through the library's functions, and
    /// no environment but the one the test built is ever printed.
    #[test]
    #[ignore = "runs only as the child of a_command_gets_only_the_handed_environment"]
    fn helper_a_command_does_not_see_the_harness_canary() {
        let own = std::process::Command::new("/usr/bin/env")
            .output()
            .expect("env lists the environment");
        let own_text = String::from_utf8_lossy(&own.stdout);
        let carried: Vec<&str> = own_text
            .lines()
            .filter(|line| line.starts_with(CANARY_NAME))
            .collect();
        if carried.is_empty() {
            return;
        }
        assert_eq!(
            carried.len(),
            1,
            "the child carries exactly one canary line: {carried:?}"
        );
        let canary_line = carried.first().copied().unwrap_or_default();
        let dir = TestDir::new();
        let builtin = crate::Builtin::new(dir.path())
            .with_environment(vec![("OMATIK_HAND_TEST".to_owned(), "seen".to_owned())]);
        let call = CallRequest {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            arguments: as_map(serde_json::json!({ "command": "/usr/bin/env" })),
        };
        let outcome = block_on(builtin.run(&call, Cancel::new()));
        assert_eq!(outcome.error, None);
        // Both halves: the canary is in this helper's own environment
        // (the plain env above showed it), and it is not in the
        // command's.
        assert!(
            outcome.output.contains("OMATIK_HAND_TEST=seen"),
            "the handed variable arrives: {}",
            outcome.output
        );
        // No command output in the message: even if the parent's
        // `env_clear()` were dropped one day, a red run would print the
        // sentence alone and nothing of any environment.
        assert!(
            !outcome.output.contains(canary_line),
            "the harness canary came through into the command's environment"
        );
    }

    /// The caps are pinned with exact numbers: an output of exactly
    /// 25,000 characters gives the first 10,000, a notice naming 5,000
    /// left out, and the last 10,000, then the status.
    #[test]
    fn the_output_caps_take_exactly_ten_thousand_characters() {
        let dir = TestDir::new();
        dir.write("exact.txt", &"x".repeat(25_000));
        let answer = run(
            dir.path(),
            serde_json::json!({ "command": "/bin/cat exact.txt" }),
        )
        .expect("the command runs");
        let expected = format!(
            "{}\n[..., 5000 characters cut, ...]\n{}\nexit status: 0\n",
            "x".repeat(10_000),
            "x".repeat(10_000)
        );
        assert_eq!(answer.output, expected);
        assert!(answer.truncated);
    }

    /// The caps count characters, not bytes: output of two-byte
    /// characters under the character cap is not cut even when its byte
    /// count is over, and output over the character cap is cut by
    /// characters.
    #[test]
    fn the_output_caps_count_characters_not_bytes() {
        let dir = TestDir::new();
        // 12,000 characters of two bytes each: 24,000 bytes.
        dir.write("wide.txt", &"é".repeat(12_000));
        let answer = run(
            dir.path(),
            serde_json::json!({ "command": "/bin/cat wide.txt" }),
        )
        .expect("the command runs");
        assert!(!answer.truncated, "12,000 characters are under the cap");
        assert_eq!(
            answer.output,
            format!("{}\nexit status: 0\n", "é".repeat(12_000))
        );
        // 30,000 characters: cut by characters, 10,000 left out.
        dir.write("wide.txt", &"é".repeat(30_000));
        let answer = run(
            dir.path(),
            serde_json::json!({ "command": "/bin/cat wide.txt" }),
        )
        .expect("the command runs");
        let expected = format!(
            "{}\n[..., 10000 characters cut, ...]\n{}\nexit status: 0\n",
            "é".repeat(10_000),
            "é".repeat(10_000)
        );
        assert_eq!(answer.output, expected);
        assert!(answer.truncated);
    }

    /// A command whose output has no trailing newline still gets one
    /// before the status line.
    #[test]
    fn output_without_a_trailing_newline_still_gets_one_before_the_status() {
        let dir = TestDir::new();
        dir.write("bare.txt", "no trailing newline");
        let answer = run(
            dir.path(),
            serde_json::json!({ "command": "/bin/cat bare.txt" }),
        )
        .expect("the command runs");
        assert_eq!(answer.output, "no trailing newline\nexit status: 0\n");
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
