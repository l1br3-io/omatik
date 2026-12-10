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
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use omatik_core::adapter::{Cancel, Moment};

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
/// error, and the action goes on. The cancel flag ends a hook that is
/// running, the same as the time limit does, and a hook ended by
/// either one is an error, never a block.
pub(crate) async fn run_one(
    hook: &Hook,
    cwd: &Path,
    environment: &[(String, String)],
    input: &[u8],
    cancel: &Cancel,
) -> RanHook {
    let started = std::time::Instant::now();
    let mut shell = tokio::process::Command::new("/bin/sh");
    shell.arg("-c").arg(&hook.command).current_dir(cwd);
    // What a hook sees is handed in, never omatik's whole environment:
    // exactly the filtered list the host built, nothing inherited.
    shell.env_clear().envs(environment.iter().cloned());
    shell.stdin(Stdio::piped());
    // The standard output of a hook has no say at any exit code, so
    // nothing reads it: it goes nowhere, and a hook that pours a
    // firehose into it never fills a pipe.
    shell.stdout(Stdio::null());
    shell.stderr(Stdio::piped());
    // The hook leads a process group of its own, so its time limit can
    // end it and everything it started together. A wait that goes away
    // takes its child with it.
    shell.process_group(0);
    shell.kill_on_drop(true);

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
    let mut guard = GroupOnDrop {
        pid: child.id().and_then(|pid| i32::try_from(pid).ok()),
    };
    // The standard error is kept outside the wait, so what a hook said
    // before it was killed is still there to spell the reason.
    let kept: Arc<Mutex<Option<OutputKeeper>>> = Arc::new(Mutex::new(None));

    // Each hook runs inside its limit, around the JSON on its standard
    // input, the read of its standard error, and the wait for its
    // exit: whatever of the hook is still running when the limit lands
    // is killed with everything it started. One thing is beyond the
    // kill, and the page says so: a child that leaves the process
    // group on purpose - it calls setsid, or setpgid to join another
    // group - is not reached by it.
    let limit = std::time::Duration::from_secs(hook.timeout_s);
    let body = async {
        // One join for everything: the JSON goes out on standard input
        // while the standard error is read and the wait goes on, so a
        // hook that writes a pipeful before it reads is never waited
        // for by the write, and the write is never waited for by a
        // full pipe. A hook that never reads gets the write's own
        // error, and nothing of it is ours to keep.
        // The input pipe is taken out first, so the write owns it and
        // borrows nothing of the child while the wait goes on.
        let child_stdin = child.stdin.take();
        let give_input = async move {
            if let Some(mut stdin) = child_stdin {
                let _ = stdin.write_all(input).await;
            }
        };
        let kept_for_reader = Arc::clone(&kept);
        let read_error = read_bounded(child.stderr.take(), kept_for_reader);
        tokio::join!(give_input, read_error, child.wait())
    };
    // The flag has no signal of its own, so this loop wakes to look at
    // it: it is the one loop here, and 50 ms is far inside any wait a
    // person would notice.
    let watch = async {
        while !cancel.is_cancelled() {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    };
    // What landed first: the hook's own end, the run's cancel, or its
    // time limit. The two that kill decide after the select, so the
    // losing futures are gone before the group is signalled.
    enum Landed {
        Ended(Result<std::process::ExitStatus, std::io::Error>),
        Cancelled,
        Limit,
    }
    let landed = tokio::select! {
        outcome = body => {
            let (_, _, status) = outcome;
            Landed::Ended(status)
        }
        _ = watch => Landed::Cancelled,
        _ = tokio::time::sleep(limit) => Landed::Limit,
    };
    let (blocked, reason) = match landed {
        Landed::Ended(status) => {
            // The hook ended inside its limit, and is reaped: a later
            // drop of the guard must not signal a group whose number
            // another process may hold by then.
            guard.pid = None;
            let said = take_kept(&kept);
            what_the_exit_code_means(&said, &status)
        }
        Landed::Cancelled => {
            let said = take_kept(&kept);
            ended_by_the_group_kill(&mut child, &mut guard, &said, Stop::Cancel, hook.timeout_s)
                .await
        }
        Landed::Limit => {
            let said = take_kept(&kept);
            ended_by_the_group_kill(&mut child, &mut guard, &said, Stop::Limit, hook.timeout_s)
                .await
        }
    };
    RanHook {
        reason,
        blocked,
        duration_ms: elapsed_ms(&started),
    }
}

/// What the exit code means, as the spec's table says: 0 goes on, 2
/// blocks with the standard error as the reason, and any other end -
/// another code, a wait that failed - is an error, and the action goes
/// on.
fn what_the_exit_code_means(
    stderr: &str,
    status: &Result<std::process::ExitStatus, std::io::Error>,
) -> (bool, Option<String>) {
    match status {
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
    }
}

/// Runs the hooks of one moment, one after another, in the order of
/// the file. At `before_tool` the first block ends the matter: the
/// hooks after it are not run. At a moment that cannot stop anything,
/// every hook of the moment runs. No hook is started under a set
/// cancel flag, and a run that is cancelled while a hook runs ends the
/// moment there.
pub(crate) async fn run_moment(
    moment: Moment,
    hooks: &[Hook],
    cwd: &Path,
    environment: &[(String, String)],
    input: &[u8],
    cancel: &Cancel,
) -> Vec<RanHook> {
    let mut ran = Vec::with_capacity(hooks.len());
    for hook in hooks {
        // No hook is started under a set flag.
        if cancel.is_cancelled() {
            break;
        }
        let outcome = run_one(hook, cwd, environment, input, cancel).await;
        let ends_the_matter = outcome.blocked && moment == Moment::BeforeTool;
        ran.push(outcome);
        // A cancelled run ends the moment: no hook after it runs.
        if ends_the_matter || cancel.is_cancelled() {
            break;
        }
    }
    ran
}

/// Reads a hook's standard error into the keeper, chunk by chunk, so
/// only the head and the tail of it are ever held, whatever the hook
/// wrote. A pipe that was not there reads as nothing; a read error
/// leaves what came before it, and is not ours to keep.
async fn read_bounded<R: tokio::io::AsyncRead + Unpin>(
    pipe: Option<R>,
    kept: Arc<Mutex<Option<OutputKeeper>>>,
) {
    let Some(mut pipe) = pipe else {
        return;
    };
    let mut chunk = [0u8; 8 * 1024];
    let mut pending: Vec<u8> = Vec::new();
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) => break,
            Ok(read) => {
                let mut slot = kept.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                push_bytes(
                    slot.get_or_insert_with(OutputKeeper::new),
                    &mut pending,
                    chunk.get(..read).unwrap_or_default(),
                );
            }
            Err(_) => break,
        }
    }
    if !pending.is_empty() {
        // The stream ended inside a character: the whole-buffer decode
        // would say the same, one replacement.
        let mut slot = kept.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        slot.get_or_insert_with(OutputKeeper::new)
            .push_char('\u{FFFD}');
    }
}

