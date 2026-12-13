//! The end-to-end tests of `omatik serve`: the real binary, the fake
//! model server, and the TCP client of the serve crate's `testing`
//! feature. The server is started as a child the test's own call gave
//! a pid, the way the `run` tests signal theirs (case 12 of
//! `tests/run.rs`): the interrupt goes to that pid through
//! `/bin/kill`, never to a number found in the text of `ps`.
//!
//! A test's token is one made up for the test, and every process a
//! test starts ends: the server child ends by the interrupt the test
//! sends, and the wrapper [`ServeChild`] kills it if a test leaves it
//! behind, so a failing test leaks nothing.

mod harness;

use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::path::Path;
use std::process::Child;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use harness::{ScriptedResponse, run_binary, sandbox, spawn_binary, start_server};
// The two helpers of the mcp shape's cancel-route test, used by it
// alone, so they are imported only where it exists.
#[cfg(feature = "mcp")]
use harness::{KillOnDrop, a_process_is_alive};
use omatik_serve::tcp::Client;

/// The bound on one wait of these tests: the listening line, a whole
/// stream, a child's end after the interrupt.
const WAIT_BOUND: Duration = Duration::from_secs(30);

/// The token of the tests that carry one: a made-up value, long
/// enough not to be a token anyone would guess.
const TOKEN: &str = "serve-test-token-9f3a1c7e-b2d4-4a68-8f10-e5c7a9b3d210";

/// The model server's address, as `OMATIK_BASE_URL` carries it.
fn server_url(address: SocketAddr) -> String {
    format!("http://{address}/v1")
}

/// The spawned server, kept so that its pid is known and so that a
/// test that leaves it behind (a panic, say) does not leave a server
/// running: dropping the wrapper kills it by the pid the spawn gave.
struct ServeChild {
    child: Child,
}

impl ServeChild {
    /// Starts `omatik serve` in the world, with the environment the
    /// test names on top of the harness's (`OMATIK_HOME`, a literal
    /// `PATH`), and nothing on standard input.
    fn start(args: &[&str], env: &[(String, String)], work: &Path, home: &Path) -> Self {
        let child = spawn_binary(args, env, work, home, b"");
        Self { child }
    }
}

impl Drop for ServeChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

/// The lines the server writes on standard error, read on a thread of
/// the test's own: a read of a pipe has no timeout, so the wait is
/// bounded here, by [`StderrLines::next_within`].
struct StderrLines {
    lines: mpsc::Receiver<String>,
}

