//! The session's tests, through the public door `main.rs` calls: one
//! function, [`serve`], with the world of the harness and the fake
//! model server, and lines in memory. A session runs on a thread of
//! the test's own and its exit code comes back over a channel with a
//! bound, so a wrong design fails instead of hanging.

// The harness is shared with tests/run.rs, and this file uses a part
// of it: the helpers this binary does not call are not dead there.
#[allow(dead_code)]
mod harness;

use harness::{
    FakeModelServer, Piece, Sandbox, ScriptedResponse, sandbox, start_server, text_stream,
};
use omatik::chat::{ChatError, ChatRequest, Lines, serve};
use omatik::settings::Flags;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
// The log of the fake MCP server is read by the tests of the `mcp`
// shape alone.
#[cfg(feature = "mcp")]
use std::path::Path;

/// How long any one wait inside these tests may take. A wait past it
/// fails the test instead of hanging.
const BOUND: Duration = Duration::from_secs(60);

/// The number an `ExitCode` stands for, by comparison against the
/// codes these tests name: the type does not hand out its number.
fn code_of(code: ExitCode) -> u8 {
    for candidate in [0_u8, 2_u8, 130_u8] {
        if code == ExitCode::from(candidate) {
            return candidate;
        }
    }
    panic!("an exit code the tests do not name: {code:?}");
}

/// Lines in memory: the session's reader blocks until the test feeds a
/// line, and the test closes the input by its own means. What the
/// session writes lands in one transcript the test reads.
#[derive(Clone)]
struct TestLines {
    fed: Arc<Mutex<VecDeque<String>>>,
    closed: Arc<AtomicBool>,
    wake: Arc<Condvar>,
    transcript: Arc<Mutex<String>>,
}

impl TestLines {
    /// The lines, with the test's handle to them.
    fn new() -> Self {
        Self {
            fed: Arc::new(Mutex::new(VecDeque::new())),
            closed: Arc::new(AtomicBool::new(false)),
            wake: Arc::new(Condvar::new()),
            transcript: Arc::new(Mutex::new(String::new())),
        }
    }

    /// Hands one line to the session.
    fn feed(&self, line: &str) {
        self.fed
            .lock()
            .expect("the fed lock holds")
            .push_back(line.to_owned());
        self.wake.notify_all();
    }