/// The text the keeper kept: the head, the note of the cut and the
/// tail, or nothing when nothing came.
fn take_kept(kept: &Mutex<Option<OutputKeeper>>) -> String {
    let mut slot = kept.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    slot.take()
        .map_or_else(|| (String::new(), false), OutputKeeper::finish)
        .0
}

/// How many characters of a hook's standard error are kept from the
/// start.
const OUTPUT_HEAD_CHARS: usize = 10_000;

/// How many characters of a hook's standard error are kept from the
/// end.
const OUTPUT_TAIL_CHARS: usize = 10_000;

/// How many characters of the standard error are over the caps.
const OUTPUT_CAP_CHARS: usize = OUTPUT_HEAD_CHARS + OUTPUT_TAIL_CHARS;

/// How many bytes the tail keeps at most: ten thousand characters
/// never take more than this, and the three slack bytes keep the last
/// whole character of the window when the front is trimmed.
const TAIL_BYTE_CAP: usize = OUTPUT_TAIL_CHARS.saturating_mul(4).saturating_add(3);

/// The standard error of one hook: the first ten thousand characters,
/// the last ten thousand, and the count of everything. What is over
/// the caps is read and dropped, never held.
///
/// A second copy of `OutputKeeper` and its feed in
/// `crates/omatik-tools/src/shell.rs` (there `OUTPUT_HEAD_CHARS`,
/// `OUTPUT_TAIL_CHARS`, `OutputKeeper`, `push_bytes`, and the note of
/// the cut of the same shape): this crate may depend on no other
/// adapter (SPEC-hooks.md, "What a hook is given"), so the keeper is
/// repeated here, for the standard error alone.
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

    /// The text: everything under the caps, or the head, the note, and
    /// the tail when the caps cut. The flag says whether they cut.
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

