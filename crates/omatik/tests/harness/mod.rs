//! The helpers of the end-to-end tests of the `omatik` binary.
//!
//! A fresh working directory and a home directory of the test's own are
//! made beside the test binary, in the directory cargo built it in: this
//! file carries the copy of the helper of
//! `crates/omatik-tools/src/testdir.rs`, the way the chunk's notes for
//! the lane ask (the answer to question 46 of the `tools` chunk,
//! 2026-12-10). No test calls `std::env::temp_dir()`, which reads a
//! variable of the machine. That this is a third copy of the helper is a
//! finding for the end of the run.
//!
//! The binary under test is found through `CARGO_BIN_EXE_omatik`, which
//! cargo sets for an integration test, to the binary it built. It is
//! read in one place, here, and it is not a variable of the machine's
//! environment. A child the test starts gets an environment of the
//! test's own, built from scratch: the test's own home directory, a
//! literal `PATH`, and whatever the test adds. Nothing of the machine's
//! environment is passed on.
//!
//! The fake model server is the one of `omatik-provider-openai`, built
//! only with its `testing` feature. It listens on 127.0.0.1 on a port it
//! took itself, and answers each request from a script the test hands
//! in. No test talks to any other host.

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub use omatik_provider_openai::testing::{FakeModelServer, Piece, ScriptedResponse};

/// A fresh temporary directory, removed when the value drops.
///
/// Copied from `crates/omatik-tools/src/testdir.rs`. It is made in the
/// directory that holds the test binary: the parent of what
/// `current_exe()` gives. That directory is cargo's, made for the files
/// of the build, whatever the target directory is called, and
/// `cargo clean` takes it away with the rest. No variable of the machine
/// is read.
pub struct TestDir {
    path: PathBuf,
}

impl TestDir {
    /// Makes the directory.
    ///
    /// # Panics
    ///
    /// When the test binary's path is not known, or has no parent
    /// directory, the helper says so.
    pub fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let path = take_free_dir(next_candidate(&COUNTER), || next_candidate(&COUNTER));
        Self { path }
    }

    /// The directory itself.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Default for TestDir {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        // A directory that cannot be removed is not a test failure; the
        // next run makes a fresh one under a new name.
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A fresh world for one test of the binary: a working directory and a
/// home directory of the test's own, both inside one fresh directory
/// that is removed when the value drops. The home directory is handed to
/// the child as `OMATIK_HOME`, so no real `~/.omatik` is touched.
pub struct Sandbox {
    /// The fresh directory everything sits in.
    _dir: TestDir,
    /// The directory a run starts in: the child's working directory.
    pub work: PathBuf,
    /// Where runs are kept: the child's `OMATIK_HOME`.
    pub home: PathBuf,
}

impl Sandbox {
    /// The fresh directory everything sits in, for a test that needs a
    /// directory of its own beside `work` and `home`.
    pub fn root(&self) -> &Path {
        self._dir.path()
    }
}

/// Makes a fresh working directory and a fresh home directory. The
/// working directory carries a `.git` file: the run is a repository
/// root of its own, whatever lies above it, so the instructions piece
/// reads nothing from outside the test's world (the instructions
/// chunk, in-5).
pub fn sandbox() -> Sandbox {
    let dir = TestDir::new();
    let mut work = dir.path().join("work");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&work).expect("the work directory is made");
    std::fs::create_dir_all(&home).expect("the home directory is made");
    // The kind of `.git` entry a worktree keeps; the walk only asks
    // whether the entry is there.
    std::fs::write(work.join(".git"), "gitdir: elsewhere\n").expect("the .git file is written");
    // The kernel spells the work directory with its links resolved, and
    // that is the spelling the binary answers with in its events: the
    // tests get the canonical form, so a target directory reached
    // through a link still matches what a run wrote.
    work = std::fs::canonicalize(&work).expect("the work directory has a canonical form");
    Sandbox {
        _dir: dir,
        work,
        home,
    }
}

/// The directory that holds the test binary: the parent of what
/// `current_exe()` gives. Two test binaries of one crate running at once
/// sit in one such directory, and a directory name carries the process
/// id, so their names stay apart; the atomic counter keeps the threads
/// of one binary apart, and neither the process id nor the counter reads
/// a variable of the machine.
fn binary_dir() -> PathBuf {
    let exe = std::env::current_exe().expect("the test binary's path is known");
    exe.parent()
        .expect("the test binary's directory is known")
        .to_path_buf()
}