    /// Closes the input: the session's next read finds nothing.
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.wake.notify_all();
    }

    /// Everything the session wrote, in the order it wrote it.
    fn transcript(&self) -> String {
        self.transcript
            .lock()
            .expect("the transcript lock holds")
            .clone()
    }

    /// How much has been written so far: a mark that a later wait
    /// starts from, so a piece that came before it is not mistaken
    /// for the one being waited for.
    fn written(&self) -> usize {
        self.transcript().len()
    }

    /// Waits, with a bound, until the transcript holds the piece
    /// written after the mark. A session that has ended while the
    /// piece never came fails here, instead of at the channel's bound.
    fn wait_after(
        &self,
        mark: usize,
        piece: &str,
        ended: &std::sync::mpsc::Receiver<Result<u8, ChatError>>,
    ) {
        self.wait_after_within(mark, piece, BOUND, ended);
    }

    /// The same wait, within a bound of the test's own: for a piece the
    /// session has to write soon, where one that comes late is what the
    /// test rules out.
    fn wait_after_within(
        &self,
        mark: usize,
        piece: &str,
        within: Duration,
        ended: &std::sync::mpsc::Receiver<Result<u8, ChatError>>,
    ) {
        let deadline = Instant::now() + within;
        loop {
            let transcript = self.transcript();
            if transcript.len() >= mark && transcript[mark..].contains(piece) {
                return;
            }
            if let Ok(result) = ended.try_recv() {
                panic!(
                    "the session ended without ever writing {piece:?} after the mark: {result:?}; {:?}",
                    self.transcript()
                );
            }
            assert!(
                Instant::now() < deadline,
                "the transcript never held {piece:?} after the mark: {:?}",
                self.transcript()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits, with a bound, until the transcript holds the piece. A
    /// session that has ended while the piece never came fails here,
    /// instead of at the channel's bound.
    fn wait_for(&self, piece: &str, ended: &std::sync::mpsc::Receiver<Result<u8, ChatError>>) {
        let deadline = Instant::now() + BOUND;
        while !self.transcript().contains(piece) {
            if let Ok(result) = ended.try_recv() {
                panic!(
                    "the session ended without ever writing {piece:?}: {result:?}; {:?}",
                    self.transcript()
                );
            }
            assert!(
                Instant::now() < deadline,
                "the transcript never held {piece:?}: {:?}",
                self.transcript()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Lines for TestLines {
    fn read_line(&mut self) -> Option<String> {
        let mut fed = self.fed.lock().expect("the fed lock holds");
        loop {
            if let Some(line) = fed.pop_front() {
                return Some(line);
            }
            if self.closed.load(Ordering::SeqCst) {
                return None;
            }
            fed = self.wake.wait(fed).expect("the wait holds");
        }
    }

    fn write_line(&mut self, line: &str) {
        self.transcript
            .lock()
            .expect("the transcript lock holds")
            .push_str(line);
    }
}

/// The address the fake server answers at, as an environment value.
fn server_url(server: &FakeModelServer) -> String {
    format!("http://{}/v1", server.address())
}

/// The environment a session runs in: the sandbox's home directory, a
/// key that is not real, and the fake server's address. Nothing of the
/// machine's environment is read or set.
fn environment(world: &Sandbox, server: &FakeModelServer) -> Vec<(String, String)> {
    vec![
        ("OMATIK_HOME".to_owned(), world.home.display().to_string()),
        (
            "OMATIK_API_KEY".to_owned(),
            "a-key-that-is-not-real".to_owned(),
        ),
        ("OMATIK_BASE_URL".to_owned(), server_url(server)),
    ]
}

/// A request for one test session: the memory lines, no terminal on
/// either stream, no colors, and the settings the test names.
fn a_request(
    lines: TestLines,
    stop: Option<tokio::sync::mpsc::UnboundedReceiver<()>>,
    model: Option<String>,
    base_url: Option<String>,
) -> ChatRequest {
    ChatRequest {
        lines: Box::new(lines),
        out_is_terminal: false,
        err_is_terminal: false,
        colors: false,
        flags: Flags {
            model,
            base_url,
            ..Default::default()
        },
        resume: None,
        continue_latest: false,
        stop,
    }
}

/// Runs one session on a thread of the test's own, on a runtime of one
/// thread, and hands back where its exit code will arrive. The session
/// ends within the bound or the test fails; it does not hang.
fn serve_soon(
    request: ChatRequest,
    work: PathBuf,
    environment: Vec<(String, String)>,
) -> std::sync::mpsc::Receiver<Result<u8, ChatError>> {
    let (done, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the test runtime builds");
        let _ = done.send(serve(request, runtime, &work, environment).map(code_of));
    });
    done_rx
}

/// The exit code of a session that was driven to its end.
fn the_code(done: std::sync::mpsc::Receiver<Result<u8, ChatError>>) -> u8 {
    done.recv_timeout(BOUND)
        .expect("the session ends within the bound")
        .expect("the session serves")
}

/// One prompt, one streamed answer, and the session is back waiting
/// for the next line: the transcript holds the banner, the prompt, the
/// run's activity line and the answer, and a prompt again. `/quit`
/// ends the session with 0.
#[test]
fn one_prompt_one_streamed_answer_and_back_at_the_prompt_line() {
    let world = sandbox();
    let server = start_server();
    server.script(text_stream("All done."));
    let lines = TestLines::new();
    let done = serve_soon(
        a_request(lines.clone(), None, Some("test-model".to_owned()), None),
        world.work.clone(),
        environment(&world, &server),
    );
    lines.feed("Say hello.");
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "/quit ends the session");
    assert_eq!(
        lines.transcript(),
        "omatik chat. Type /help for the commands.\n\
         > tokens: in 1304, out 150\n\
         All done.\n\
         > ",
        "the banner, the prompt, the run's last line, the answer, a prompt again"
    );
}

/// With the flag of a terminal set, an escape character in the answer
/// comes out written as `\u001b`, and nothing else of the answer
/// changes; with the flag unset, the bytes come out as they came
/// (question 47).
#[test]
fn the_answer_is_escaped_only_when_its_stream_is_a_terminal() {
    let world = sandbox();
    let server = start_server();
    server.script(text_stream("a\u{1b}b"));
    let lines = TestLines::new();
    let request = ChatRequest {
        lines: Box::new(lines.clone()),
        out_is_terminal: true,
        err_is_terminal: false,
        colors: false,
        flags: Flags {
            model: Some("test-model".to_owned()),
            ..Default::default()
        },
        resume: None,
        continue_latest: false,
        stop: None,
    };
    let done = serve_soon(request, world.work.clone(), environment(&world, &server));
    lines.feed("Say hello.");
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let transcript = lines.transcript();
    assert!(
        transcript.contains("a\\u001bb"),
        "the escape character is written as JSON writes it: {transcript:?}"
    );
    assert!(
        !transcript.contains('\u{1b}'),
        "no raw escape character is in what a terminal gets: {transcript:?}"
    );

    let world = sandbox();
    let server = start_server();
    server.script(text_stream("a\u{1b}b"));
    let lines = TestLines::new();
    let done = serve_soon(
        a_request(lines.clone(), None, Some("test-model".to_owned()), None),
        world.work.clone(),
        environment(&world, &server),
    );
    lines.feed("Say hello.");
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let transcript = lines.transcript();
    assert!(
        transcript.contains("a\u{1b}b"),
        "to anything else the bytes come out as they came: {transcript:?}"
    );
}

/// `/help` lists the four commands and starts no run. An empty line
/// starts nothing. A line that starts with `/` and is not a command
/// gives one line naming `/help`, and starts no run (question 58).
#[test]
fn the_commands_answer_and_only_a_prompt_starts_a_run() {
    let world = sandbox();
    let server = start_server();
    let lines = TestLines::new();
    let done = serve_soon(
        a_request(lines.clone(), None, Some("test-model".to_owned()), None),
        world.work.clone(),
        environment(&world, &server),
    );
    lines.feed("/help");
    lines.feed("");
    lines.feed("/nope");
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "/quit ends the session");
    let transcript = lines.transcript();
    for command in ["/help", "/new", "/usage", "/quit"] {
        assert!(
            transcript.contains(command),
            "/help lists {command}: {transcript:?}"
        );
    }
    assert!(
        transcript.contains("not a command") && transcript.contains("/help"),
        "an unknown command names /help: {transcript:?}"
    );
    assert_eq!(
        server.requests().len(),
        0,
        "no command starts a run: {:?}",
        server.requests()
    );
}

/// A closed input ends the session with 0, and nothing is written
/// after the prompt it ended at.
#[test]
fn a_closed_input_ends_the_session() {
    let world = sandbox();
    let server = start_server();
    let lines = TestLines::new();
    let done = serve_soon(
        a_request(lines.clone(), None, Some("test-model".to_owned()), None),
        world.work.clone(),
        environment(&world, &server),
    );
    lines.close();
    assert_eq!(the_code(done), 0, "a closed input ends the session");
    assert_eq!(
        lines.transcript(),
        "omatik chat. Type /help for the commands.\n> ",
        "the banner and the prompt, and nothing more"
    );
}

/// A run whose endpoint fails: the failure line is written the way
/// text mode writes it, and the next prompt starts a run that answers
/// (question 56). The endpoint refuses every attempt of the first run
/// — the provider tries a refused answer three times — and answers
/// the second.
#[test]
fn a_failed_run_writes_its_failure_and_the_session_goes_on() {
    let world = sandbox();
    let server = start_server();
    let refusal = ScriptedResponse {
        before: Duration::ZERO,
        abort: false,
        status: 500,
        headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
        body: Vec::new(),
    };
    server.script(refusal.clone());
    server.script(refusal.clone());
    server.script(refusal);
    server.script(text_stream("After the failure."));
    let lines = TestLines::new();
    let done = serve_soon(
        a_request(lines.clone(), None, Some("test-model".to_owned()), None),
        world.work.clone(),
        environment(&world, &server),
    );
    lines.feed("Say hello.");
    lines.feed("Say it again.");
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "a failed run does not end the session");
    let transcript = lines.transcript();
    // The failure is written once, in one line that names the reason.
    let failures: Vec<&str> = transcript
        .split('\n')
        .filter(|line| line.starts_with("error: "))
        .collect();
    // The failure is written once: the sink's line and the session's
    // line carry the same text, and a duplicate reads as two.
    assert_eq!(
        transcript.matches("the endpoint answered 500").count(),
        1,
        "the failure is written once: {transcript:?}"
    );
    assert!(
        failures[0].len() > "error: ".len(),
        "the failure line names the reason: {:?}",
        failures[0]
    );
    assert!(
        transcript.contains("After the failure."),
        "the next prompt started a run: {transcript:?}"
    );
    assert_eq!(
        server.requests().len(),
        4,
        "the failed run tried three times, the one after it once"
    );
    // The run after the failure resumes the failed one.
    let files = session_files(&world);
    assert_eq!(files.len(), 2, "two runs, saved on their own");
    let resumed: Vec<Option<String>> = files
        .iter()
        .map(|path| resumed_of(path).expect("every run starts"))
        .collect();
    assert_eq!(
        resumed.iter().filter(|one| one.is_none()).count(),
        1,
        "one run begins from nothing: {resumed:?}"
    );
    assert_eq!(
        resumed.iter().filter(|one| one.is_some()).count(),
        1,
        "the run after the failure resumes: {resumed:?}"
    );
}

/// Settings that cannot make an agent end the command with exit 2
/// before anything is written: no banner (question 56).
#[test]
fn settings_that_cannot_make_an_agent_end_before_the_banner() {
    let world = sandbox();
    let server = start_server();
    let lines = TestLines::new();
    let done = serve_soon(
        a_request(
            lines.clone(),
            None,
            Some("test-model".to_owned()),
            Some("not a url".to_owned()),
        ),
        world.work.clone(),
        environment(&world, &server),
    );
    let error = done
        .recv_timeout(BOUND)
        .expect("the command ends within the bound")
        .expect_err("settings that cannot make an agent are an error");
    assert!(
        matches!(error, ChatError::Assemble(_)),
        "the agent could not be put together: {error}"
    );
    assert_eq!(
        lines.transcript(),
        "",
        "no banner is written before the error"
    );
}

/// Settings that do not resolve (no model anywhere) end the command
/// before anything is written.
#[test]
fn settings_that_do_not_resolve_end_before_the_banner() {
    let world = sandbox();
    let server = start_server();
    let lines = TestLines::new();
    let done = serve_soon(
        a_request(lines.clone(), None, None, None),
        world.work.clone(),
        environment(&world, &server),
    );
    let error = done
        .recv_timeout(BOUND)
        .expect("the command ends within the bound")
        .expect_err("settings that do not resolve are an error");
    assert!(
        matches!(error, ChatError::Settings(_)),
        "the settings did not resolve: {error}"
    );
    assert_eq!(
        lines.transcript(),
        "",
        "no banner is written before the error"
    );
}

/// The session files the world holds, sorted by name.
fn session_files(world: &Sandbox) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(world.home.join("sessions"))
        .expect("the sessions directory is there")
        .map(|entry| entry.expect("the entry is readable").path())
        .collect();
    paths.sort();
    paths
}

/// The run a session file's `run.started` names as resumed: none
/// inside when the field is null, none outside when no `run.started`
/// line is there.
fn resumed_of(path: &PathBuf) -> Option<Option<String>> {
    let text = std::fs::read_to_string(path).expect("the session file is readable");
    text.lines().find_map(|line| {
        let value = serde_json::from_str::<serde_json::Value>(line).ok()?;
        if value.get("kind")?.as_str()? == "run.started" {
            Some(value.get("resumed")?.as_str().map(str::to_owned))
        } else {
            None
        }
    })
}

/// The body of the request the server holds at `at`.
fn request_body(server: &FakeModelServer, at: usize) -> String {
    String::from_utf8(server.requests()[at].body.clone()).expect("the request body is text")
}

/// Three prompts in a row: each run's `resumed` names the run before
/// it, and the third request the fake model server records holds the
/// first exchange. Every run is saved on its own.
#[test]
fn three_prompts_in_a_row_each_run_resumed_from_the_one_before() {
    let world = sandbox();
    let server = start_server();
    server.script(text_stream("the first answer."));
    server.script(text_stream("the second answer."));
    server.script(text_stream("the third answer."));
    let lines = TestLines::new();
    let done = serve_soon(
        a_request(lines.clone(), None, Some("test-model".to_owned()), None),
        world.work.clone(),
        environment(&world, &server),
    );
    lines.feed("the first question");
    lines.feed("the second question");
    lines.feed("the third question");
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let third = request_body(&server, 2);
    assert!(
        third.contains("the first question") && third.contains("the first answer."),
        "the third request holds the first exchange: {third}"
    );

    // Three runs, saved on their own, and the line of `resumed` is
    // total: one run begins from nothing, and the other two name the
    // two other runs.
    let files = session_files(&world);
    assert_eq!(files.len(), 3, "each run is saved on its own");
    let resumed: Vec<Option<String>> = files
        .iter()
        .map(|path| resumed_of(path).expect("every run starts"))
        .collect();
    let named: Vec<String> = resumed.iter().flatten().cloned().collect();
    let ids: Vec<String> = files
        .iter()
        .map(|path| {
            path.file_stem()
                .expect("the file is named by the run")
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(named.len(), 2, "two of the three runs resume: {resumed:?}");
    for name in &named {
        assert!(
            ids.contains(name),
            "each resumed names one of the runs: {name} in {ids:?}"
        );
    }
    let begins_at_nothing = resumed.iter().filter(|one| one.is_none()).count();
    assert_eq!(begins_at_nothing, 1, "one run begins from nothing");
}

/// `/new` starts a new session: the next run has `resumed` null, and
/// the model is asked with no earlier exchange.
#[test]
fn new_starts_the_next_run_from_nothing() {
    let world = sandbox();
    let server = start_server();
    server.script(text_stream("the first answer."));
    server.script(text_stream("the second answer."));
    let lines = TestLines::new();
    let done = serve_soon(
        a_request(lines.clone(), None, Some("test-model".to_owned()), None),
        world.work.clone(),
        environment(&world, &server),
    );
    lines.feed("the first question");
    lines.feed("/new");
    lines.feed("the second question");
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let second = request_body(&server, 1);
    assert!(
        second.contains("the second question"),
        "the second question is asked: {second}"
    );
    assert!(
        !second.contains("the first question") && !second.contains("the first answer."),
        "no earlier exchange is in the request: {second}"
    );

    // Neither run resumes anything: the first began the session from
    // nothing, and the one after `/new` began a fresh chain.
    let files = session_files(&world);
    assert_eq!(files.len(), 2, "two runs, saved on their own");
    for path in &files {
        assert_eq!(
            resumed_of(path),
            Some(None),
            "no run resumes after /new: {}",
            path.display()
        );
    }
    // The run after `/new` is its own file, and holds no earlier
    // exchange.
    let fresh = files
        .iter()
        .find(|path| {
            std::fs::read_to_string(path)
                .expect("the session is readable")
                .contains("the second question")
        })
        .expect("the run after /new is saved");
    let fresh_text = std::fs::read_to_string(fresh).expect("the session is readable");
    assert!(
        !fresh_text.contains("the first question"),
        "the run after /new holds no earlier exchange: {fresh_text}"
    );
}

/// `--resume <run id>` begins the chain at an earlier run, read back
/// from the store the way `omatik run` reads it back.
#[test]
fn resume_begins_the_chain_at_an_earlier_run() {
    let world = sandbox();
    let server = start_server();
    server.script(text_stream("the earlier answer."));
    let earlier = harness::run_binary(
        &[
            "run",
            "--model",
            "test-model",
            "--base-url",
            &server_url(&server),
            "the earlier question",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );
    assert_eq!(earlier.code, 0, "the earlier run completed");

    // The run id of the earlier run: the one file its world holds.
    let files = session_files(&world);
    assert_eq!(files.len(), 1, "the earlier run is saved");
    let earlier_id = files[0]
        .file_stem()
        .expect("the file is named by the run")
        .to_string_lossy()
        .into_owned();

    server.script(text_stream("the later answer."));
    let lines = TestLines::new();
    let mut request = a_request(lines.clone(), None, Some("test-model".to_owned()), None);
    request.resume = Some(earlier_id.clone());
    let done = serve_soon(request, world.work.clone(), environment(&world, &server));
    lines.feed("the later question");
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let first_chat_request = request_body(&server, 1);
    assert!(
        first_chat_request.contains("the earlier question")
            && first_chat_request.contains("the earlier answer."),
        "the chain begins at the earlier run's conversation: {first_chat_request}"
    );

    // The chat's own run names the earlier one in its `resumed`.
    let files = session_files(&world);
    assert_eq!(files.len(), 2, "the earlier run and the chat's own");
    let chat_run = files
        .iter()
        .find(|path| resumed_of(path).is_some_and(|inner| inner.is_some()))
        .expect("the chat's run resumes");
    assert_eq!(
        resumed_of(chat_run)
            .expect("the chat's run starts")
            .as_deref(),
        Some(earlier_id.as_str()),
        "the chat's first run names the run the flag named"
    );
}

/// `--continue` begins the chain at the latest run started in the
/// working directory.
#[test]
fn continue_begins_the_chain_at_the_latest_run() {
    let world = sandbox();
    let server = start_server();
    server.script(text_stream("the earlier answer."));
    let earlier = harness::run_binary(
        &[
            "run",
            "--model",
            "test-model",
            "--base-url",
            &server_url(&server),
            "the earlier question",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );
    assert_eq!(earlier.code, 0, "the earlier run completed");
    let files = session_files(&world);
    let earlier_id = files[0]
        .file_stem()
        .expect("the file is named by the run")
        .to_string_lossy()
        .into_owned();

    server.script(text_stream("the later answer."));
    let lines = TestLines::new();
    let mut request = a_request(lines.clone(), None, Some("test-model".to_owned()), None);
    request.continue_latest = true;
    let done = serve_soon(request, world.work.clone(), environment(&world, &server));
    lines.feed("the later question");
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let first_chat_request = request_body(&server, 1);
    assert!(
        first_chat_request.contains("the earlier answer."),
        "the chain begins at the latest run: {first_chat_request}"
    );
    let files = session_files(&world);
    let chat_run = files
        .iter()
        .find(|path| resumed_of(path).is_some_and(|inner| inner.is_some()))
        .expect("the chat's run resumes");
    assert_eq!(
        resumed_of(chat_run)
            .expect("the chat's run starts")
            .as_deref(),
        Some(earlier_id.as_str())
    );
}

/// A run that cannot be found is one line, and the session goes on
/// (nothing starts for it).
#[test]
fn a_run_that_cannot_be_found_is_one_line_and_the_session_goes_on() {
    let world = sandbox();
    let server = start_server();
    let lines = TestLines::new();
    let mut request = a_request(lines.clone(), None, Some("test-model".to_owned()), None);
    request.resume = Some("0123456789abcdef0123456789abcdef".to_owned());
    let done = serve_soon(request, world.work.clone(), environment(&world, &server));
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session goes on");
    let transcript = lines.transcript();
    assert!(
        transcript.contains("cannot be resumed"),
        "one line names the run that cannot be read: {transcript:?}"
    );
    assert_eq!(
        server.requests().len(),
        0,
        "nothing starts for a run that cannot be found"
    );
}

/// A `--resume` text that is not a run id is one line too, with the
/// store's own words for the text, and the session goes on (nothing
/// starts for it).
#[test]
fn a_resume_text_that_is_not_a_run_id_is_one_line_and_the_session_goes_on() {
    let world = sandbox();
    let server = start_server();
    let lines = TestLines::new();
    let mut request = a_request(lines.clone(), None, Some("test-model".to_owned()), None);
    request.resume = Some("yesterday".to_owned());
    let done = serve_soon(request, world.work.clone(), environment(&world, &server));
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session goes on");
    let transcript = lines.transcript();
    assert!(
        transcript.contains("this run cannot be resumed: not a run id: yesterday\n"),
        "one line, in the store's own words: {transcript:?}"
    );
    assert_eq!(
        server.requests().len(),
        0,
        "nothing starts for a text that is not a run id"
    );
}

/// A `--resume` of a run whose file is there and holds no conversation
/// is one line too, with the store's words for the run and the core's
/// for why, and the session goes on (nothing starts for it). The
/// session file is written by hand, in the shape the store's own test
/// of the same error uses: one line, a tool call with no message of
/// the model before it.
#[test]
fn a_resume_of_a_run_that_holds_no_conversation_is_one_line_and_the_session_goes_on() {
    let world = sandbox();
    let server = start_server();
    let run = "9".repeat(32);
    let line = format!(
        "{{\"v\":1,\"run\":\"{run}\",\"seq\":1,\"at\":10,\
         \"kind\":\"tool.call\",\"call\":\"call_1\",\"tool\":\"shell\",\
         \"arguments\":{{\"command\":\"ls\"}}}}\n"
    );
    std::fs::create_dir_all(world.home.join("sessions")).expect("the sessions directory is made");
    std::fs::write(
        world.home.join("sessions").join(format!("{run}.jsonl")),
        line,
    )
    .expect("the session file is written");
    let lines = TestLines::new();
    let mut request = a_request(lines.clone(), None, Some("test-model".to_owned()), None);
    request.resume = Some(run.clone());
    let done = serve_soon(request, world.work.clone(), environment(&world, &server));
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session goes on");
    let transcript = lines.transcript();
    assert!(
        transcript.contains(&format!(
            "this run cannot be resumed: {run}: the events do not hold a conversation: \
             a tool call came before any message of the model\n"
        )),
        "one line, the store's words for the run and the core's for why: {transcript:?}"
    );
    assert_eq!(
        server.requests().len(),
        0,
        "nothing starts for a run that cannot be read back"
    );
}

/// The arguments of the one shell call the ask tests use.
fn echo_call(arguments: &str) -> harness::ScriptedResponse {
    harness::tool_call_stream("call_1", "shell", arguments)
}

/// `y` allows the call once: the tool runs, the `tool.result` says
/// `allowed_by: "ask"`, and the answer goes on.
#[test]
fn y_runs_the_tool_and_the_answer_goes_on() {
    let world = sandbox();
    let server = start_server();
    server.script(echo_call(r#"{"command":"echo asked"}"#));
    server.script(text_stream("the answer goes on."));
    let lines = TestLines::new();
    let done = serve_soon(
        a_request(lines.clone(), None, Some("test-model".to_owned()), None),
        world.work.clone(),
        environment(&world, &server),
    );
    lines.feed("ask the tool");
    lines.wait_for("y: allow once", &done);
    lines.feed("y");
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let transcript = lines.transcript();
    assert!(
        transcript.contains("the answer goes on."),
        "the answer goes on after the call: {transcript:?}"
    );
    // The question is the two lines of the spec, and nothing of text
    // mode's line about nobody being here.
    assert!(
        !transcript.contains("needs an answer"),
        "text mode's nobody line is not written in a chat: {transcript:?}"
    );
    assert!(
        transcript.contains(
            "? shell: echo asked\n  y: allow once   n: deny   a: allow this same call for the rest of the session\n"
        ),
        "the question is the two lines, whole: {transcript:?}"
    );
    // The tool ran, and the model got what it printed.
    let second = request_body(&server, 1);
    assert!(
        second.contains("asked"),
        "the tool's output is in what the model is asked with: {second}"
    );
    // The session file says who allowed it.
    let files = session_files(&world);
    let session = std::fs::read_to_string(&files[0]).expect("the session is readable");
    assert!(
        session.contains(r#""kind":"tool.result""#) && session.contains(r#""allowed_by":"ask""#),
        "the tool result says allowed_by ask: {session}"
    );
}

/// `n` denies the call: `tool.denied` with `by: "ask"`, and the
/// answer goes on.
#[test]
fn n_denies_the_call_and_the_answer_goes_on() {
    let world = sandbox();
    let server = start_server();
    server.script(echo_call(r#"{"command":"echo asked"}"#));
    server.script(text_stream("the answer goes on."));
    let lines = TestLines::new();
    let done = serve_soon(
        a_request(lines.clone(), None, Some("test-model".to_owned()), None),
        world.work.clone(),
        environment(&world, &server),
    );
    lines.feed("ask the tool");
    lines.wait_for("y: allow once", &done);
    lines.feed("n");
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let transcript = lines.transcript();
    assert!(
        transcript.contains("the answer goes on."),
        "the answer goes on after the denial: {transcript:?}"
    );
    let files = session_files(&world);
    let session = std::fs::read_to_string(&files[0]).expect("the session is readable");
    assert!(
        session.contains(r#""kind":"tool.denied""#) && session.contains(r#""by":"ask""#),
        "the denial says by ask: {session}"
    );
    assert!(
        !session.contains(r#""kind":"tool.result""#),
        "nothing of the tool ran: {session}"
    );
    // The model was told the call was denied.
    let second = request_body(&server, 1);
    assert!(
        second.contains("denied"),
        "the denial is in what the model is asked with: {second}"
    );
}

/// `a` allows this exact call for the rest of the session: the same
/// call again in a later run gets no question, and the same tool with
/// other arguments is asked.
#[test]
fn a_remembers_this_exact_call_for_the_rest_of_the_session() {
    let world = sandbox();
    let server = start_server();
    server.script(echo_call(r#"{"command":"echo asked"}"#));
    server.script(text_stream("the first answer."));
    server.script(echo_call(r#"{"command":"echo asked"}"#));
    server.script(text_stream("the second answer."));
    server.script(echo_call(r#"{"command":"echo other"}"#));
    server.script(text_stream("the third answer."));
    let lines = TestLines::new();
    let done = serve_soon(
        a_request(lines.clone(), None, Some("test-model".to_owned()), None),
        world.work.clone(),
        environment(&world, &server),
    );
    lines.feed("first");
    lines.wait_for("y: allow once", &done);
    lines.feed("a");
    lines.wait_for("the first answer.", &done);
    lines.feed("second");
    lines.wait_for("the second answer.", &done);
    let mark = lines.written();
    lines.feed("third");
    lines.wait_after(mark, "y: allow once", &done);
    lines.feed("y");
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let transcript = lines.transcript();
    assert_eq!(
        transcript.matches("y: allow once").count(),
        2,
        "the remembered call was not asked again; the call with other arguments was: {transcript:?}"
    );
    // Both runs of the remembered call ran the tool with allowed_by
    // ask, the second one without a question.
    let files = session_files(&world);
    let allowed: Vec<String> = files
        .iter()
        .map(|path| std::fs::read_to_string(path).expect("the session is readable"))
        .filter(|session| session.contains(r#""kind":"tool.result""#))
        .collect();
    assert_eq!(allowed.len(), 3, "three calls ran the tool: {allowed:?}");
    for session in &allowed {
        assert!(
            session.contains(r#""allowed_by":"ask""#),
            "each ran call was allowed by ask: {session}"
        );
    }
    // The second run asked no question: its session holds no
    // permission.asked. The files are named by run id, so the run is
    // found by what it holds, not by its place in the sort.
    let second = files
        .iter()
        .map(|path| std::fs::read_to_string(path).expect("the session is readable"))
        .find(|session| session.contains(r#""text":"second""#))
        .expect("the second run is saved");
    assert!(
        !second.contains(r#""kind":"permission.asked""#),
        "the remembered call was allowed before the policy was asked: {second}"
    );
}

/// A closed input at a question denies the call, and the question is
/// not left open: the answer goes on, and the session then ends the
/// way a closed input ends it.
#[test]
fn a_closed_input_at_a_question_denies_the_call() {
    let world = sandbox();
    let server = start_server();
    server.script(echo_call(r#"{"command":"echo asked"}"#));
    server.script(text_stream("the answer goes on."));
    let lines = TestLines::new();
    let done = serve_soon(
        a_request(lines.clone(), None, Some("test-model".to_owned()), None),
        world.work.clone(),
        environment(&world, &server),
    );
    lines.feed("ask the tool");
    lines.wait_for("y: allow once", &done);
    lines.close();
    assert_eq!(
        the_code(done),
        0,
        "the closed input ends the session after the run"
    );
    let transcript = lines.transcript();
    assert!(
        transcript.contains("the answer goes on."),
        "the run went on after the denial: {transcript:?}"
    );
    let files = session_files(&world);
    let session = std::fs::read_to_string(&files[0]).expect("the session is readable");
    assert!(
        session.contains(r#""kind":"tool.denied""#),
        "the closed input denied the call: {session}"
    );
}

/// A stop while a question is open denies the call, nothing of the
/// tool runs, the run ends `stopped`, and the next line is read at
/// the prompt line: a line typed after the run has ended is the next
/// prompt, and no line is lost (question 57).
#[test]
fn a_stop_while_a_question_is_open_denies_the_call_and_ends_the_run_stopped() {
    let world = sandbox();
    let server = start_server();
    server.script(echo_call(r#"{"command":"echo asked"}"#));
    server.script(text_stream("after the stop."));
    let lines = TestLines::new();
    let (stop, stop_in) = tokio::sync::mpsc::unbounded_channel::<()>();
    let request = a_request(
        lines.clone(),
        Some(stop_in),
        Some("test-model".to_owned()),
        None,
    );
    let done = serve_soon(request, world.work.clone(), environment(&world, &server));
    lines.feed("ask the tool");
    lines.wait_for("y: allow once", &done);
    // The stop, the way the watcher delivers one.
    stop.send(()).expect("the stop feed is open");
    // The run ends `stopped`, with the question denied and nothing of
    // the tool run. The read the abandoned question left armed holds
    // the session's own lines behind it until a line comes, so the
    // run's end is watched in its session file before the next line
    // is typed.
    let deadline = Instant::now() + BOUND;
    loop {
        let stopped = session_files(&world)
            .iter()
            .map(|path| std::fs::read_to_string(path).expect("the session is readable"))
            .find(|session| session.contains(r#""status":"stopped""#));
        if let Some(stopped) = stopped {
            assert!(
                stopped.contains(r#""kind":"tool.denied""#) && stopped.contains(r#""by":"ask""#),
                "the question was denied by ask: {stopped}"
            );
            assert!(
                !stopped.contains(r#""kind":"tool.result""#),
                "nothing of the tool ran: {stopped}"
            );
            assert_eq!(
                stopped.matches(r#""kind":"run.started""#).count(),
                1,
                "one run, the stopped one, saved on its own"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the run never ended stopped: {:?}",
            session_files(&world)
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // A line typed after the run has ended is the next prompt, and
    // the session's own lines go out with it.
    lines.feed("next");
    lines.wait_for("the run was stopped.", &done);
    lines.wait_for("after the stop.", &done);
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let transcript = lines.transcript();
    assert!(
        transcript.contains("after the stop."),
        "the typed line became the next prompt: {transcript:?}"
    );
    let files = session_files(&world);
    assert_eq!(files.len(), 2, "the stopped run and the one after it");
}

/// `/new` forgets what `a` remembered: the same call that ran without
/// a question before `/new` is asked again after it (question 72).
#[test]
fn new_forgets_the_calls_a_remembered() {
    let world = sandbox();
    let server = start_server();
    server.script(echo_call(r#"{"command":"echo asked"}"#));
    server.script(text_stream("the first answer."));
    server.script(echo_call(r#"{"command":"echo asked"}"#));
    server.script(text_stream("the second answer."));
    server.script(echo_call(r#"{"command":"echo asked"}"#));
    server.script(text_stream("the third answer."));
    let lines = TestLines::new();
    let done = serve_soon(
        a_request(lines.clone(), None, Some("test-model".to_owned()), None),
        world.work.clone(),
        environment(&world, &server),
    );
    lines.feed("first");
    lines.wait_for("y: allow once", &done);
    lines.feed("a");
    lines.wait_for("the first answer.", &done);
    // The same call in a later run: no question the second time.
    lines.feed("second");
    lines.wait_for("the second answer.", &done);
    // After `/new`, the same call is asked again, and `y` lets it run.
    let mark = lines.written();
    lines.feed("/new");
    lines.feed("third");
    lines.wait_after(mark, "y: allow once", &done);
    lines.feed("y");
    lines.wait_after(mark, "the third answer.", &done);
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let transcript = lines.transcript();
    assert_eq!(
        transcript.matches("y: allow once").count(),
        2,
        "the call was remembered until /new, and asked again after it: {transcript:?}"
    );
    // The question after `/new` is the one for the third prompt: the
    // second run's session holds no permission.asked.
    let files = session_files(&world);
    let second = files
        .iter()
        .map(|path| std::fs::read_to_string(path).expect("the session is readable"))
        .find(|session| session.contains(r#""text":"second""#))
        .expect("the second run is saved");
    assert!(
        !second.contains(r#""kind":"permission.asked""#),
        "the remembered call was not asked before /new: {second}"
    );
    let third = files
        .iter()
        .map(|path| std::fs::read_to_string(path).expect("the session is readable"))
        .find(|session| session.contains(r#""text":"third""#))
        .expect("the third run is saved");
    assert!(
        third.contains(r#""kind":"permission.asked""#),
        "after /new the same call is asked: {third}"
    );
}

/// A stop asked while the model holds its answer: the run ends
/// `stopped`, the session says so in one line, and the next line is
/// read at the prompt line.
#[test]
fn a_stop_while_the_model_holds_its_answer_ends_the_run_stopped() {
    let world = sandbox();
    let server = start_server();
    // The model holds its answer: nothing is written until long after
    // the test has stopped the run, so a stalled machine cannot let
    // the answer arrive before the stop does.
    server.script(ScriptedResponse {
        before: Duration::from_secs(600),
        abort: false,
        status: 200,
        headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
        body: vec![Piece {
            delay: Duration::ZERO,
            bytes: b"data: {\"choices\":[{\"delta\":{\"content\":\"late\"}}]}\n\n".to_vec(),
        }],
    });
    let lines = TestLines::new();
    let (stop, stop_in) = tokio::sync::mpsc::unbounded_channel::<()>();
    let request = a_request(
        lines.clone(),
        Some(stop_in),
        Some("test-model".to_owned()),
        None,
    );
    let done = serve_soon(request, world.work.clone(), environment(&world, &server));
    lines.feed("say something");
    // The stop goes when the server has the request, so the run is
    // waiting on the model when it comes.
    let deadline = Instant::now() + BOUND;
    while server.requests().is_empty() {
        assert!(Instant::now() < deadline, "the model never got the request");
        std::thread::sleep(Duration::from_millis(20));
    }
    stop.send(()).expect("the stop feed is open");
    lines.wait_for("the run was stopped.", &done);
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let files = session_files(&world);
    let stopped = std::fs::read_to_string(&files[0]).expect("the session is readable");
    assert!(
        stopped.contains(r#""status":"stopped""#),
        "the run ended stopped: {stopped}"
    );
}

/// Writes the fake MCP server into the sandbox, in its `hang` mode, and
/// names it in the `omatik.toml` of the sandbox's working directory.
/// The table is appended to the text the file holds, and it has to be
/// there before the session starts: the agent put together before the
/// banner puts the servers together. The table is written with the toml
/// crate, the way the run tests write theirs, because a path spelled
/// with Rust's `{:?}` escapes what TOML does not read. The log the
/// script appends to is handed back.
#[cfg(feature = "mcp")]
fn write_a_hanging_server(world: &Sandbox) -> PathBuf {
    let script = world.work.join("fake-mcp.sh");
    std::fs::write(&script, omatik_mcp::testing::script_text()).expect("the MCP script is written");
    let log = world.work.join("mcp-requests.log");
    let mut mcp = toml::Table::new();
    let mut server_table = toml::Table::new();
    server_table.insert("name".into(), "docs".into());
    server_table.insert("command".into(), "/bin/sh".into());
    server_table.insert(
        "args".into(),
        toml::Value::Array(vec![
            script.display().to_string().into(),
            log.display().to_string().into(),
            "hang".into(),
        ]),
    );
    mcp.insert(
        "servers".into(),
        toml::Value::Array(vec![server_table.into()]),
    );
    let mut root = toml::Table::new();
    root.insert("mcp".into(), mcp.into());
    let mut file_text = std::fs::read_to_string(world.work.join("omatik.toml")).unwrap_or_default();
    file_text.push('\n');
    file_text.push_str(&toml::to_string(&root).expect("the server table serializes"));
    std::fs::write(world.work.join("omatik.toml"), file_text)
        .expect("the sandbox's omatik.toml is written");
    log
}

/// The process ids in the log of the fake server's `hang` mode: the
/// script's own and its sleeper's, two for each time the script is
/// started. The requests it logs beside them are no process ids, and
/// are passed over.
#[cfg(feature = "mcp")]
fn pids_in(log: &Path) -> Vec<i32> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

/// Waits, with a bound, until the log of the `hang` mode holds `count`
/// process ids, and hands back every one it holds then.
#[cfg(feature = "mcp")]
fn wait_for_pids(log: &Path, count: usize) -> Vec<i32> {
    let started = Instant::now();
    loop {
        let pids = pids_in(log);
        if pids.len() >= count {
            return pids;
        }
        assert!(
            Instant::now() < started + Duration::from_secs(15),
            "{count} process ids were never written"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A stop while a server is still starting ends the run `stopped`
/// within a bound of its own (question 78), not after the handshake's
/// whole limit. The fake server is in its `hang` mode; the prompt is
/// the first one, whose run uses the agent put together before the
/// banner, so the flag the stop has to reach is that agent's own.
///
/// A build that knows the servers: the light build ignores the table,
/// no server starts, and the stop would have nothing to end.
#[cfg(feature = "mcp")]
#[test]
fn a_stop_while_a_server_is_starting_ends_the_run_stopped() {
    let world = sandbox();
    let server = start_server();
    // The model holds its answer long past the test's end: the only
    // wait a stop has to end is the server's start.
    server.script(ScriptedResponse {
        before: Duration::from_secs(600),
        abort: false,
        status: 200,
        headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
        body: vec![Piece {
            delay: Duration::ZERO,
            bytes: b"data: {\"choices\":[{\"delta\":{\"content\":\"late\"}}]}\n\n".to_vec(),
        }],
    });
    let log = write_a_hanging_server(&world);

    let lines = TestLines::new();
    let (stop, stop_in) = tokio::sync::mpsc::unbounded_channel::<()>();
    let request = a_request(
        lines.clone(),
        Some(stop_in),
        Some("test-model".to_owned()),
        None,
    );
    let done = serve_soon(request, world.work.clone(), environment(&world, &server));
    lines.feed("say something");

    // The script's own id and the sleeper's, as `hang` writes them:
    // the stop goes once they are there, and the two are what the
    // gone check below looks at.
    let pids = wait_for_pids(&log, 2);
    let pids = (
        pids.first().copied().expect("the script's id"),
        pids.get(1).copied().expect("the sleeper's id"),
    );
    // Guards on both, so a red run leaves nothing behind.
    let _cleanup = harness::KillOnDrop(vec![pids.0, pids.1]);

    // The stop, one and a half seconds after the ids are in the log.
    std::thread::sleep(Duration::from_millis(1500));
    stop.send(()).expect("the stop feed is open");

    // "the run was stopped." within five seconds of the stop: the
    // wait the stop ends is the server's start, not the handshake's
    // whole limit. This is `wait_for` with a bound of its own.
    let started = Instant::now();
    while !lines.transcript().contains("the run was stopped.") {
        if let Ok(result) = done.try_recv() {
            panic!(
                "the session ended without ever writing the line: {result:?}; {:?}",
                lines.transcript()
            );
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the session did not say the run was stopped within the bound: {:?}; {:?}",
            started.elapsed(),
            lines.transcript()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // Both processes are gone: the run's end killed the group. The
    // session's own runtime lives while the session is at its
    // prompt, so the child the piece spawned is reaped there.
    let started = Instant::now();
    loop {
        let script_alive = harness::a_process_is_alive(pids.0);
        let sleeper_alive = harness::a_process_is_alive(pids.1);
        if !script_alive && !sleeper_alive {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "a process is still there: script {} alive: {}, sleeper {} alive: {}, after {:?}",
            pids.0,
            script_alive,
            pids.1,
            sleeper_alive,
            started.elapsed()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let files = session_files(&world);
    let stopped = std::fs::read_to_string(&files[0]).expect("the session is readable");
    assert!(
        stopped.contains(r#""status":"stopped""#),
        "the run ended stopped: {stopped}"
    );
}

/// A stop of a run of a later prompt ends that run too: the later
/// prompt puts an agent together again, with a cancel flag of its own,
/// and the stop has to reach that one and not the first run's. The
/// first run is stopped as in the test above, and the session is back
/// at its prompt. A second line starts a second run, whose server is
/// starting again; a second stop ends that run too, and no process of
/// the fake server is left: neither of the first pair nor of the
/// second.
///
/// Nothing is waited for by a fixed time:
///
/// - Before the second line is fed, the transcript is waited for to
///   hold "the run was stopped." and then the prompt `> ` after it,
///   both written after the first stop: the session has said that the
///   first run ended, and is reading its next line.
/// - Before the second stop, the log is waited for to hold four
///   process ids: the second run has started its server, so the run is
///   going, and its own flag is the one a stop reaches.
/// - After the second stop, the transcript is waited for again for the
///   same two pieces, within five seconds.
///
/// A build that knows the servers: the light build ignores the table,
/// no server starts, and the stops would have nothing to end.
#[cfg(feature = "mcp")]
#[test]
fn a_stop_of_a_run_of_a_later_prompt_ends_that_run_too() {
    let world = sandbox();
    let server = start_server();
    // The model holds its answer long past the test's end, for either
    // run: the only wait a stop has to end is its server's start.
    for _ in 0..2 {
        server.script(ScriptedResponse {
            before: Duration::from_secs(600),
            abort: false,
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: vec![Piece {
                delay: Duration::ZERO,
                bytes: b"data: {\"choices\":[{\"delta\":{\"content\":\"late\"}}]}\n\n".to_vec(),
            }],
        });
    }
    let log = write_a_hanging_server(&world);

    let lines = TestLines::new();
    let (stop, stop_in) = tokio::sync::mpsc::unbounded_channel::<()>();
    let request = a_request(
        lines.clone(),
        Some(stop_in),
        Some("test-model".to_owned()),
        None,
    );
    let done = serve_soon(request, world.work.clone(), environment(&world, &server));

    // The first run, stopped as in the test above.
    lines.feed("say something");
    let pids = wait_for_pids(&log, 2);
    let first = (
        pids.first().copied().expect("the script's id"),
        pids.get(1).copied().expect("the sleeper's id"),
    );
    // A guard on every process, made as its id is read and before any
    // assert that can fail: whatever fails, they end.
    let mut ends_them = harness::KillOnDrop(vec![first.0, first.1]);
    let mark = lines.written();
    stop.send(()).expect("the stop feed is open");
    // The session says the first run ended, and is back at its prompt.
    let back_at_the_prompt = "the run was stopped.\n> ";
    lines.wait_after_within(mark, back_at_the_prompt, Duration::from_secs(5), &done);

    // The second run: a new agent with a flag of its own, and its
    // server starting again.
    lines.feed("say something else");
    let pids = wait_for_pids(&log, 4);
    let second = (
        pids.get(2).copied().expect("the second script's id"),
        pids.get(3).copied().expect("the second sleeper's id"),
    );
    ends_them.0.extend([second.0, second.1]);
    let mark = lines.written();
    stop.send(()).expect("the stop feed is open");
    lines.wait_after_within(mark, back_at_the_prompt, Duration::from_secs(5), &done);

    // No process of the fake server is left: the two ends killed the
    // two groups. The session's own runtime lives while the session is
    // at its prompt, so the children the piece spawned are reaped there.
    let started = Instant::now();
    loop {
        let left: Vec<i32> = [first.0, first.1, second.0, second.1]
            .into_iter()
            .filter(|pid| harness::a_process_is_alive(*pid))
            .collect();
        if left.is_empty() {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "a process is still there: {left:?}, after {:?}",
            started.elapsed()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let files = session_files(&world);
    assert_eq!(files.len(), 2, "a session file for each of the two runs");
    for file in &files {
        let stopped = std::fs::read_to_string(file).expect("the session is readable");
        assert!(
            stopped.contains(r#""status":"stopped""#),
            "the run ended stopped: {stopped}"
        );
    }
}

/// A stop with no run going ends the session with 130.
#[test]
fn a_stop_with_no_run_going_ends_the_session_with_130() {
    let world = sandbox();
    let server = start_server();
    let lines = TestLines::new();
    let (stop, stop_in) = tokio::sync::mpsc::unbounded_channel::<()>();
    let request = a_request(
        lines.clone(),
        Some(stop_in),
        Some("test-model".to_owned()),
        None,
    );
    let done = serve_soon(request, world.work.clone(), environment(&world, &server));
    // The session is at its prompt line: the banner and the prompt
    // are written.
    lines.wait_for("> ", &done);
    stop.send(()).expect("the stop feed is open");
    assert_eq!(
        the_code(done),
        130,
        "a stop at the prompt line ends the session"
    );
}

/// The prompt after a stopped run starts a run resumed from it.
#[test]
fn the_prompt_after_a_stopped_run_starts_a_run_resumed_from_it() {
    let world = sandbox();
    let server = start_server();
    server.script(ScriptedResponse {
        before: Duration::from_secs(600),
        abort: false,
        status: 200,
        headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
        body: vec![Piece {
            delay: Duration::ZERO,
            bytes: b"data: {\"choices\":[{\"delta\":{\"content\":\"late\"}}]}\n\n".to_vec(),
        }],
    });
    server.script(text_stream("the answer after the stop."));
    let lines = TestLines::new();
    let (stop, stop_in) = tokio::sync::mpsc::unbounded_channel::<()>();
    let request = a_request(
        lines.clone(),
        Some(stop_in),
        Some("test-model".to_owned()),
        None,
    );
    let done = serve_soon(request, world.work.clone(), environment(&world, &server));
    lines.feed("say something");
    let deadline = Instant::now() + BOUND;
    while server.requests().is_empty() {
        assert!(Instant::now() < deadline, "the model never got the request");
        std::thread::sleep(Duration::from_millis(20));
    }
    stop.send(()).expect("the stop feed is open");
    lines.wait_for("the run was stopped.", &done);
    // The next prompt goes on from the stopped run.
    lines.feed("say something else");
    lines.wait_for("the answer after the stop.", &done);
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let files = session_files(&world);
    assert_eq!(files.len(), 2, "the stopped run and the one after it");
    // The run after the stop names the stopped one in its `resumed`.
    let chain: Vec<Option<String>> = files
        .iter()
        .map(|path| resumed_of(path).expect("every run starts"))
        .collect();
    assert_eq!(
        chain.iter().filter(|one| one.is_none()).count(),
        1,
        "one run begins from nothing: {chain:?}"
    );
    assert_eq!(
        chain.iter().filter(|one| one.is_some()).count(),
        1,
        "the run after the stop resumes: {chain:?}"
    );
    // The model is asked with what the stopped run had.
    let second = request_body(&server, 1);
    assert!(
        second.contains("say something"),
        "the conversation of the stopped run is in the request: {second}"
    );
}

/// The policy file with both prices set, in the working directory the
/// session reads it from.
fn with_prices(world: &Sandbox) {
    std::fs::write(
        world.work.join("omatik.toml"),
        "input_price = \"0.15\"\noutput_price = \"0.60\"\n",
    )
    .expect("the policy file is written");
}

/// `/usage` after two runs gives the sum of both, in tokens and in
/// cost at the prices of `omatik.toml`; after `/new` it starts again
/// at zero.
#[test]
fn usage_shows_the_tokens_and_the_cost_of_the_session_so_far() {
    let world = sandbox();
    with_prices(&world);
    let server = start_server();
    server.script(text_stream("the first answer."));
    server.script(text_stream("the second answer."));
    let lines = TestLines::new();
    let done = serve_soon(
        a_request(lines.clone(), None, Some("test-model".to_owned()), None),
        world.work.clone(),
        environment(&world, &server),
    );
    lines.feed("first");
    lines.feed("second");
    lines.feed("/usage");
    lines.wait_for("tokens this session: in 2608, out 300", &done);
    lines.feed("/new");
    lines.feed("/usage");
    lines.wait_for("tokens this session: in 0, out 0", &done);
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let transcript = lines.transcript();
    assert!(
        transcript.contains("tokens this session: in 2608, out 300, cost $0.000572"),
        "the tokens and the cost of two runs at the prices: {transcript:?}"
    );
    // After `/new` it starts again at zero: the tokens alone, and no
    // cost after them.
    assert!(
        transcript.contains("tokens this session: in 0, out 0\n"),
        "after /new the usage starts again at zero: {transcript:?}"
    );
}

/// With no price set, `/usage` shows the tokens and no cost.
#[test]
fn usage_with_no_price_shows_the_tokens_and_no_cost() {
    let world = sandbox();
    let server = start_server();
    server.script(text_stream("the first answer."));
    server.script(text_stream("the second answer."));
    let lines = TestLines::new();
    let done = serve_soon(
        a_request(lines.clone(), None, Some("test-model".to_owned()), None),
        world.work.clone(),
        environment(&world, &server),
    );
    lines.feed("first");
    lines.feed("second");
    lines.feed("/usage");
    lines.wait_for("tokens this session: in 2608, out 300", &done);
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let transcript = lines.transcript();
    assert!(
        transcript.contains("tokens this session: in 2608, out 300\n"),
        "the tokens of two runs: {transcript:?}"
    );
    assert!(
        !transcript.contains("cost"),
        "no cost is shown when no price is set: {transcript:?}"
    );
}

/// With colors off, no escape sequence is in anything written.
#[test]
fn with_colors_off_no_escape_sequence_is_written() {
    let world = sandbox();
    let server = start_server();
    server.script(text_stream("All done."));
    let lines = TestLines::new();
    let done = serve_soon(
        a_request(lines.clone(), None, Some("test-model".to_owned()), None),
        world.work.clone(),
        environment(&world, &server),
    );
    lines.feed("say something");
    lines.wait_for("All done.", &done);
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let transcript = lines.transcript();
    assert!(
        !transcript.contains('\u{1b}'),
        "no escape sequence is written with colors off: {transcript:?}"
    );
}

/// With colors on, every escape sequence written is one of the
/// session's own: the prompt's bold, the question's yellow, a failed
/// run's red, and the reset. The run here fails, so the red line is
/// in what is written.
#[test]
fn with_colors_on_every_escape_sequence_is_one_of_the_session_s_own() {
    const SESSION_S_ESCAPES: [&str; 4] = ["\u{1b}[1m", "\u{1b}[33m", "\u{1b}[31m", "\u{1b}[0m"];
    let world = sandbox();
    let server = start_server();
    server.script(ScriptedResponse {
        before: Duration::ZERO,
        abort: false,
        status: 500,
        headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
        body: Vec::new(),
    });
    server.script(ScriptedResponse {
        before: Duration::ZERO,
        abort: false,
        status: 500,
        headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
        body: Vec::new(),
    });
    server.script(ScriptedResponse {
        before: Duration::ZERO,
        abort: false,
        status: 500,
        headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
        body: Vec::new(),
    });
    // The model's own escape comes too: with the flag of the stream
    // the lines go to off, it reaches the transcript as it came.
    server.script(text_stream("after the failure. a\u{1b}9b"));
    let lines = TestLines::new();
    let request = ChatRequest {
        lines: Box::new(lines.clone()),
        out_is_terminal: false,
        err_is_terminal: false,
        colors: true,
        flags: Flags {
            model: Some("test-model".to_owned()),
            ..Default::default()
        },
        resume: None,
        continue_latest: false,
        stop: None,
    };
    let done = serve_soon(request, world.work.clone(), environment(&world, &server));
    lines.feed("say something");
    lines.feed("say something else");
    lines.wait_for("after the failure.", &done);
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let transcript = lines.transcript();
    assert!(
        transcript.contains("a\u{1b}9b"),
        "the model's escape reaches the lines as it came: {transcript:?}"
    );
    // Every color escape in what is written is one of the session's
    // own: the walk takes only the well-formed ones, so the model's
    // raw escape is not mistaken for one.
    let mut escapes = Vec::new();
    let mut rest = transcript.as_str();
    while let Some(position) = rest.find('\u{1b}') {
        let tail = &rest[position..];
        let well_formed = tail[1..]
            .strip_prefix('[')
            .and_then(|after_bracket| {
                let digits = after_bracket
                    .bytes()
                    .take_while(|byte| byte.is_ascii_digit())
                    .count();
                if digits > 0 && after_bracket[digits..].starts_with('m') {
                    Some(1 + 1 + digits + 1)
                } else {
                    None
                }
            })
            .map(|length| &tail[..length]);
        match well_formed {
            Some(escape) => {
                escapes.push(escape.to_owned());
                rest = &tail[escape.len()..];
            }
            // The model's own: it passes as it came.
            None => rest = &tail[1..],
        }
    }
    for escape in &escapes {
        assert!(
            SESSION_S_ESCAPES.contains(&escape.as_str()),
            "an escape sequence the session does not own: {escape:?} in {transcript:?}"
        );
    }
    assert!(
        escapes.contains(&"\u{1b}[1m".to_owned()),
        "the prompt is bold: {transcript:?}"
    );
    assert!(
        escapes.contains(&"\u{1b}[31m".to_owned()),
        "the failure line is red: {transcript:?}"
    );
    assert!(
        escapes.contains(&"\u{1b}[0m".to_owned()),
        "every color is reset: {transcript:?}"
    );
}

/// The warnings of the policy file are written once, on standard
/// error, before the banner, the way `run` writes them.
///
/// The light build is the one build with a warning to write: a build
/// that knows the servers reads the table and warns of nothing. `just
/// check` runs the default build and all features, so this test runs
/// only by hand, with `--no-default-features`.
#[cfg(not(feature = "mcp"))]
#[test]
fn the_warnings_of_the_policy_file_are_written_once_on_standard_error() {
    let world = sandbox();
    std::fs::write(world.work.join("omatik.toml"), "[mcp]\n").expect("the policy file is written");
    let outcome = harness::run_binary(
        &["chat", "--model", "test-model"],
        &[],
        &world.work,
        &world.home,
        b"/quit\n",
    );
    assert_eq!(outcome.code, 0, "the session ends");
    let stderr = String::from_utf8_lossy(&outcome.stderr);
    assert_eq!(
        stderr.matches("the mcp table is ignored").count(),
        1,
        "the warning is written once: {stderr}"
    );
    let stdout = String::from_utf8_lossy(&outcome.stdout);
    assert!(
        stdout.starts_with("omatik chat. Type /help for the commands."),
        "the banner opens the session on the lines: {stdout:?}"
    );
}

/// In a build that knows the servers, a `[mcp]` table in the policy
/// file is known and gives no warning: the session's standard error
/// names no mcp table, and the banner opens the session as usual.
#[cfg(feature = "mcp")]
#[test]
fn an_mcp_table_in_chat_gives_no_warning() {
    let world = sandbox();
    std::fs::write(world.work.join("omatik.toml"), "[mcp]\n").expect("the policy file is written");
    let outcome = harness::run_binary(
        &["chat", "--model", "test-model"],
        &[],
        &world.work,
        &world.home,
        b"/quit\n",
    );
    assert_eq!(outcome.code, 0, "the session ends");
    let stderr = String::from_utf8_lossy(&outcome.stderr);
    assert!(
        !stderr.contains("mcp table"),
        "no line names the mcp table: {stderr}"
    );
    let stdout = String::from_utf8_lossy(&outcome.stdout);
    assert!(
        stdout.starts_with("omatik chat. Type /help for the commands."),
        "the banner opens the session on the lines: {stdout:?}"
    );
}

/// The question line is masked like the events are: a secret in an
/// argument does not reach the question a person judges.
#[test]
fn the_question_line_is_masked() {
    let world = sandbox();
    let server = start_server();
    server.script(echo_call(r#"{"command":"echo a-key-that-is-not-real"}"#));
    server.script(text_stream("the answer goes on."));
    let lines = TestLines::new();
    let done = serve_soon(
        a_request(lines.clone(), None, Some("test-model".to_owned()), None),
        world.work.clone(),
        environment(&world, &server),
    );
    lines.feed("ask the tool");
    lines.wait_for("y: allow once", &done);
    lines.feed("y");
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let transcript = lines.transcript();
    assert!(
        transcript.contains("? shell: echo ***\n"),
        "the question shows the masked arguments: {transcript:?}"
    );
    assert!(
        !transcript.contains("a-key-that-is-not-real"),
        "the secret is nowhere in what is written: {transcript:?}"
    );
}

/// Another word at a question asks again: the question is written
/// again, whole, and the run still waits for its answer.
#[test]
fn another_word_at_a_question_asks_again() {
    let world = sandbox();
    let server = start_server();
    server.script(echo_call(r#"{"command":"echo asked"}"#));
    server.script(text_stream("the answer goes on."));
    let lines = TestLines::new();
    let done = serve_soon(
        a_request(lines.clone(), None, Some("test-model".to_owned()), None),
        world.work.clone(),
        environment(&world, &server),
    );
    lines.feed("ask the tool");
    lines.wait_for("y: allow once", &done);
    let mark = lines.written();
    lines.feed("maybe");
    lines.wait_after(
        mark,
        "? shell: echo asked\n  y: allow once   n: deny   a: allow this same call for the rest of the session\n",
        &done,
    );
    lines.feed("y");
    lines.wait_for("the answer goes on.", &done);
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    assert_eq!(
        server.requests().len(),
        2,
        "the call and the turn after it asked the model"
    );
}

/// A run at its turn limit says so: one line of the session's own on
/// why the answer ended, and the run is back at the prompt line.
#[test]
fn a_run_at_its_turn_limit_says_so() {
    let world = sandbox();
    let server = start_server();
    server.script(harness::tool_call_stream(
        "call_1",
        "read_file",
        r#"{"path":"notes.txt"}"#,
    ));
    let lines = TestLines::new();
    let mut request = a_request(lines.clone(), None, Some("test-model".to_owned()), None);
    request.flags.max_turns = Some(1);
    let done = serve_soon(request, world.work.clone(), environment(&world, &server));
    lines.feed("read the notes");
    lines.wait_for("the run reached its turn limit.", &done);
    lines.feed("/quit");
    assert_eq!(the_code(done), 0, "the session ends");
    let files = session_files(&world);
    let session = std::fs::read_to_string(&files[0]).expect("the session is readable");
    assert!(
        session.contains(r#""status":"limit""#),
        "the run ended at the limit: {session}"
    );
}

/// `--policy` is the session's policy file: a call the rules allow
/// runs with no question, and its `tool.result` says who allowed it.
#[test]
fn the_policy_flag_names_the_rules_the_session_runs_by() {
    let world = sandbox();
    let policy = world.root().join("the-rules.toml");
    std::fs::write(
        &policy,
        "[[rules]]\ntool = \"shell\"\ncommand = \"echo asked*\"\ndecision = \"allow\"\n",
    )
    .expect("the policy file is written");
    let server = start_server();
    server.script(echo_call(r#"{"command":"echo asked"}"#));
    server.script(text_stream("the answer goes on."));
    let policy_text = policy.display().to_string();
    let outcome = harness::run_binary(
        &[
            "chat",
            "--model",
            "test-model",
            "--policy",
            &policy_text,
            "--base-url",
            &server_url(&server),
        ],
        &[],
        &world.work,
        &world.home,
        b"ask the tool\n/quit\n",
    );
    assert_eq!(outcome.code, 0, "the session ends: {:?}", outcome.stderr);
    let stdout = String::from_utf8_lossy(&outcome.stdout);
    assert!(
        !stdout.contains("y: allow once"),
        "a rule-allowed call is asked no question: {stdout:?}"
    );
    assert!(
        stdout.contains("the answer goes on."),
        "the answer goes on: {stdout:?}"
    );
    let files = session_files(&world);
    let session = std::fs::read_to_string(&files[0]).expect("the session is readable");
    assert!(
        session.contains(r#""allowed_by":"rule""#),
        "the rule allowed the call: {session}"
    );
}

/// A working directory that is a file is a usage error: exit 2, the
/// line on standard error, and nothing on standard output. The
/// policy file is named beside it, so the line is the working
/// directory's own, not the policy read's.
#[test]
fn a_working_directory_that_is_a_file_ends_with_exit_two() {
    let world = sandbox();
    let not_a_directory = world.root().join("a-file");
    std::fs::write(&not_a_directory, "not a directory\n").expect("the file is written");
    let policy = world.root().join("the-rules.toml");
    std::fs::write(&policy, "").expect("the policy file is written");
    let cwd = not_a_directory.display().to_string();
    let policy_text = policy.display().to_string();
    let outcome = harness::run_binary(
        &[
            "chat",
            "--model",
            "test-model",
            "--cwd",
            &cwd,
            "--policy",
            &policy_text,
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );
    assert_eq!(outcome.code, 2, "a usage error ends with exit 2");
    assert!(
        outcome.stdout.is_empty(),
        "nothing is written on the lines: {:?}",
        outcome.stdout
    );
    let stderr = String::from_utf8_lossy(&outcome.stderr);
    assert!(
        stderr.contains(&format!("not a directory: {cwd}")),
        "the line names the path: {stderr}"
    );
}