/// Kills the hook's whole process group: the hook and everything it
/// started, through the number taken when the hook started - the
/// shell's own pid may be gone already, and the group it led is named
/// by its number all the same. A second copy of the kill in
/// `crates/omatik-tools/src/shell.rs` (`kill_group` and `GroupOnDrop`
/// there): this crate may depend on no other adapter (SPEC-hooks.md,
/// "What a hook is given"), so the pattern is repeated here, without
/// that crate's reader thread and joined output, which this crate has
/// none of.
fn kill_group(pid: Option<i32>) {
    if let Some(pid) = pid {
        // The hook leads a process group of its own, so the group's
        // number is the pid; a negative pid names the group.
        let group = pid.wrapping_neg();
        // SAFETY: sending SIGKILL to the hook's process group ends
        // processes; nothing is written through the signal, and the
        // descriptor table is untouched.
        let _ = unsafe { libc::kill(group, libc::SIGKILL) };
    }
}

/// How long a hook may run, spelled for one line: `1 second`, and
/// `N seconds` for any other count.
fn seconds_text(timeout_s: u64) -> String {
    if timeout_s == 1 {
        String::from("1 second")
    } else {
        format!("{timeout_s} seconds")
    }
}

/// What ended a hook that did not end by itself.
enum Stop {
    /// Its own time limit.
    Limit,
    /// The run's cancel flag.
    Cancel,
}

/// What came of a hook that its time limit or its run's cancel ended:
/// the group is killed through the number taken when the hook started,
/// whatever became of its shell, and the shell's own end decides the
/// rest. A shell that is still running takes the kill, and the text
/// says it was killed; a shell that had ended already leaves its exit
/// code in charge, and the text says what was killed. What came of it
/// is an error, never a block - except the shell that said stop
/// before it ended, whose own text is the reason.
async fn ended_by_the_group_kill(
    child: &mut tokio::process::Child,
    guard: &mut GroupOnDrop,
    said: &str,
    stop: Stop,
    timeout_s: u64,
) -> (bool, Option<String>) {
    kill_group(guard.pid);
    let status = reaped_after_kill(child).await;
    if status.is_some() {
        // The shell's end is known: a late drop of the guard must not
        // signal a group whose number another process may hold.
        guard.pid = None;
    }
    match &status {
        // The kill cannot be confirmed: the hook was told to stop, and
        // may still be running. An error, never a block.
        None => match stop {
            Stop::Cancel => (
                false,
                Some(String::from(
                    "the run was cancelled and the hook was told to stop; \
                     it may still be running",
                )),
            ),
            Stop::Limit => (
                false,
                Some(format!(
                    "the hook timed out after {} and was told to stop; it may still be running",
                    seconds_text(timeout_s)
                )),
            ),
        },
        Some(Err(cause)) => (
            false,
            Some(format!("the hook could not be waited for: {cause}")),
        ),
        Some(Ok(status)) => what_the_shell_said(status, said, stop, timeout_s),
    }
}