/// The next candidate path for a fresh temporary directory: the
/// directory that holds the test binary, a name that carries the process
/// id and the next value of the counter.
fn next_candidate(counter: &AtomicU64) -> PathBuf {
    let unique = counter.fetch_add(1, Ordering::Relaxed);
    binary_dir().join(format!("omatik-cli-test-{}-{unique}", std::process::id()))
}

/// Makes the directory at `first`, or, when a name is taken already, at
/// the next candidate the given source offers, and returns the path that
/// was made. A run that was killed leaves its directory behind, and a
/// later process that draws the same process id would share it; so a
/// name that exists is never used.
fn take_free_dir(first: PathBuf, mut next: impl FnMut() -> PathBuf) -> PathBuf {
    let tries = 1_000;
    let mut candidate = first.clone();
    for _ in 0..tries {
        match std::fs::create_dir(&candidate) {
            Ok(()) => return candidate,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => candidate = next(),
            Err(error) => panic!(
                "a fresh temporary directory is created at {}: {error}",
                candidate.display()
            ),
        }
    }
    // Every candidate sits in one folder, so the first name's folder is
    // the folder the thousand names were tried in.
    let folder = first
        .parent()
        .map(|folder| folder.display().to_string())
        .unwrap_or_else(|| "a folder with no name of its own".to_owned());
    panic!("{tries} names for a fresh temporary directory in {folder} were taken already");
}

/// The binary under test, as cargo built it. `CARGO_BIN_EXE_omatik` is
/// the one variable a test may read, and this is the one place it is
/// read.
///
/// # Panics
///
/// When cargo did not set the variable, which is a mistake in the build,
/// not in the test.
pub fn omatik_bin() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_omatik")
        .expect("cargo sets CARGO_BIN_EXE_omatik for an integration test")
        .into()
}

/// What one run of the binary came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutcome {
    /// The exit code. The binary ends normally in every test here; a
    /// test that signals it takes its own spawn.
    pub code: i32,
    /// Everything the binary wrote on standard output.
    pub stdout: Vec<u8>,
    /// Everything the binary wrote on standard error.
    pub stderr: Vec<u8>,
}

/// Starts the binary and waits for it to end: the arguments, the
/// environment of the test's own (`OMATIK_HOME` at `home`, a literal
/// `PATH`, and `env` on top), the working directory, and the bytes of
/// standard input. Nothing of the machine's environment reaches the
/// child, and no variable of the machine is read.
pub fn run_binary(
    args: &[&str],
    env: &[(String, String)],
    work: &Path,
    home: &Path,
    stdin: &[u8],
) -> RunOutcome {
    let mut environment = vec![("OMATIK_HOME".to_owned(), home.display().to_string())];
    environment.extend(env.iter().cloned());
    run_binary_with_environment(args, &environment, work, stdin)
}

/// Kills the process ids it holds, when it drops: a red run's
/// clean-up, so no test leaves a server or its sleeper behind. The
/// kill is `/bin/kill -s KILL`, by the pid the test took from a spawn
/// or from a log, never from `ps`. Its output goes nowhere: in a green
/// run the run's end has killed the group already, and `kill` would
/// say so for every pid, in the output of the test run.
///
/// Both helpers of this pair serve the tests of the `mcp` shape only,
/// so they are compiled only there: the light build has no servers,
/// and their names would be dead weight in it.
#[cfg(feature = "mcp")]
pub struct KillOnDrop(pub Vec<i32>);

