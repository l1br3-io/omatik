//! The session's tests, through the public door `main.rs` calls: one
//! function, [`serve`], with the world of the harness and the fake
//! model server, and lines in memory. A session runs on a thread of
//! the test's own and its exit code comes back over a channel with a
//! bound, so a wrong design fails instead of hanging.

mod harness;

use harness::{FakeModelServer, Sandbox, ScriptedResponse, sandbox, start_server, text_stream};
use omatik::chat::{ChatError, ChatRequest, Lines, serve};
use omatik::settings::Flags;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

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

    /// Waits, with a bound, until the transcript holds the piece.
    fn wait_for(&self, piece: &str) {
        let deadline = Instant::now() + BOUND;
        while !self.transcript().contains(piece) {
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
    let failure = transcript
        .split('\n')
        .find(|line| line.starts_with("error: "))
        .expect("the failure is one line on its own");
    assert!(
        !failure.is_empty(),
        "the failure line names the reason: {failure:?}"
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