/// What the shell's own end means once its group was killed at the
/// limit or by the cancel: the code it ended with decides, and the
/// sentence says what was killed - exit 0 included, where the action
/// still goes on.
fn what_the_shell_said(
    status: &std::process::ExitStatus,
    said: &str,
    stop: Stop,
    timeout_s: u64,
) -> (bool, Option<String>) {
    // A status without a code is the signal of the kill itself: the
    // shell was still running when the limit or the cancel landed.
    let Some(code) = status.code() else {
        return match stop {
            Stop::Cancel => (
                false,
                Some(String::from(
                    "the run was cancelled and the hook was killed",
                )),
            ),
            Stop::Limit => (
                false,
                Some(format!(
                    "the hook timed out after {} and was killed",
                    seconds_text(timeout_s)
                )),
            ),
        };
    };
    // The shell had ended on its own: one sentence, whatever the code.
    let sentence = match stop {
        Stop::Limit => "the hook reached its time limit and what it started was killed",
        Stop::Cancel => "the run was cancelled and what the hook started was killed",
    };
    match code {
        // The action goes on; the event still says what was killed.
        0 => (false, Some(sentence.to_owned())),
        // The hook said stop before its shell ended, and said why: the
        // reason the model gets starts with the hook's own text.
        2 => {
            let said = said.trim();
            let reason = if said.is_empty() {
                sentence.to_owned()
            } else {
                format!("{said}\n{sentence}")
            };
            (true, Some(reason))
        }
        code => {
            let mut reason = format!("the hook exited with status {code}");
            let text = said.trim();
            if !text.is_empty() {
                reason.push_str(": ");
                reason.push_str(text);
            }
            reason.push_str("; ");
            reason.push_str(sentence);
            (false, Some(reason))
        }
    }
}

/// Waits a bounded time for the hook's shell to end after its group
/// was killed, so no zombie is left behind, and hands its end back:
/// one `timeout` of two seconds, no polling. SIGKILL normally lands at
/// once, and a shell that had ended already hands its status back at
/// once; a wait that is dropped on the way loses nothing, for the
/// status comes back on the next wait. When the kill cannot take
/// effect, a process stuck in an uninterruptible wait included, the
/// two seconds pass and the wait hands nothing back: the text then
/// says the hook was told to stop and may still be running, and the
/// shell is left to the child's own kill-on-drop.
async fn reaped_after_kill(
    child: &mut tokio::process::Child,
) -> Option<Result<std::process::ExitStatus, std::io::Error>> {
    let wait = tokio::time::timeout(std::time::Duration::from_secs(2), child.wait());
    wait.await.ok()
}

/// Ends the hook's process group when the wait goes away without an
/// answer: a caller that drops the future takes the hook and
/// everything it started with it. Tokio kills the leader on drop; a
/// child that outlives its leader does not die with it, so the group
/// is signalled too.
struct GroupOnDrop {
    /// The hook's pid while it runs. `None` once the child is reaped,
    /// so a late drop never signals a reused pid.
    pid: Option<i32>,
}

impl Drop for GroupOnDrop {
    fn drop(&mut self) {
        if let Some(pid) = self.pid {
            // SAFETY: SIGKILL to the hook's own group ends the hook and
            // everything it started; nothing is written through the
            // signal.
            let _ = unsafe { libc::kill(pid.wrapping_neg(), libc::SIGKILL) };
        }
    }
}