#[cfg(feature = "mcp")]
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        for pid in &self.0 {
            let _ = std::process::Command::new("/bin/kill")
                .args(["-s", "KILL", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

/// Whether the process is there: asked by signal 0, which changes
/// nothing. Its output goes nowhere, the way the kill guard's does: a
/// pid that is gone makes `kill` say so, and the answer the test reads
/// is the exit status, not the words. A child the test's own process
/// spawned still answers as a zombie until its runtime reaps it, so a
/// gone check that looks at such a child waits on the runtime that
/// owns it.
#[cfg(feature = "mcp")]
pub fn a_process_is_alive(pid: i32) -> bool {
    std::process::Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// The command that starts `program`, any program, with an environment
/// of its own: the working directory `work`, a literal `PATH`, and the
/// pairs the test passes, in their order. No variable of the machine
/// reaches the child, and none is read. The standard streams are left
/// to the caller, which pipes them or takes the output.
pub fn cleared_command(
    program: impl AsRef<std::ffi::OsStr>,
    args: &[&str],
    work: &Path,
    environment: &[(String, String)],
) -> Command {
    let mut command = Command::new(program);
    command.args(args).current_dir(work);
    command.env_clear();
    // A literal, not a variable of the machine: a shell command a later
    // task runs through the `shell` tool finds /bin/sh by it.
    command.env("PATH", "/bin:/usr/bin");
    for (name, value) in environment {
        command.env(name, value);
    }
    command
}

/// Starts the binary and hands it back running, with the environment
/// run_binary builds and the bytes of standard input written and
/// closed. A test that signals the child takes this one, waits for it
/// with its own handle, and reads its output after it has ended.
pub fn spawn_binary(
    args: &[&str],
    env: &[(String, String)],
    work: &Path,
    home: &Path,
    stdin: &[u8],
) -> std::process::Child {
    let mut environment = vec![("OMATIK_HOME".to_owned(), home.display().to_string())];
    environment.extend(env.iter().cloned());
    let mut command = cleared_command(omatik_bin(), args, work, &environment);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("the binary starts");
    child
        .stdin
        .take()
        .expect("standard input is piped")
        .write_all(stdin)
        .expect("the prompt is written");
    child
}

/// Starts the binary and waits for it to end, with the environment the
/// test passes as the whole environment of the child, plus the literal
/// `PATH`. A test that names where the home directory is itself, or
/// names none of it, takes this one. Nothing of the machine's
/// environment reaches the child, and no variable of the machine is
/// read.
pub fn run_binary_with_environment(
    args: &[&str],
    environment: &[(String, String)],
    work: &Path,
    stdin: &[u8],
) -> RunOutcome {
    let mut command = cleared_command(omatik_bin(), args, work, environment);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("the binary starts");
    child
        .stdin
        .take()
        .expect("standard input is piped")
        .write_all(stdin)
        .expect("the prompt is written");
    let output = child.wait_with_output().expect("the binary ends");
    RunOutcome {
        code: output
            .status
            .code()
            .expect("the binary ended normally in this test"),
        stdout: output.stdout,
        stderr: output.stderr,
    }
}

/// Starts the fake model server: 127.0.0.1, a port it took itself, and
/// room for one request to arrive within 30 seconds.
pub fn start_server() -> FakeModelServer {
    FakeModelServer::start(Duration::from_secs(30)).expect("the fake model server starts")
}

/// One chunk of a streamed text answer, as the endpoint writes it.
fn text_chunk(text: &str) -> Vec<u8> {
    let payload = serde_json::json!({
        "choices": [{ "delta": { "content": text } }],
    });
    format!("data: {payload}\n\n").into_bytes()
}

/// The usage chunk of a stream: the tokens of the turn.
fn usage_chunk(input: u64, output: u64) -> Vec<u8> {
    let payload = serde_json::json!({
        "choices": [],
        "usage": {
            "prompt_tokens": input,
            "completion_tokens": output,
            "total_tokens": input + output,
        },
    });
    format!("data: {payload}\n\n").into_bytes()
}

/// A streamed turn that asks for one tool call: the id and the tool as
/// the model spelled them, the arguments as the JSON text the wire
/// carries, and the usage of the turn.
pub fn tool_call_stream(call: &str, tool: &str, arguments: &str) -> ScriptedResponse {
    let payload = serde_json::json!({
        "choices": [{
            "delta": {
                "tool_calls": [{
                    "index": 0,
                    "id": call,
                    "function": { "name": tool, "arguments": arguments },
                }],
            },
        }],
    });
    ScriptedResponse {
        before: Duration::ZERO,
        abort: false,
        status: 200,
        headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
        body: vec![
            Piece {
                delay: Duration::ZERO,
                bytes: format!("data: {payload}\n\n").into_bytes(),
            },
            Piece {
                delay: Duration::ZERO,
                bytes: usage_chunk(1304, 150),
            },
            Piece {
                delay: Duration::ZERO,
                bytes: b"data: [DONE]\n\n".to_vec(),
            },
        ],
    }
}

/// A plain streamed answer: one chunk with the whole text, the usage of
/// the turn, and the end mark. The usage is the numbers of the example
/// in the `cli` spec, so the golden file of a run reads like it.
pub fn text_stream(text: &str) -> ScriptedResponse {
    ScriptedResponse {
        before: Duration::ZERO,
        abort: false,
        status: 200,
        headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
        body: vec![
            Piece {
                delay: Duration::ZERO,
                bytes: text_chunk(text),
            },
            Piece {
                delay: Duration::ZERO,
                bytes: usage_chunk(1304, 150),
            },
            Piece {
                delay: Duration::ZERO,
                bytes: b"data: [DONE]\n\n".to_vec(),
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::{TestDir, binary_dir, take_free_dir};
    use std::net::{IpAddr, TcpStream};
    use std::sync::atomic::{AtomicU64, Ordering};

    /// A first candidate that exists already is passed over: the taker
    /// asks for the next candidate and makes the directory there.
    #[test]
    fn a_taken_first_candidate_is_passed_over_for_the_next_one() {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let beside = binary_dir();
        let name =
            |n: u64| beside.join(format!("omatik-cli-test-taken-{}-{n}", std::process::id()));
        let first = name(NEXT.fetch_add(1, Ordering::Relaxed));
        std::fs::create_dir(&first).expect("the test's own directory is made");
        let second = name(NEXT.fetch_add(1, Ordering::Relaxed));
        let made = take_free_dir(first.clone(), || second.clone());
        assert_eq!(
            made, second,
            "the directory was made at the taken name {:?}",
            made
        );
        let _ = std::fs::remove_dir_all(&first);
        let _ = std::fs::remove_dir_all(&second);
    }

    /// A create error that is not a taken name panics with the path it
    /// tried: a candidate inside a file cannot be made, and the panic
    /// names it.
    #[test]
    #[should_panic(expected = "omatik-cli-test-blocked-0")]
    fn a_create_error_that_is_not_a_taken_name_names_the_path_it_tried() {
        /// Removes its file when the test unwinds past it.
        struct RemoveOnDrop(std::path::PathBuf);
        impl Drop for RemoveOnDrop {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let beside = binary_dir();
        let file = beside.join(format!("omatik-cli-not-a-dir-{}", std::process::id()));
        std::fs::write(&file, "").expect("the test's own file is written");
        let _guard = RemoveOnDrop(file.clone());
        let candidate = file.join("omatik-cli-test-blocked-0");
        take_free_dir(candidate.clone(), || candidate.clone());
    }

    /// A `TestDir` is made in the directory that holds the test binary,
    /// whatever cargo calls its target directory.
    #[test]
    fn a_test_dir_is_made_beside_the_test_binary() {
        let dir = TestDir::new();
        let exe = std::env::current_exe().expect("the test binary's path is known");
        let beside = exe.parent().expect("the test binary's directory is known");
        assert_eq!(
            dir.path().parent(),
            Some(beside),
            "the test directory {:?} is not made beside the test binary at {:?}",
            dir.path(),
            beside
        );
    }

    /// The fake server listens on 127.0.0.1 on a port it took itself,
    /// and answers one scripted stream to whoever connects: the helper
    /// the end-to-end tests start the model with works.
    #[test]
    fn the_fake_server_answers_one_scripted_stream_on_loopback() {
        let server = super::start_server();
        assert_eq!(
            server.address().ip(),
            IpAddr::from([127, 0, 0, 1]),
            "the listener is on 127.0.0.1: {}",
            server.address()
        );
        assert_ne!(server.address().port(), 0, "the port was taken, not named");
        server.script(super::text_stream("All done."));
        let mut stream = TcpStream::connect(server.address()).expect("it connects");
        std::io::Write::write_all(
            &mut stream,
            b"POST /chat/completions HTTP/1.1\r\ncontent-length: 0\r\n\r\n",
        )
        .expect("it writes");
        let mut response = Vec::new();
        std::io::Read::read_to_end(&mut stream, &mut response).expect("the answer ends");
        let body = String::from_utf8(response).expect("the answer is text");
        assert!(
            body.contains("All done.") && body.contains("data: [DONE]"),
            "the scripted stream came out: {body}"
        );
    }
}