impl StderrLines {
    fn start(child: &mut Child) -> Self {
        let stderr = child.stderr.take().expect("standard error is piped");
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            // One line per send: a line arrives when the server
            // prints it, not when its standard error closes.
            let reader = BufReader::new(stderr);
            for line in reader.lines() {
                match line {
                    Ok(line) => {
                        if sender.send(line).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        Self { lines: receiver }
    }

    /// The next line, bounded: none when none came inside the bound,
    /// and none after the server ended and its standard error closed.
    fn next_within(&self) -> Option<String> {
        self.lines.recv_timeout(WAIT_BOUND).ok()
    }

    /// Every line that is still to come, bounded: the server has
    /// ended, so its standard error closes and the channel with it.
    fn drain_within(&self) -> Vec<String> {
        let started = Instant::now();
        let mut lines = Vec::new();
        while let Ok(line) = self.lines.recv_timeout(Duration::from_secs(1)) {
            lines.push(line);
            assert!(
                started.elapsed() < WAIT_BOUND,
                "the server's standard error did not close inside {WAIT_BOUND:?}"
            );
        }
        lines
    }
}

/// The one line about the server itself, and the address it names:
/// `omatik serve listening on <address>`, with the port the system
/// picked when the server was started with port 0.
fn listening_line(lines: &StderrLines) -> SocketAddr {
    let line = lines
        .next_within()
        .expect("the server prints its listening line");
    let address = line
        .strip_prefix("omatik serve listening on ")
        .unwrap_or_else(|| panic!("the first line is the listening line: {line:?}"));
    address
        .parse()
        .unwrap_or_else(|error| panic!("the listening line names an address: {address}: {error}"))
}

/// The client of the tests: connected to the address the server
/// printed, every read bounded.
fn connect_client(address: SocketAddr) -> Client {
    Client::connect(address, WAIT_BOUND).expect("the client connects to the server")
}

/// One event of a stream, whole: its kind and its data. The id is
/// checked as it is read: the ids go up by one, and the check is on
/// the read, not kept.
struct Received {
    event: String,
    data: String,
}

impl Received {
    /// The data as JSON: every event of a run carries one, so a test
    /// that reads a whole event has read a valid one.
    fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.data).unwrap_or_else(|error| {
            panic!("a data line that is not JSON: {:?}: {error}", self.data)
        })
    }
}

/// Reads events from the stream until one of the kind named has been
/// read whole. A line the stream does not speak ends the test, and a
/// quiet server ends it at the bound.
fn read_until_kind(client: &mut Client, kind: &str) -> Vec<Received> {
    let started = Instant::now();
    let mut events = Vec::new();
    let mut last_id = None;
    let mut id = None;
    let mut event = None;
    let mut data = None;
    while let Some(line) = client.body_line().expect("the stream is read") {
        assert!(
            started.elapsed() < WAIT_BOUND,
            "the stream did not bring {kind} inside {WAIT_BOUND:?}"
        );
        if line.is_empty() {
            if let Some(data) = data.take() {
                let whole = event.as_deref() == Some(kind);
                let id = id.take().expect("every event carries an id");
                if let Some(previous) = last_id {
                    assert_eq!(id, previous + 1, "the ids go up by one");
                }
                last_id = Some(id);
                events.push(Received {
                    event: event.take().unwrap_or_default(),
                    data,
                });
                if whole {
                    return events;
                }
            } else {
                id = None;
                event = None;
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("id: ") {
            id = rest.parse::<u64>().ok();
        } else if let Some(rest) = line.strip_prefix("event: ") {
            event = Some(rest.to_owned());
        } else if let Some(rest) = line.strip_prefix("data: ") {
            data = Some(rest.to_owned());
        } else {
            // A keep-alive comment is `:`; anything else is not this
            // stream's speech.
            assert!(
                line.starts_with(':'),
                "a line the stream does not speak: {line:?}"
            );
        }
    }
    panic!("the stream ended before an event of kind {kind}");
}

/// Reads events to the end of the stream: the run is over, and the
/// body with it.
fn read_to_end(client: &mut Client) -> Vec<Received> {
    let started = Instant::now();
    let mut events = Vec::new();
    let mut last_id = None;
    let mut id = None;
    let mut event = None;
    let mut data = None;
    while let Some(line) = client.body_line().expect("the stream is read") {
        assert!(
            started.elapsed() < WAIT_BOUND,
            "the stream did not end inside {WAIT_BOUND:?}"
        );
        if line.is_empty() {
            if let Some(data) = data.take() {
                let id = id.take().expect("every event carries an id");
                if let Some(previous) = last_id {
                    assert_eq!(id, previous + 1, "the ids go up by one");
                }
                last_id = Some(id);
                events.push(Received {
                    event: event.take().unwrap_or_default(),
                    data,
                });
            } else {
                id = None;
                event = None;
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("id: ") {
            id = rest.parse::<u64>().ok();
        } else if let Some(rest) = line.strip_prefix("event: ") {
            event = Some(rest.to_owned());
        } else if let Some(rest) = line.strip_prefix("data: ") {
            data = Some(rest.to_owned());
        } else {
            assert!(
                line.starts_with(':'),
                "a line the stream does not speak: {line:?}"
            );
        }
    }
    events
}

/// Starts a run over HTTP, and hands the stream's head back.
fn start_run(client: &mut Client, token: Option<&str>, body: &str) -> omatik_serve::tcp::Head {
    client
        .request("POST", "/v1/runs", token, Some(body), None)
        .expect("the head of the run is read")
}

/// Sends one answer to a run's question, on a connection of its own:
/// the stream of the run holds its connection until the run is over,
/// so the control request goes on another one.
fn answer_run(
    address: SocketAddr,
    run: &str,
    token: Option<&str>,
    body: &str,
) -> omatik_serve::tcp::Head {
    let mut client = connect_client(address);
    client
        .request(
            "POST",
            &format!("/v1/runs/{run}/answer"),
            token,
            Some(body),
            None,
        )
        .expect("the head of the answer is read")
}

/// Sends the interrupt signal to the server's pid, and waits bounded
/// for it to end. The pid is the one the spawn gave, the way case 12
/// of `tests/run.rs` sends its own child's.
fn interrupt_and_wait(child: &mut Child) -> i32 {
    let pid = child.id().to_string();
    let signal = std::process::Command::new("/bin/kill")
        .args(["-s", "INT", &pid])
        .status()
        .expect("the signal is sent");
    assert!(signal.success(), "the signal was sent to the child");
    let started = Instant::now();
    loop {
        match child.try_wait().expect("the child's status is known") {
            Some(status) => {
                return status
                    .code()
                    .expect("the server ended normally, by its own exit code");
            }
            None => assert!(
                started.elapsed() < WAIT_BOUND,
                "the server did not end after the interrupt"
            ),
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The world of a test that runs the server against the fake model:
/// the sandbox, the server, and the two environment values the runs'
/// settings read the model and its endpoint from. No `omatik.toml` is
/// written: the defaults stand, and a test that wants one writes it
/// into `work`.
struct World {
    sandbox: harness::Sandbox,
    model: harness::FakeModelServer,
    model_env: Vec<(String, String)>,
}

impl World {
    fn start() -> Self {
        let sandbox = sandbox();
        let model = start_server();
        let model_env = vec![
            ("OMATIK_MODEL".to_owned(), "test-model".to_owned()),
            ("OMATIK_BASE_URL".to_owned(), server_url(model.address())),
        ];
        Self {
            sandbox,
            model,
            model_env,
        }
    }

    /// The server on the loopback address with port 0: the system
    /// picks the port, and the listening line names it.
    fn serve(&self, extra_args: &[&str], extra_env: &[(String, String)]) -> ServeChild {
        let mut args = vec!["serve", "--addr", "127.0.0.1:0"];
        args.extend_from_slice(extra_args);
        let mut env = self.model_env.clone();
        env.extend_from_slice(extra_env);
        ServeChild::start(&args, &env, &self.sandbox.work, &self.sandbox.home)
    }
}

/// The listening line is the one line the command ever prints, and it
/// names the address as it was bound: the run started over HTTP
/// completes, an `omatik.toml` that would warn `omatik run` (an
/// `mcp` table) says nothing here, and the server ends with 130 after
/// the interrupt.
#[test]
fn the_listening_line_is_the_one_line_and_names_the_bound_address() {
    let world = World::start();
    // A table the settings warn about: `omatik run` would say the
    // warning on standard error; the serve command says nothing about
    // a run after its listening line.
    std::fs::write(
        world.sandbox.work.join("omatik.toml"),
        "[mcp]\nignored = \"true\"\n",
    )
    .expect("the policy file is written");
    world.model.script(harness::text_stream("All done."));

    let mut child = world.serve(&[], &[]);
    let lines = StderrLines::start(&mut child.child);
    let first = lines
        .next_within()
        .expect("the server prints its listening line");
    let address: SocketAddr = first
        .strip_prefix("omatik serve listening on ")
        .unwrap_or_else(|| panic!("the first line is the listening line: {first:?}"))
        .parse()
        .unwrap_or_else(|error| panic!("the listening line names an address: {first}: {error}"));
    assert_eq!(
        address.ip().to_string(),
        "127.0.0.1",
        "the server listens on the loopback address it was given: {address}"
    );
    assert_ne!(address.port(), 0, "the port the system picked is named");

    let mut client = connect_client(address);
    assert_eq!(
        start_run(&mut client, None, r#"{"prompt":"Say hello."}"#).status(),
        200,
        "the run starts"
    );
    let events = read_until_kind(&mut client, "run.completed");
    let completed = events.last().expect("run.completed is last").json();
    assert_eq!(
        completed.get("status").and_then(serde_json::Value::as_str),
        Some("completed"),
        "the run completed by itself: {completed}"
    );
    assert!(
        read_to_end(&mut client).is_empty(),
        "the stream ended with run.completed"
    );

    assert_eq!(interrupt_and_wait(&mut child.child), 130);
    assert_eq!(
        [first]
            .into_iter()
            .chain(lines.drain_within())
            .collect::<Vec<_>>(),
        vec![format!("omatik serve listening on {address}")],
        "the listening line is the one line on standard error, whole"
    );
}

/// A run started in a directory whose `omatik.toml` does not read is
/// answered 400, and the body of the answer says where and why, and
/// shows neither the key's name on the broken line nor the value a
/// test made up that rides on it.
#[test]
fn a_run_in_a_directory_whose_file_does_not_read_is_400_without_the_file_s_line() {
    let world = World::start();
    std::fs::write(
        world.sandbox.work.join("omatik.toml"),
        "api_key = \"fake-key-with-no-end\n",
    )
    .expect("the policy file is written");
    let mut child = world.serve(&[], &[]);
    let lines = StderrLines::start(&mut child.child);
    let address = listening_line(&lines);

    let mut client = connect_client(address);
    let head = start_run(&mut client, None, r#"{"prompt":"Say hello."}"#);
    assert_eq!(head.status(), 400, "a file that does not read is a refusal");
    let body = String::from_utf8(client.body_bytes().expect("the body is read"))
        .expect("the body is text");
    assert!(body.contains("error"), "the body names the mistake: {body}");
    assert!(
        body.contains("TOML parse error at line 1, column"),
        "the body names the line and the column: {body}"
    );
    assert!(
        !body.contains("api_key") && !body.contains("fake-key-with-no-end"),
        "neither the key's name nor its value is shown: {body}"
    );

    interrupt_and_wait(&mut child.child);
}

/// A run over HTTP streams whole to its end, one server-sent event
/// per happening: the run's id names it in every event, and the same
/// run is in the store, the way a client that keeps nothing of the
/// stream but the id can still ask what happened.
#[test]
fn a_run_over_http_streams_whole_to_its_end() {
    let world = World::start();
    world.model.script(harness::text_stream("All done."));
    let mut child = world.serve(&[], &[]);
    let lines = StderrLines::start(&mut child.child);
    let address = listening_line(&lines);

    let mut client = connect_client(address);
    assert_eq!(
        start_run(&mut client, None, r#"{"prompt":"Say hello."}"#).status(),
        200
    );
    let events = read_until_kind(&mut client, "run.completed");
    let run = events
        .first()
        .expect("run.started is first")
        .json()
        .get("run")
        .and_then(serde_json::Value::as_str)
        .expect("run.started names the run")
        .to_owned();
    for event in &events {
        assert_eq!(
            event.json().get("run").and_then(serde_json::Value::as_str),
            Some(run.as_str()),
            "every event names the run: {}",
            event.event
        );
    }
    let kinds: Vec<&str> = events.iter().map(|event| event.event.as_str()).collect();
    assert!(
        kinds.contains(&"message.completed"),
        "the model's answer came whole: {kinds:?}"
    );

    // The stored events hold the same run: the reading route answers
    // with what the stream carried.
    let mut stored_client = connect_client(address);
    stored_client
        .request("GET", &format!("/v1/runs/{run}/events"), None, None, None)
        .expect("the head of the stored events is read");
    let stored = String::from_utf8(
        stored_client
            .body_bytes()
            .expect("the stored events are read"),
    )
    .expect("the stored events are text");
    assert!(
        stored.contains("run.started") && stored.contains(&run),
        "the run's events are stored: {stored:?}"
    );

    interrupt_and_wait(&mut child.child);
}

/// A question the run asks is answered over the answer route, on a
/// connection of its own: the model calls for a `shell` command, the
/// defaults ask, the answer allows, and the run goes on to its end.
#[test]
fn a_question_is_answered_over_its_own_connection() {
    let world = World::start();
    world.model.script(harness::tool_call_stream(
        "call_1",
        "shell",
        r#"{"command":"echo hi"}"#,
    ));
    world.model.script(harness::text_stream("Done."));
    let mut child = world.serve(&[], &[]);
    let lines = StderrLines::start(&mut child.child);
    let address = listening_line(&lines);

    let mut client = connect_client(address);
    assert_eq!(
        start_run(&mut client, None, r#"{"prompt":"echo hi for me"}"#).status(),
        200
    );
    let events = read_until_kind(&mut client, "permission.asked");
    let run = events
        .first()
        .expect("run.started is first")
        .json()
        .get("run")
        .and_then(serde_json::Value::as_str)
        .expect("run.started names the run")
        .to_owned();
    let asked = events.last().expect("permission.asked is last").json();
    assert_eq!(
        asked.get("tool").and_then(serde_json::Value::as_str),
        Some("shell"),
        "the call the person is asked about: {asked}"
    );

    let head = answer_run(address, &run, None, r#"{"answer":"allow"}"#);
    assert_eq!(head.status(), 204, "the answer is taken, with no body");

    let rest = read_to_end(&mut client);
    let kinds: Vec<&str> = rest.iter().map(|event| event.event.as_str()).collect();
    assert!(
        kinds.contains(&"permission.answered") && kinds.contains(&"tool.result"),
        "the answer and the tool's output came: {kinds:?}"
    );
    let completed = rest.last().expect("run.completed is last");
    assert_eq!(completed.event, "run.completed");
    assert_eq!(
        completed
            .json()
            .get("status")
            .and_then(serde_json::Value::as_str),
        Some("completed"),
        "the run went on to its end: {kinds:?}"
    );

    interrupt_and_wait(&mut child.child);
}

/// The token: without it a writing route answers 401, with the
/// environment value alone too (the flag beats the environment), and
/// with the flag's token a run starts and completes.
#[test]
fn the_flag_token_beats_the_environment_and_requests_without_it_are_401() {
    let world = World::start();
    world.model.script(harness::text_stream("All done."));
    let mut child = world.serve(
        &["--token", TOKEN],
        &[(
            "OMATIK_SERVE_TOKEN".to_owned(),
            "env-token-not-the-one".to_owned(),
        )],
    );
    let lines = StderrLines::start(&mut child.child);
    let address = listening_line(&lines);

    let mut client = connect_client(address);
    assert_eq!(
        start_run(&mut client, None, r#"{"prompt":"Say hello."}"#).status(),
        401,
        "a run without the token is refused"
    );
    // Each request after a 401 goes on a connection of its own: the
    // 401 is written before the body is read, and the connection
    // ended after it (fix round three).
    let mut client = connect_client(address);
    assert_eq!(
        start_run(
            &mut client,
            Some("env-token-not-the-one"),
            r#"{"prompt":"Say hello."}"#
        )
        .status(),
        401,
        "the environment value is not the token when the flag carries one"
    );
    let mut client = connect_client(address);
    assert_eq!(
        start_run(&mut client, Some(TOKEN), r#"{"prompt":"Say hello."}"#).status(),
        200,
        "the run with the flag's token starts"
    );
    let events = read_until_kind(&mut client, "run.completed");
    assert_eq!(
        events
            .last()
            .expect("run.completed is last")
            .json()
            .get("status")
            .and_then(serde_json::Value::as_str),
        Some("completed"),
        "the run with the token completed"
    );

    interrupt_and_wait(&mut child.child);
}

/// A token of blanks is no token, from the flag or from the
/// environment: the reason is on standard error, and the exit code is
/// 2. Nothing listens.
#[test]
fn a_token_of_blanks_is_refused_with_exit_two() {
    let world = World::start();
    let flag = run_binary(
        &["serve", "--addr", "127.0.0.1:0", "--token", "   "],
        &world.model_env,
        &world.sandbox.work,
        &world.sandbox.home,
        b"",
    );
    assert_eq!(flag.code, 2, "a blank token from the flag is refused");
    assert!(flag.stdout.is_empty(), "nothing on standard output");
    let reason = String::from_utf8_lossy(&flag.stderr);
    assert!(
        reason.contains("token"),
        "the reason names the token: {reason:?}"
    );
    assert!(
        !reason.contains("listening on"),
        "the server never started: {reason:?}"
    );

    let environment = run_binary(
        &["serve", "--addr", "127.0.0.1:0"],
        &[
            ("OMATIK_SERVE_TOKEN".to_owned(), " \t".to_owned()),
            ("OMATIK_MODEL".to_owned(), "test-model".to_owned()),
        ],
        &world.sandbox.work,
        &world.sandbox.home,
        b"",
    );
    assert_eq!(
        environment.code, 2,
        "a blank token from the environment is refused"
    );
    let reason = String::from_utf8_lossy(&environment.stderr);
    assert!(
        reason.contains("token"),
        "the reason names the token: {reason:?}"
    );
}

/// An address others can reach needs a token: `0.0.0.0:0` with none
/// is refused with exit 2 and the reason, before anything listens.
#[test]
fn an_address_others_can_reach_without_a_token_is_refused_with_exit_two() {
    let world = World::start();
    let outcome = run_binary(
        &["serve", "--addr", "0.0.0.0:0"],
        &world.model_env,
        &world.sandbox.work,
        &world.sandbox.home,
        b"",
    );
    assert_eq!(outcome.code, 2, "the refusal to start is a usage error");
    assert!(outcome.stdout.is_empty(), "nothing on standard output");
    let reason = String::from_utf8_lossy(&outcome.stderr);
    assert!(
        !reason.contains("listening on"),
        "the refusal comes before the bind: {reason:?}"
    );
    assert!(!reason.is_empty(), "the reason is on standard error");
}

/// The server starts with no model set anywhere: the listening line
/// comes, and a run is refused with 400 and the reason — the builder
/// refuses before anything of the run begins.
#[test]
fn the_server_starts_with_no_model_and_the_run_is_refused() {
    let world = World::start();
    // The environment holds no model value, and the work directory
    // holds no `omatik.toml`: no model is set anywhere.
    let mut child = ServeChild::start(
        &["serve", "--addr", "127.0.0.1:0"],
        &[],
        &world.sandbox.work,
        &world.sandbox.home,
    );
    let lines = StderrLines::start(&mut child.child);
    let address = listening_line(&lines);

    let mut client = connect_client(address);
    let head = start_run(&mut client, None, r#"{"prompt":"Say hello."}"#);
    assert_eq!(head.status(), 400, "the run is refused");
    let body =
        String::from_utf8_lossy(&client.body_bytes().expect("the reason is read")).to_string();
    assert!(
        body.contains("no model is set"),
        "the builder's refusal is the reason: {body:?}"
    );

    interrupt_and_wait(&mut child.child);
}

/// A first Ctrl-C cancels every run in progress: the stream ends with
/// `run.completed` and status `stopped`, and the command exits 130
/// once the last run has ended.
#[test]
fn a_first_ctrl_c_cancels_the_run_and_the_command_ends_130() {
    let world = World::start();
    // The model holds its answer far past everything this test does:
    // the run is waiting on the model when the signal comes.
    world.model.script(ScriptedResponse {
        before: Duration::from_secs(60),
        abort: false,
        status: 200,
        headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
        body: vec![harness::Piece {
            delay: Duration::ZERO,
            bytes: b"data: {\"choices\":[{\"delta\":{\"content\":\"late\"}}]}\n\n".to_vec(),
        }],
    });
    let mut child = world.serve(&[], &[]);
    let lines = StderrLines::start(&mut child.child);
    let address = listening_line(&lines);

    let mut client = connect_client(address);
    assert_eq!(
        start_run(&mut client, None, r#"{"prompt":"Say hello."}"#).status(),
        200
    );
    read_until_kind(&mut client, "run.started");
    // The signal goes when the model has the request, so the run is
    // in its step when the cancel lands.
    let deadline = Instant::now() + WAIT_BOUND;
    while world.model.requests().is_empty() {
        assert!(Instant::now() < deadline, "the model never got the request");
        std::thread::sleep(Duration::from_millis(20));
    }

    assert_eq!(interrupt_and_wait(&mut child.child), 130);

    let events = read_to_end(&mut client);
    let completed = events
        .last()
        .expect("the stream ends with the run's end")
        .json();
    assert_eq!(
        completed.get("status").and_then(serde_json::Value::as_str),
        Some("stopped"),
        "the run ended stopped: {completed}"
    );
}

/// A second Ctrl-C ends the command at once: the run does not have to
/// end first, and the exit code is still 130.
#[test]
fn a_second_ctrl_c_ends_the_command_at_once() {
    let world = World::start();
    world.model.script(ScriptedResponse {
        before: Duration::from_secs(60),
        abort: false,
        status: 200,
        headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
        body: vec![harness::Piece {
            delay: Duration::ZERO,
            bytes: b"data: {\"choices\":[{\"delta\":{\"content\":\"late\"}}]}\n\n".to_vec(),
        }],
    });
    let mut child = world.serve(&[], &[]);
    let lines = StderrLines::start(&mut child.child);
    let address = listening_line(&lines);

    let mut client = connect_client(address);
    assert_eq!(
        start_run(&mut client, None, r#"{"prompt":"Say hello."}"#).status(),
        200
    );
    read_until_kind(&mut client, "run.started");
    let deadline = Instant::now() + WAIT_BOUND;
    while world.model.requests().is_empty() {
        assert!(Instant::now() < deadline, "the model never got the request");
        std::thread::sleep(Duration::from_millis(20));
    }

    // Two signals, one after the other: the first cancels, the
    // second ends the process at once.
    let pid = child.child.id().to_string();
    for _ in 0..2 {
        let signal = std::process::Command::new("/bin/kill")
            .args(["-s", "INT", &pid])
            .status()
            .expect("the signal is sent");
        assert!(signal.success(), "the signal was sent to the child");
    }
    let started = Instant::now();
    let code = loop {
        match child.child.try_wait().expect("the child's status is known") {
            Some(status) => {
                break status
                    .code()
                    .expect("the server ended normally, by its own exit code");
            }
            None => assert!(
                started.elapsed() < WAIT_BOUND,
                "the server did not end after the second interrupt"
            ),
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(code, 130, "the interrupted command's exit code");
    // The connection ended with the process, mid-stream: the run's
    // events are in its session file, and nothing more comes over the
    // socket. The client is dropped, its half-read stream with it.
    drop(client);
}

/// The server's own token is not in a run's world: the token came
/// from `OMATIK_SERVE_TOKEN`, and a run's `shell` call finds no such
/// variable (`printenv` prints nothing for it), and the token's plain
/// value is nowhere in the stream and nowhere in any session file
/// under the home directory (fix round three).
#[test]
fn the_serve_token_is_not_in_a_runs_environment_or_anything_it_writes() {
    let world = World::start();
    // A made-up value, long enough that the masking would take it.
    let token = "serve-probe-token-0123456789abcdef";
    world.model.script(harness::tool_call_stream(
        "call_1",
        "shell",
        r#"{"command":"printenv OMATIK_SERVE_TOKEN; echo END"}"#,
    ));
    world.model.script(harness::text_stream("Done."));
    let mut child = world.serve(&[], &[("OMATIK_SERVE_TOKEN".to_owned(), token.to_owned())]);
    let lines = StderrLines::start(&mut child.child);
    let address = listening_line(&lines);

    let mut client = connect_client(address);
    assert_eq!(
        start_run(&mut client, Some(token), r#"{"prompt":"print it"}"#).status(),
        200,
        "the run starts with the token"
    );
    let events = read_until_kind(&mut client, "permission.asked");
    let run = events
        .first()
        .expect("run.started is first")
        .json()
        .get("run")
        .and_then(serde_json::Value::as_str)
        .expect("run.started names the run")
        .to_owned();
    // The answer carries the token too: the server asks for it on
    // every route.
    let head = answer_run(address, &run, Some(token), r#"{"answer":"allow"}"#);
    assert_eq!(head.status(), 204, "the answer is taken");
    let rest = read_to_end(&mut client);

    // The tool ran, and its output is the echo line and nothing
    // else: the variable was taken out of the environment the tools
    // get, so `printenv` printed nothing (fix round three).
    let tool_result = rest
        .iter()
        .find(|event| event.event == "tool.result")
        .expect("the shell call ran");
    let result = tool_result.json();
    let output = result
        .get("output")
        .and_then(serde_json::Value::as_str)
        .expect("the tool's output is text");
    let first_line = output
        .lines()
        .next()
        .expect("the tool's output holds its lines");
    assert_eq!(
        first_line, "END",
        "printenv printed nothing: the variable is not in the environment of a tool: {output:?}"
    );

    // The token's plain value is nowhere in the stream.
    let whole: String = events
        .iter()
        .chain(rest.iter())
        .map(|event| event.data.as_str())
        .collect();
    assert!(
        !whole.contains(token),
        "the token's plain value is nowhere in the stream"
    );

    interrupt_and_wait(&mut child.child);

    // And nowhere in any file the test's world holds: the home
    // directory with its session files included.
    let plain = find_the_plain_value(world.sandbox.root(), token);
    assert!(
        plain.is_empty(),
        "the token's plain value is in {:?}",
        plain
    );
}

/// Every file under the directory whose text holds the value, the
/// directories walked down from the root: the world of a test is
/// small, so the walk is bounded by what a test made.
fn find_the_plain_value(root: &Path, token: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let entries = std::fs::read_dir(&directory).expect("the directory is read");
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(text) = std::fs::read_to_string(&path)
                && text.contains(token)
            {
                found.push(path);
            }
        }
    }
    found
}

/// Two runs in progress when the first Ctrl-C comes: both streams end
/// with `run.completed` and status `stopped`, and the command exits
/// 130 once the last has ended — every run, not one of them (fix
/// round three).
#[test]
fn a_first_ctrl_c_cancels_two_runs_and_the_command_ends_130() {
    let world = World::start();
    // Two held answers, one per run: both runs are waiting on the
    // model when the signal comes.
    for _ in 0..2 {
        world.model.script(ScriptedResponse {
            before: Duration::from_secs(60),
            abort: false,
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: vec![harness::Piece {
                delay: Duration::ZERO,
                bytes: b"data: {\"choices\":[{\"delta\":{\"content\":\"late\"}}]}\n\n".to_vec(),
            }],
        });
    }
    let mut child = world.serve(&[], &[]);
    let lines = StderrLines::start(&mut child.child);
    let address = listening_line(&lines);

    let mut first = connect_client(address);
    assert_eq!(
        start_run(&mut first, None, r#"{"prompt":"one"}"#).status(),
        200
    );
    let first_events = read_until_kind(&mut first, "run.started");
    let run_one = first_events
        .first()
        .expect("run.started is first")
        .json()
        .get("run")
        .and_then(serde_json::Value::as_str)
        .expect("run.started names the run")
        .to_owned();
    let mut second = connect_client(address);
    assert_eq!(
        start_run(&mut second, None, r#"{"prompt":"two"}"#).status(),
        200
    );
    let second_events = read_until_kind(&mut second, "run.started");
    let run_two = second_events
        .first()
        .expect("run.started is first")
        .json()
        .get("run")
        .and_then(serde_json::Value::as_str)
        .expect("run.started names the run")
        .to_owned();
    assert_ne!(run_one, run_two, "two runs, each its own");

    // The signal goes when the model has both requests, so both runs
    // are in their steps when the cancel lands.
    let deadline = Instant::now() + WAIT_BOUND;
    while world.model.requests().len() < 2 {
        assert!(
            Instant::now() < deadline,
            "the model never got both requests"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    assert_eq!(interrupt_and_wait(&mut child.child), 130);

    for (name, client, own) in [
        ("the first", &mut first, run_one.as_str()),
        ("the second", &mut second, run_two.as_str()),
    ] {
        let events = read_to_end(client);
        let completed = events
            .last()
            .unwrap_or_else(|| panic!("{name} run's stream ends with its end"));
        assert_eq!(completed.event, "run.completed");
        let body = completed.json();
        assert_eq!(
            body.get("status").and_then(serde_json::Value::as_str),
            Some("stopped"),
            "{name} run ended stopped: {body}"
        );
        assert_eq!(
            body.get("run").and_then(serde_json::Value::as_str),
            Some(own),
            "{name} run's own end"
        );
    }
}

/// Question 78, over HTTP: the cancel route ends a run whose server
/// is still starting. The model holds its answer, the fake server is
/// in its `hang` mode, and `POST /v1/runs/<run id>/cancel` goes one
/// and a half seconds after the sleeper's id is in the log. The
/// stream ends `stopped` within five seconds (the red is the handshake
/// limit that ignores the cancel), and the server and its sleeper are
/// gone. No test of this file posts the cancel route but this one.
///
/// A build that knows the servers: the light build ignores the table,
/// no server starts, and the run would wait on nothing to cancel.
#[cfg(feature = "mcp")]
#[test]
fn a_cancel_route_ends_a_run_whose_server_is_starting() {
    let world = World::start();
    // The model holds its answer long past the test's end: the only
    // wait a cancel has to end is the server's start.
    world.model.script(ScriptedResponse {
        before: std::time::Duration::from_secs(600),
        abort: false,
        status: 200,
        headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
        body: vec![harness::Piece {
            delay: std::time::Duration::ZERO,
            bytes: b"data: {\"choices\":[{\"delta\":{\"content\":\"late\"}}]}\n\n".to_vec(),
        }],
    });
    // The fake server, in the run's working directory's omatik.toml.
    let script = world.sandbox.work.join("fake-mcp.sh");
    std::fs::write(&script, omatik_mcp::testing::script_text()).expect("the MCP script is written");
    let log = world.sandbox.work.join("mcp-requests.log");
    let table = format!(
        "\n[[mcp.servers]]\nname = \"docs\"\ncommand = \"/bin/sh\"\nargs = [{script:?}, {log:?}, \"hang\"]\n",
        script = script.display(),
        log = log.display(),
    );
    let mut toml_text =
        std::fs::read_to_string(world.sandbox.work.join("omatik.toml")).unwrap_or_default();
    toml_text.push_str(&table);
    std::fs::write(world.sandbox.work.join("omatik.toml"), toml_text)
        .expect("the omatik.toml is written");

    let mut child = world.serve(&[], &[]);
    let lines = StderrLines::start(&mut child.child);
    let address = listening_line(&lines);

    let mut client = connect_client(address);
    assert_eq!(
        start_run(&mut client, None, r#"{"prompt":"Say hello."}"#).status(),
        200
    );
    let started = read_until_kind(&mut client, "run.started");
    let run = started
        .first()
        .expect("run.started is first")
        .json()
        .get("run")
        .and_then(serde_json::Value::as_str)
        .expect("run.started names the run")
        .to_owned();

    // The script's own id and the sleeper's, as `hang` writes them.
    // Guards on both and on nothing of the server's own: the serve
    // child ends by its wrapper and the interrupt below.
    let started_log = Instant::now();
    let pids = loop {
        if let Ok(written) = std::fs::read_to_string(&log) {
            let lines: Vec<&str> = written.lines().collect();
            if lines.len() >= 2 {
                let script: i32 = lines[0].trim().parse().expect("the script's id");
                let sleeper: i32 = lines[1].trim().parse().expect("the sleeper's id");
                break (script, sleeper);
            }
        }
        assert!(
            started_log.elapsed() < WAIT_BOUND,
            "the two process ids were never written"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let _cleanup = KillOnDrop(vec![pids.0, pids.1]);

    // The cancel route, one and a half seconds after the ids, on a
    // connection of its own: the stream holds the first one.
    std::thread::sleep(Duration::from_millis(1500));
    let mut cancel_client = connect_client(address);
    let head = cancel_client
        .request("POST", &format!("/v1/runs/{run}/cancel"), None, None, None)
        .expect("the head of the cancel is read");
    assert_eq!(head.status(), 202, "the cancel is taken");

    // The stream ends `stopped`, within five seconds (the red is the
    // handshake limit, which the cancel does not reach).
    let started = Instant::now();
    let mut events = Vec::new();
    while let Some(line) = client.body_line().expect("the stream is read") {
        if line.starts_with("data: ") {
            events.push(line);
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the stream did not end within the bound: {:?}",
            started.elapsed()
        );
    }
    assert!(
        events
            .iter()
            .any(|data| data.contains("\"status\":\"stopped\"")),
        "the run ended stopped: {events:?}"
    );

    // The server and its sleeper are gone: the run's end killed the
    // group.
    let started = Instant::now();
    loop {
        if !a_process_is_alive(pids.0) && !a_process_is_alive(pids.1) {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the server and its sleeper did not end"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    interrupt_and_wait(&mut child.child);
}