/// How long since `started`, in milliseconds. A wait longer than a
/// u64 holds is beyond absurd; the answer is the largest number then.
fn elapsed_ms(started: &std::time::Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use omatik_core::adapter::{Cancel, Moment};

    use std::sync::{Arc, Mutex};

    use super::{
        OUTPUT_HEAD_CHARS, OutputKeeper, TAIL_BYTE_CAP, read_bounded, run_moment, run_one,
    };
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
            &Cancel::new(),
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
        let ran = block_on(run_one(&hook, dir.path(), &[], b"{}", &Cancel::new()));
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
        let ran = block_on(run_one(&hook, dir.path(), &[], b"{}", &Cancel::new()));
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
        let ran = block_on(run_one(&hook, dir.path(), &[], b"{}", &Cancel::new()));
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
        let ran = block_on(run_one(&hook, dir.path(), &[], b"{}", &Cancel::new()));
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
        let ran = block_on(run_one(&hook, &file, &[], b"{}", &Cancel::new()));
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
        let ran = block_on(run_one(
            &hook,
            dir.path(),
            &environment,
            b"{}",
            &Cancel::new(),
        ));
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

    /// A hook that starts a long sleep in the background and waits,
    /// with a limit of one second, comes back within a few seconds,
    /// and the sleep is gone: the whole process group was killed. The
    /// test has the sleep's process id from the hook's own file
    /// output.
    #[test]
    fn a_hook_over_its_time_limit_is_killed_with_its_group() {
        let dir = TestDir::new();
        let started = Instant::now();
        let hook = Hook {
            event: Moment::BeforeTool,
            command: String::from("/bin/sleep 3000 & echo $! > asleep.pid; wait"),
            timeout_s: 1,
        };
        let ran = block_on(run_one(&hook, dir.path(), &[], b"{}", &Cancel::new()));
        // The pid is read and the guard is made before the first
        // assert: whatever fails, the sleep ends with the test.
        let pid_line = std::fs::read_to_string(dir.file("asleep.pid")).expect("the pid is written");
        let pid: i32 = pid_line
            .trim()
            .parse()
            .expect("the background sleep's process id is in the output");
        let _ends_the_sleep = EndByPid(pid);
        // The bound pins the kill itself: with the group killed at the
        // limit the hook ends just past its one second, and without
        // the kill the bounded wait for a shell that never ends burns
        // its two seconds before the bound is passed.
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the hook ended with its limit, not after the sleep: {:?}",
            started.elapsed()
        );
        assert!(!ran.blocked, "a timeout is an error and never a block");
        let reason = ran.reason.expect("a timeout is an error");
        assert!(
            reason.contains("timed out after 1 second and was killed"),
            "the reason names the limit: {reason}"
        );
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

    /// Two hooks at one moment run in the order of the file.
    #[test]
    fn two_hooks_at_one_moment_run_in_the_order_of_the_file() {
        let dir = TestDir::new();
        let hooks = vec![
            Hook {
                event: Moment::AfterTool,
                command: String::from("echo first >> order.txt"),
                timeout_s: 30,
            },
            Hook {
                event: Moment::AfterTool,
                command: String::from("echo second >> order.txt"),
                timeout_s: 30,
            },
        ];
        let ran = block_on(run_moment(
            Moment::AfterTool,
            &hooks,
            dir.path(),
            &[],
            b"{}",
            &Cancel::new(),
        ));
        assert_eq!(ran.len(), 2, "both hooks ran");
        let order = std::fs::read_to_string(dir.file("order.txt")).expect("the order is written");
        assert_eq!(order, "first\nsecond\n", "the order of the file");
    }

    /// At `before_tool` the first block ends the matter: the hooks
    /// after it are not run.
    #[test]
    fn a_block_at_before_tool_ends_the_matter() {
        let dir = TestDir::new();
        let hooks = vec![
            Hook {
                event: Moment::BeforeTool,
                command: String::from("echo first >> order.txt; echo no way >&2; exit 2"),
                timeout_s: 30,
            },
            Hook {
                event: Moment::BeforeTool,
                command: String::from("echo second >> order.txt"),
                timeout_s: 30,
            },
        ];
        let ran = block_on(run_moment(
            Moment::BeforeTool,
            &hooks,
            dir.path(),
            &[],
            b"{}",
            &Cancel::new(),
        ));
        assert_eq!(ran.len(), 1, "the hooks after the block are not run");
        let first = ran.first().expect("the one hook that ran");
        assert!(first.blocked, "the first hook blocked");
        let order = std::fs::read_to_string(dir.file("order.txt")).expect("the order is written");
        assert_eq!(order, "first\n", "the second hook never ran: {order:?}");
    }

    /// At a moment that cannot stop anything, every hook of the moment
    /// runs, whatever one of them says.
    #[test]
    fn a_block_at_another_moment_ends_nothing() {
        let dir = TestDir::new();
        let hooks = vec![
            Hook {
                event: Moment::RunStarted,
                command: String::from("echo first >> order.txt; exit 2"),
                timeout_s: 30,
            },
            Hook {
                event: Moment::RunStarted,
                command: String::from("echo second >> order.txt"),
                timeout_s: 30,
            },
        ];
        let ran = block_on(run_moment(
            Moment::RunStarted,
            &hooks,
            dir.path(),
            &[],
            b"{}",
            &Cancel::new(),
        ));
        assert_eq!(ran.len(), 2, "both hooks ran");
        assert!(ran.first().expect("the first hook").blocked);
        let order = std::fs::read_to_string(dir.file("order.txt")).expect("the order is written");
        assert_eq!(order, "first\nsecond\n", "the second hook ran too");
    }

    /// A wait that goes away without an answer - the caller dropped the
    /// future - takes the whole process group with it, not only the
    /// shell that led it: the hook started a sleep and wrote its pid
    /// to a file, and after the drop the sleep is gone. The pid comes
    /// from the hook's own file, never from a search of the process
    /// list: another process whose command holds the same text is no
    /// one's to kill.
    #[test]
    fn a_dropped_wait_kills_the_whole_process_group() {
        let dir = TestDir::new();
        let hook = Hook {
            event: Moment::BeforeTool,
            command: String::from("/bin/sleep 3000 & echo $! > asleep.pid; wait"),
            timeout_s: 30,
        };
        // Drop the wait 300 milliseconds in: the timeout ends (and so
        // drops) the future while the hook still runs.
        let dropped = block_on(async {
            tokio::time::timeout(
                Duration::from_millis(300),
                run_one(&hook, dir.path(), &[], b"{}", &Cancel::new()),
            )
            .await
        });
        assert!(
            dropped.is_err(),
            "the wait is dropped while the sleep still runs"
        );
        let pid_line = std::fs::read_to_string(dir.file("asleep.pid")).expect("the pid is written");
        let pid: i32 = pid_line.trim().parse().expect("the sleep's process id");
        // The guard ends the sleep whenever the test ends, a failing
        // assert included.
        let _ends_the_sleep = EndByPid(pid);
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
        assert!(gone, "the sleep died with the dropped wait");
    }

    /// Ends the process by the pid it was given, when it drops.
    struct EndByPid(i32);

    impl Drop for EndByPid {
        fn drop(&mut self) {
            // SAFETY: ending this test's own leftover sleep by its pid;
            // SIGKILL writes nothing.
            unsafe {
                libc::kill(self.0, libc::SIGKILL);
            }
        }
    }

    /// A hook that writes a pipeful to standard error before it reads
    /// its input still ends inside its limit, and the JSON arrives
    /// whole: the write of the input and the read of the streams go on
    /// together, so neither can wait for the other.
    #[test]
    fn a_pipeful_of_standard_error_before_the_read_does_not_stick_at_the_input() {
        let dir = TestDir::new();
        let started = Instant::now();
        let hook = Hook {
            event: Moment::BeforeTool,
            command: String::from("head -c 200000 /dev/zero >&2; cat > captured.json"),
            timeout_s: 5,
        };
        // An input larger than any pipe: 300 KB of arguments.
        let input = serde_json::json!({
            "event": "before_tool",
            "run": "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b",
            "cwd": dir.path().display().to_string(),
            "tool": "read_file",
            "arguments": { "text": "x".repeat(300_000) },
        });
        let input = input.to_string();
        let ran = block_on(run_one(
            &hook,
            dir.path(),
            &[],
            input.as_bytes(),
            &Cancel::new(),
        ));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the hook ended inside its limit: {:?}",
            started.elapsed()
        );
        assert!(!ran.blocked, "the hook went on: {:?}", ran.reason);
        assert_eq!(ran.reason, None, "no timeout, no error: {:?}", ran.reason);
        let captured =
            std::fs::read_to_string(dir.file("captured.json")).expect("the hook copied its input");
        assert_eq!(captured.len(), input.len(), "the JSON arrived whole");
    }

    /// What is kept of a hook's standard error is bounded: the first
    /// ten thousand characters, a note of how many were left out, and
    /// the last ten thousand, whatever the hook wrote.
    #[test]
    fn the_standard_error_is_kept_within_the_caps() {
        let dir = TestDir::new();
        let hook = Hook {
            event: Moment::BeforeTool,
            command: String::from("head -c 104857600 /dev/zero >&2; echo THE-END >&2; exit 1"),
            timeout_s: 30,
        };
        let ran = block_on(run_one(&hook, dir.path(), &[], b"{}", &Cancel::new()));
        assert!(!ran.blocked, "exit 1 is an error, never a block");
        let reason = ran.reason.expect("exit 1 is an error");
        assert!(
            reason.contains("characters cut"),
            "the note of the cut is in what is kept"
        );
        assert!(reason.contains("THE-END"), "the tail keeps the end");
        assert!(
            reason.chars().count() < 22_000,
            "what is kept is the head, the note and the tail, and nothing more"
        );
    }

    /// The caps take exactly ten thousand characters each: an standard
    /// error of 25,000 characters is kept as the first ten thousand,
    /// the note of the 5,000 left out, and the last ten thousand.
    #[test]
    fn the_caps_take_exactly_ten_thousand_characters_each() {
        let dir = TestDir::new();
        let hook = Hook {
            event: Moment::BeforeTool,
            command: String::from("head -c 25000 /dev/zero >&2; exit 2"),
            timeout_s: 30,
        };
        let ran = block_on(run_one(&hook, dir.path(), &[], b"{}", &Cancel::new()));
        assert!(ran.blocked, "exit 2 is a block");
        let nul = '\0';
        let expected = format!(
            "{}\n[..., 5000 characters cut, ...]\n{}",
            nul.to_string().repeat(10_000),
            nul.to_string().repeat(10_000)
        );
        assert_eq!(
            ran.reason.as_deref(),
            Some(expected.as_str()),
            "the head, the note and the tail, exactly"
        );
    }

    /// A hook that pours a firehose into its standard output still
    /// ends at once: nothing reads the standard output of a hook, so
    /// no pipe of it can fill.
    #[test]
    fn a_firehose_on_standard_output_ends_at_once() {
        let dir = TestDir::new();
        let started = Instant::now();
        let hook = Hook {
            event: Moment::BeforeTool,
            command: String::from("head -c 52428800 /dev/zero; echo done"),
            timeout_s: 30,
        };
        let ran = block_on(run_one(&hook, dir.path(), &[], b"{}", &Cancel::new()));
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the hook ends at once: {:?}",
            started.elapsed()
        );
        assert!(!ran.blocked, "exit 0 goes on");
        assert_eq!(ran.reason, None, "nothing went wrong: {:?}", ran.reason);
    }

    /// The standard output of a hook is no pipe: nothing reads it, and
    /// the hook's own check sees that. The hook says it in fixed words
    /// to a file, and nothing it writes on standard output comes back.
    #[test]
    fn the_standard_output_of_a_hook_is_not_a_pipe() {
        let dir = TestDir::new();
        let hook = Hook {
            event: Moment::BeforeTool,
            command: String::from(
                "if [ -p /dev/stdout ]; then echo PIPE >> outcheck.txt; else echo NOT_A_PIPE >> outcheck.txt; fi",
            ),
            timeout_s: 30,
        };
        let ran = block_on(run_one(&hook, dir.path(), &[], b"{}", &Cancel::new()));
        assert!(!ran.blocked, "exit 0 goes on");
        let said = std::fs::read_to_string(dir.file("outcheck.txt")).expect("the hook reported");
        assert_eq!(
            said, "NOT_A_PIPE\n",
            "the standard output is not a pipe: {said:?}"
        );
    }

    /// The measured case: the hook's shell ends at once, but something
    /// it started still holds its standard error open. At the limit
    /// the group is killed through the number taken when the hook
    /// started, whatever became of the shell, and the sleep is gone.
    /// The shell ended with 0, so the action goes on, and the event
    /// says what was killed.
    #[test]
    fn the_kill_at_the_limit_reaches_the_group_after_the_shell_has_ended() {
        let dir = TestDir::new();
        let started = Instant::now();
        let hook = Hook {
            event: Moment::BeforeTool,
            command: String::from("/bin/sleep 3000 & echo $! > asleep.pid"),
            timeout_s: 1,
        };
        let ran = block_on(run_one(&hook, dir.path(), &[], b"{}", &Cancel::new()));
        // The pid is read and the guard is made before the first
        // assert: whatever fails, the sleep ends with the test.
        let pid_line = std::fs::read_to_string(dir.file("asleep.pid")).expect("the pid is written");
        let pid: i32 = pid_line.trim().parse().expect("the sleep's process id");
        let _ends_the_sleep = EndByPid(pid);
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the hook ends at its limit: {:?}",
            started.elapsed()
        );
        assert!(!ran.blocked, "the shell ended with 0: the action goes on");
        let error = ran.reason.expect("the event says what was killed");
        assert!(error.contains("killed"), "{error}");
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
        assert!(gone, "the sleep is gone");
    }

    /// The same, and the shell said why before it ended: exit 2 after
    /// its group was killed at the limit is a block whose reason
    /// starts with the hook's own text, and the sentence of the kill
    /// follows it.
    #[test]
    fn a_block_after_the_shell_ended_starts_with_the_hooks_text() {
        let dir = TestDir::new();
        let hook = Hook {
            event: Moment::BeforeTool,
            command: String::from(
                "/bin/sleep 3000 & echo $! > asleep.pid; echo no way >&2; exit 2",
            ),
            timeout_s: 1,
        };
        let ran = block_on(run_one(&hook, dir.path(), &[], b"{}", &Cancel::new()));
        // The pid is read and the guard is made before the first
        // assert: whatever fails, the sleep ends with the test.
        let pid_line = std::fs::read_to_string(dir.file("asleep.pid")).expect("the pid is written");
        let pid: i32 = pid_line.trim().parse().expect("the sleep's process id");
        let _ends_the_sleep = EndByPid(pid);
        assert!(ran.blocked, "exit 2 is a block");
        let reason = ran.reason.expect("a block has a reason");
        assert!(
            reason.starts_with("no way"),
            "the hook's own text comes first: {reason}"
        );
        assert!(
            reason.contains("killed"),
            "the sentence of the kill follows it: {reason}"
        );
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
        assert!(gone, "the sleep is gone");
    }

    /// A hook that ends by a signal is an error: never a block, and
    /// never a go-on. Here the hook kills its own shell with TERM.
    #[test]
    fn a_hook_killed_by_a_signal_is_an_error() {
        let dir = TestDir::new();
        let hook = Hook {
            event: Moment::BeforeTool,
            command: String::from("kill -s TERM $$"),
            timeout_s: 30,
        };
        let ran = block_on(run_one(&hook, dir.path(), &[], b"{}", &Cancel::new()));
        assert!(!ran.blocked, "a signal is an error, never a block");
        let reason = ran.reason.expect("a signal is an error");
        assert!(
            reason.contains("signal"),
            "the reason names the signal: {reason}"
        );
    }

    /// Exit 0 at `before_tool` is go on, like at every moment.
    #[test]
    fn exit_zero_at_before_tool_is_go_on() {
        let dir = TestDir::new();
        let hooks = vec![Hook {
            event: Moment::BeforeTool,
            command: String::from("echo hi"),
            timeout_s: 30,
        }];
        let ran = block_on(run_moment(
            Moment::BeforeTool,
            &hooks,
            dir.path(),
            &[],
            b"{}",
            &Cancel::new(),
        ));
        assert_eq!(ran.len(), 1, "the one hook ran");
        let first = ran.first().expect("the one outcome");
        assert!(!first.blocked, "exit 0 goes on");
        assert_eq!(first.reason, None, "nothing went wrong: {:?}", first.reason);
    }

    /// What the reader holds is within the caps: a run of far more
    /// than the caps, read from memory, leaves the keeper with its
    /// head at the head cap and its tail trimmed to the tail cap. The
    /// trim is what keeps a hook's standard error from ever being held
    /// whole; no process and no clock are needed to see it.
    #[test]
    fn the_reader_holds_only_the_caps_of_what_came() {
        let kept: Arc<Mutex<Option<OutputKeeper>>> = Arc::new(Mutex::new(None));
        let cursor = std::io::Cursor::new(vec![b'x'; 4 * 1024 * 1024]);
        block_on(read_bounded(Some(cursor), Arc::clone(&kept)));
        let mut slot = kept.lock().expect("the keeper lock holds");
        let keeper = slot.as_ref().expect("the keeper holds what came");
        assert!(
            keeper.head_chars <= OUTPUT_HEAD_CHARS,
            "the head is within the cap: {}",
            keeper.head_chars
        );
        assert!(
            keeper.tail.len() <= TAIL_BYTE_CAP,
            "the tail is trimmed within the cap: {} bytes",
            keeper.tail.len()
        );
    }
}
