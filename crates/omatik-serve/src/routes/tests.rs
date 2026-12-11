use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use omatik_core::adapter::{BoxFut, Clock, Store as _};
use omatik_core::event::{
    Event, Kind, MessageCompleted, Prompt, RunCompleted, RunStarted, RunStatus,
};
use omatik_core::run::{Adapters, RunId};
use omatik_core::secrets::Secrets;
use omatik_provider_openai::client::OpenAiProvider;
use omatik_provider_openai::settings::{SettingSources, Settings};
use omatik_provider_openai::testing::{FakeModelServer, Piece, ScriptedResponse};
use omatik_store::SessionStore;
use serde_json::Value;

use crate::tcp::Client;
use crate::testdir::TestDir;
use crate::{AgentBuilder, BuiltAgent, ServeParts, serve};

/// The quiet interval a test hands in: short, so a stream test
/// never waits near its own bound.
const QUIET: Duration = Duration::from_millis(50);

/// The pause a quiet stream keeps in the middle of its answer,
/// long enough for several comment lines at the interval above,
/// short enough that no test waits near its own bound.
const PAUSE: Duration = Duration::from_millis(200);

/// The builder the tests hand in: the provider against the fake
/// model server, the built-in tools, a policy that asks for
/// `shell`, and a clock of its own. The server puts its own store
/// in, so the builder's is only a placeholder. No variable of the
/// machine is read: the settings are resolved from the flags
/// alone, against a lookup that has nothing to give.
struct TestBuilder {
    address: SocketAddr,
    /// Each run's events are stamped with a moment 1,000 ms after
    /// the one the run before it got, so two runs in one store
    /// sort newest first by a difference the test made, not by a
    /// race.
    steps: std::sync::atomic::AtomicU64,
    /// The ids the builder was asked with, in the order they came,
    /// for the test that pins the ask. Shared with the world the
    /// test reads them from.
    asked: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// The directory of the placeholder store, beside the test
    /// binary: the server puts its own store in, so the placeholder
    /// is never used, and a run with no `cwd` must not leave folders
    /// in the crate's directory (the tests reader, item 11).
    placeholder: TestDir,
}

impl AgentBuilder for TestBuilder {
    fn build(&self, run: &RunId, cwd: &Path) -> BoxFut<'static, Result<BuiltAgent, String>> {
        let address = self.address;
        let cwd = cwd.to_path_buf();
        let step = self
            .steps
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.asked
            .lock()
            .expect("the asked lock holds")
            .push(run.as_str().to_owned());
        // The placeholder's path is cloned here, before the future:
        // the future is 'static and holds no borrow of the builder.
        let placeholder_dir = self.placeholder.path().to_path_buf();
        Box::pin(async move {
            let provider = OpenAiProvider::new(
                Settings::resolve(
                    &SettingSources {
                        flag: Some(format!("http://{address}/v1")),
                        file: None,
                    },
                    &SettingSources {
                        flag: Some("test-model".to_owned()),
                        file: None,
                    },
                    |_| None,
                )
                .map_err(|error| error.to_string())?,
            );
            let policy = omatik_policy::file::Policy::parse(
                "[[rules]]\ntool = \"shell\"\ndecision = \"ask\"\n",
            )
            .map_err(|error| error.to_string())?
            .with_working_directory(cwd.display().to_string());
            let placeholder =
                SessionStore::open(placeholder_dir).map_err(|error| error.to_string())?;
            Ok(BuiltAgent {
                adapters: Adapters {
                    provider: Box::new(provider),
                    tools: Box::new(omatik_tools::Builtin::new(&cwd)),
                    store: Box::new(placeholder),
                    sinks: Vec::new(),
                    policy: Some(Box::new(policy)),
                    // The server answers the questions itself.
                    ask: None,
                    hooks: None,
                    instructions: None,
                    context: None,
                },
                model: "test-model".to_owned(),
                turn_limit: 8,
                secrets: Secrets::new(Vec::<String>::new()),
                clock: Box::new(TestClock(
                    1_765_300_000_000_u64
                        .checked_add(step.saturating_mul(1_000))
                        .expect("the test's moments fit the clock"),
                )),
            })
        })
    }
}

/// The clock of the tests: every event of one run is stamped with
/// the same moment, so a test reads them without knowing when it
/// ran (the trait is one method). Which moment is the builder's
/// to say: the runs of one test each get their own.
struct TestClock(u64);

impl Clock for TestClock {
    fn now_ms(&self) -> u64 {
        self.0
    }
}

/// One test's world: the fake model server, a store of its own, a
/// working directory of its own, and the server. The server task
/// ends when the value drops; every process the test starts ends
/// with the test.
struct World {
    model: FakeModelServer,
    store: TestDir,
    _work: TestDir,
    work: PathBuf,
    address: SocketAddr,
    /// The ids the builder was asked with, as the server asked it.
    asked_ids: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<Result<(), crate::ServeError>>,
}

impl World {
    /// A client of the server, with a bound on one read: a wrong
    /// design fails instead of hanging.
    fn client(&self) -> Client {
        Client::connect(self.address, Duration::from_secs(10)).expect("the client connects")
    }

    /// The run's working directory, as the server spells it in
    /// its events.
    fn work_display(&self) -> String {
        self.work.display().to_string()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Starts the server on 127.0.0.1 with port 0, with the builder
/// against the fake model server.
async fn start() -> World {
    let model =
        FakeModelServer::start(Duration::from_secs(30)).expect("the fake model server starts");
    let builder = TestBuilder {
        address: model.address(),
        steps: std::sync::atomic::AtomicU64::new(0),
        asked: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        placeholder: TestDir::new(),
    };
    let asked_ids = std::sync::Arc::clone(&builder.asked);
    start_with_parts(model, None, asked_ids, Box::new(builder)).await
}

/// Starts the server whose builder refuses every ask, with the
/// message the refusals carry: what a client sees when the run
/// cannot start (no model set, in the real binary).
async fn start_refusing(message: &'static str) -> World {
    let model =
        FakeModelServer::start(Duration::from_secs(30)).expect("the fake model server starts");
    start_with_parts(
        model,
        None,
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        Box::new(RefusingBuilder(message)),
    )
    .await
}

/// A builder that refuses, for the test of a refusal.
struct RefusingBuilder(&'static str);

impl AgentBuilder for RefusingBuilder {
    fn build(&self, _run: &RunId, _cwd: &Path) -> BoxFut<'static, Result<BuiltAgent, String>> {
        Box::pin(std::future::ready(Err(self.0.to_owned())))
    }
}

/// Starts the server on 127.0.0.1 with port 0, with the parts a
/// test put together.
async fn start_with_parts(
    model: FakeModelServer,
    token: Option<String>,
    asked_ids: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    builder: Box<dyn AgentBuilder>,
) -> World {
    let store = TestDir::new();
    let store_open = SessionStore::open(store.path()).expect("the store opens");
    let work_dir = TestDir::new();
    let work = work_dir.path().to_path_buf();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("the listener binds");
    let address = listener.local_addr().expect("the address is read");
    let task = tokio::spawn(serve(
        listener,
        ServeParts {
            store: store_open,
            builder,
            token,
            quiet_interval: QUIET,
            control: crate::ServeControl::new(),
        },
    ));
    World {
        model,
        store,
        _work: work_dir,
        work,
        address,
        asked_ids,
        task,
    }
}

/// One chunk of a streamed text answer, as the endpoint writes
/// it.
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
            "total_tokens": input.saturating_add(output),
        },
    });
    format!("data: {payload}\n\n").into_bytes()
}

/// A plain streamed answer: one chunk with the whole text, the
/// usage of the turn, and the end mark. Shaped like the harness
/// of the `omatik` crate's own tests (`tests/harness/mod.rs`,
/// `text_stream`), which is private to that crate's tests.
fn text_stream(text: &str) -> ScriptedResponse {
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

/// A streamed answer that stays quiet in the middle: the text in
/// two chunks, with the pause between them, then the usage and
/// the end mark. While the pause holds, the run is quiet, and
/// its stream speaks the comment line.
fn quiet_stream(first: &str, second: &str) -> ScriptedResponse {
    slow_stream(first, second, PAUSE)
}

/// The same, with the pause a test names. A pause longer than
/// [`ANSWER_WAIT`] holds the run in a turn with no question in
/// it, so a test can answer while nothing waits, deterministically.
fn slow_stream(first: &str, second: &str, pause: Duration) -> ScriptedResponse {
    ScriptedResponse {
        before: Duration::ZERO,
        abort: false,
        status: 200,
        headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
        body: vec![
            Piece {
                delay: Duration::ZERO,
                bytes: text_chunk(first),
            },
            Piece {
                delay: pause,
                bytes: text_chunk(second),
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

/// One server-sent event as the stream carried it: its `id`, its
/// `event`, and its `data` line.
#[derive(Debug)]
struct Received {
    id: u64,
    event: String,
    data: String,
}

impl Received {
    /// The data line, read as JSON.
    fn json(&self) -> Value {
        serde_json::from_str(&self.data).expect("the data line is JSON")
    }

    /// The run the event belongs to, from its data line.
    fn run(&self) -> String {
        self.json()
            .get("run")
            .and_then(Value::as_str)
            .expect("the data names the run")
            .to_owned()
    }

    /// The kind, from its data line.
    fn kind(&self) -> String {
        self.json()
            .get("kind")
            .and_then(Value::as_str)
            .expect("the data names its kind")
            .to_owned()
    }
}

/// Reads a stream to its end: one entry per server-sent event, in
/// the order it went out, and how many comment lines the run was
/// quiet for. The read is bounded by the client's own timeout.
/// How long the reading of one stream may take in total. The
/// client's own timeout bounds one read; without a total bound a
/// stream that never ends (a keep-alive line every interval keeps
/// the socket alive) hangs the test for ever — the tests reader
/// measured that with the deny taken out of `/cancel`.
const STREAM_BOUND: Duration = Duration::from_secs(30);

fn read_stream(client: &mut Client) -> io::Result<(Vec<Received>, u64)> {
    let started = std::time::Instant::now();
    let mut events = Vec::new();
    let mut comments: u64 = 0;
    let mut id = None;
    let mut event = None;
    let mut data = None;
    while let Some(line) = client.body_line()? {
        assert!(
            started.elapsed() < STREAM_BOUND,
            "the stream did not end inside {STREAM_BOUND:?}"
        );
        if line.is_empty() {
            // The blank line ends one server-sent event.
            if let Some(data) = data.take() {
                events.push(Received {
                    id: id.take().expect("every event carries an id"),
                    event: event.take().unwrap_or_default(),
                    data,
                });
            } else {
                id = None;
                event = None;
            }
            continue;
        }
        if line.starts_with(':') {
            comments = comments.saturating_add(1);
            continue;
        }
        if let Some(rest) = line.strip_prefix("id: ") {
            id = rest.parse::<u64>().ok();
            continue;
        }
        if let Some(rest) = line.strip_prefix("event: ") {
            event = Some(rest.to_owned());
            continue;
        }
        if let Some(rest) = line.strip_prefix("data: ") {
            data = Some(rest.to_owned());
            continue;
        }
        panic!("a line the stream does not speak: {line}");
    }
    Ok((events, comments))
}

/// Starts one run and hands its answer's head back; the body, if
/// it is a stream, is unread.
fn start_run(client: &mut Client, body: &str) -> crate::tcp::Head {
    client
        .request("POST", "/v1/runs", None, Some(body), None)
        .expect("the head is read")
}

/// A run to its end: the `data:` lines are the run's events,
/// equal to its session file, line for line; `id` is the `seq`,
/// and `event` is the `kind`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_to_its_end_the_data_lines_are_its_events_equal_to_its_session_file() {
    let world = start().await;
    world.model.script(text_stream("All done."));
    let mut client = world.client();
    let head = start_run(&mut client, r#"{"prompt":"Say hello."}"#);
    assert_eq!(head.status(), 200);
    assert_eq!(
        head.header("content-type"),
        Some("text/event-stream"),
        "the answer is a stream"
    );

    let (events, _comments) = read_stream(&mut client).expect("the stream is read");
    let names: Vec<&str> = events.iter().map(|event| event.event.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "run.started",
            "prompt",
            "message.delta",
            "message.completed",
            "usage",
            "run.completed"
        ],
        "the run's events, in order"
    );
    for (number, event) in events.iter().enumerate() {
        assert_eq!(event.id, u64::try_from(number).unwrap() + 1, "the seq");
        assert_eq!(
            event.kind(),
            event.event,
            "data and event agree, for every event of the run"
        );
    }
    let run = events.first().expect("run.started is first").run();
    // The session file, byte for byte.
    let session = std::fs::read_to_string(
        world
            .store
            .path()
            .join("sessions")
            .join(format!("{run}.jsonl")),
    )
    .expect("the session file is read");
    let data_lines: Vec<&str> = events.iter().map(|event| event.data.as_str()).collect();
    assert_eq!(session, data_lines.join("\n") + "\n");
    // And the first event says where the run started.
    let started = events.first().expect("run.started is first").json();
    // With no `cwd` in the body, the run starts in the directory
    // the server itself runs in, which in this test is the
    // process's own working directory.
    assert_eq!(
        started.get("cwd").and_then(Value::as_str),
        Some(
            std::env::current_dir()
                .expect("the directory is known")
                .display()
                .to_string()
                .as_str()
        ),
        "the run started in the directory the server runs in, \
             the request having named none"
    );
}

/// A missing or blank `prompt`, an unknown field, a field of the
/// wrong kind, and a `cwd` that is not a directory are each 400,
/// with a JSON message and no stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wrong_body_is_400_with_a_json_message_and_no_stream() {
    let world = start().await;
    let mut client = world.client();
    for (name, body, said) in [
        ("no prompt at all", "{}", "missing field `prompt`"),
        (
            "a blank prompt",
            r##"{"prompt":"   "}"##,
            "the prompt is blank",
        ),
        (
            "an unknown field",
            r##"{"prompt":"x","nope":1}"##,
            "unknown field `nope`",
        ),
        (
            "a prompt of the wrong kind",
            r##"{"prompt":5}"##,
            "invalid type: integer",
        ),
        (
            "a cwd that is not a directory",
            r#"{"prompt":"x","cwd":"/definitely/not/a/directory"}"#,
            "not a directory",
        ),
    ] {
        let head = client
            .request("POST", "/v1/runs", None, Some(body), None)
            .expect("the head is read");
        assert_eq!(head.status(), 400, "{name}");
        assert_eq!(
            head.header("content-type"),
            Some("application/json"),
            "{name}: a message, not a stream"
        );
        let message = String::from_utf8(client.body_bytes().expect("the body is read"))
            .expect("the body is text");
        assert!(
            message.contains(said),
            "{name}: the message says what went wrong: {message} (wanted: {said})"
        );
    }
    assert!(
        !world.task.is_finished(),
        "the server still serves: no handler failed"
    );
}

/// A run with `resume` starts from the line of runs it continues:
/// its `run.started` names the older run, and the conversation
/// the model is asked with holds what the older run knew. A
/// `resume` that is not the shape of a run id, or that names a
/// run the store does not have, is 400 before anything runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_with_resume_starts_from_the_line_of_runs_it_continues() {
    let world = start().await;
    // The older run, in the store: a prompt and its answer.
    let store = SessionStore::open(world.store.path()).expect("the store opens");
    // 31 `a` and a `1`: 32 lower-case hex characters.
    let run_old = format!("{}1", "a".repeat(31));
    for event in [
        Event::new(
            run_old.clone(),
            1,
            10,
            Kind::RunStarted(RunStarted {
                cwd: world.work_display(),
                model: "test-model".to_owned(),
                resumed: None,
            }),
        ),
        Event::new(
            run_old.clone(),
            2,
            11,
            Kind::Prompt(Prompt {
                role: omatik_core::event::Role::User,
                text: "Fix the failing test".to_owned(),
            }),
        ),
        Event::new(
            run_old.clone(),
            3,
            12,
            Kind::MessageCompleted(MessageCompleted {
                text: "It passes now.".to_owned(),
            }),
        ),
        Event::new(
            run_old.clone(),
            4,
            13,
            Kind::RunCompleted(RunCompleted {
                status: RunStatus::Completed,
                reason: None,
                turns: 1,
                calls: 0,
                denied: 0,
                input: 10,
                output: 5,
                cost_micros: None,
            }),
        ),
    ] {
        store.save(&event).await.expect("the event is stored");
    }
    world.model.script(text_stream("Done."));

    let mut client = world.client();
    let body = format!(r#"{{"prompt":"Once more","resume":"{run_old}"}}"#);
    let head = start_run(&mut client, &body);
    assert_eq!(head.status(), 200);
    let (events, _comments) = read_stream(&mut client).expect("the stream is read");
    let started = events.first().expect("run.started is first").json();
    assert_eq!(
        started.get("resumed").and_then(Value::as_str),
        Some(run_old.as_str()),
        "the new run names the run it continues"
    );

    // The conversation the model was asked with holds the older
    // run's messages before the new prompt, oldest first.
    let requests = world.model.requests();
    let request = requests.first().expect("the provider asked the model once");
    let asked = String::from_utf8_lossy(&request.body).into_owned();
    let older_position = asked
        .find("Fix the failing test")
        .expect("the older prompt");
    let answer_position = asked.find("It passes now.").expect("the older answer");
    let newer_position = asked.find("Once more").expect("the new prompt");
    assert!(
        older_position < answer_position && answer_position < newer_position,
        "the line of runs, oldest first: {asked}"
    );

    // A `resume` of another shape, and one the store does not
    // have, are each 400 with a message and no stream.
    for (name, resume) in [
        ("not a run id", "nope"),
        (
            "a run the store does not have",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbb22",
        ),
    ] {
        let body = format!(r#"{{"prompt":"x","resume":"{resume}"}}"#);
        let head = client
            .request("POST", "/v1/runs", None, Some(&body), None)
            .expect("the head is read");
        assert_eq!(head.status(), 400, "{name}");
        assert_eq!(
            head.header("content-type"),
            Some("application/json"),
            "{name}: a message, not a stream"
        );
        let _ = client.body_bytes().expect("the body is read");
    }
}

/// Two runs at once: each stream holds only its own run's events,
/// and the quiet line appears while a run is quiet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_runs_at_once_each_stream_holds_only_its_own_events() {
    let world = start().await;
    world.model.script(quiet_stream("He", "llo."));
    world.model.script(quiet_stream("He", "llo."));

    let mut first = world.client();
    let mut second = world.client();
    assert_eq!(start_run(&mut first, r#"{"prompt":"one"}"#).status(), 200);
    assert_eq!(start_run(&mut second, r#"{"prompt":"two"}"#).status(), 200);

    let (events_of_first, comments_of_first) =
        read_stream(&mut first).expect("the first stream is read");
    let (events_of_second, comments_of_second) =
        read_stream(&mut second).expect("the second stream is read");
    assert!(
        !events_of_first.is_empty() && !events_of_second.is_empty(),
        "both runs went to their end"
    );
    let run_first = events_of_first.first().expect("run.started").run();
    let run_second = events_of_second.first().expect("run.started").run();
    assert_ne!(run_first, run_second, "two runs, two ids");
    for event in &events_of_first {
        assert_eq!(event.run(), run_first, "the first stream holds its own run");
    }
    for event in &events_of_second {
        assert_eq!(
            event.run(),
            run_second,
            "the second stream holds its own run"
        );
    }
    assert!(
        comments_of_first >= 1 && comments_of_second >= 1,
        "the quiet line appeared while each run was quiet: \
             {comments_of_first} and {comments_of_second}"
    );
}

/// A streamed turn that asks for one tool call: the id and the
/// tool as the model spelled them, the arguments as the JSON text
/// the wire carries, and the usage of the turn. Shaped like the
/// harness of the `omatik` crate's own tests
/// (`tests/harness/mod.rs`, `tool_call_stream`), which is private
/// to that crate's tests.
fn tool_call_stream(call: &str, tool: &str, arguments: &str) -> ScriptedResponse {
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

/// Reads events from the stream until one of the kind named has
/// been read whole, and hands them back with the comment count so
/// far. The rest of the stream stays on the socket for the next
/// read.
fn read_stream_until_kind(client: &mut Client, kind: &str) -> io::Result<(Vec<Received>, u64)> {
    let started = std::time::Instant::now();
    let mut events = Vec::new();
    let mut comments: u64 = 0;
    let mut id = None;
    let mut event = None;
    let mut data = None;
    while let Some(line) = client.body_line()? {
        assert!(
            started.elapsed() < STREAM_BOUND,
            "the stream did not end inside {STREAM_BOUND:?}"
        );
        if line.is_empty() {
            if let Some(data) = data.take() {
                let received = Received {
                    id: id.take().expect("every event carries an id"),
                    event: event.take().unwrap_or_default(),
                    data,
                };
                let whole = received.event == kind;
                events.push(received);
                if whole {
                    return Ok((events, comments));
                }
            } else {
                id = None;
                event = None;
            }
            continue;
        }
        if line.starts_with(':') {
            comments = comments.saturating_add(1);
            continue;
        }
        if let Some(rest) = line.strip_prefix("id: ") {
            id = rest.parse::<u64>().ok();
            continue;
        }
        if let Some(rest) = line.strip_prefix("event: ") {
            event = Some(rest.to_owned());
            continue;
        }
        if let Some(rest) = line.strip_prefix("data: ") {
            data = Some(rest.to_owned());
            continue;
        }
        panic!("a line the stream does not speak: {line}");
    }
    panic!("the stream ended before an event of kind {kind}");
}

/// Sends one answer to a run's question, and hands the head back.
/// The connection is one of the answer's own: the stream's
/// connection carries the stream until the run is over, and the
/// control requests go separately, the way a client that follows
/// the page drives the server.
fn answer_run(world: &World, run: &str, body: &str) -> crate::tcp::Head {
    let mut client = world.client();
    client
        .request(
            "POST",
            &format!("/v1/runs/{run}/answer"),
            None,
            Some(body),
            None,
        )
        .expect("the head is read")
}

/// The id of the run, from the first event of its stream.
fn run_of(events: &[Received]) -> String {
    events.first().expect("run.started is first").run()
}

/// A question waits. `/answer` with `allow` is 204, and the tool
/// runs: `tool.result` is in the stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_question_waits_an_answer_with_allow_is_204_and_the_tool_runs() {
    let world = start().await;
    world.model.script(tool_call_stream(
        "call_1",
        "shell",
        r#"{"command":"echo hi"}"#,
    ));
    world.model.script(text_stream("Done."));

    let mut client = world.client();
    assert_eq!(
        start_run(&mut client, r#"{"prompt":"echo hi for me"}"#).status(),
        200
    );
    let (events, _comments) =
        read_stream_until_kind(&mut client, "permission.asked").expect("the question comes");
    let run = run_of(&events);
    let asked = events.last().expect("permission.asked is last").json();
    assert_eq!(
        asked.get("tool").and_then(Value::as_str),
        Some("shell"),
        "the call the person is asked about"
    );

    let head = answer_run(&world, &run, r#"{"answer":"allow"}"#);
    assert_eq!(head.status(), 204, "the answer is taken, with no body");

    // The tool ran, and the run went on to its end.
    let (rest, _comments) = read_stream(&mut client).expect("the rest is read");
    let names: Vec<&str> = rest.iter().map(|event| event.event.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "permission.answered",
            "tool.result",
            "usage",
            "message.delta",
            "message.completed",
            "usage",
            "run.completed"
        ],
        "the answer, the tool's output, the second turn, and the run's end"
    );
    let answered = rest.first().expect("permission.answered").json();
    assert_eq!(
        answered.get("answer").and_then(Value::as_str),
        Some("allow")
    );
    let result = rest
        .iter()
        .find(|event| event.event == "tool.result")
        .expect("the tool ran");
    assert!(
        result.data.contains("hi"),
        "the output of `echo hi` is in the tool's result: {result:?}"
    );
    let completed = rest.last().expect("run.completed").json();
    assert_eq!(
        completed.get("status").and_then(Value::as_str),
        Some("completed")
    );
}

/// `/answer` with `deny` is 204, and the stream holds
/// `tool.denied` with `by: "ask"`. The run goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_with_deny_is_204_and_the_call_is_denied_by_ask() {
    let world = start().await;
    world.model.script(tool_call_stream(
        "call_1",
        "shell",
        r#"{"command":"echo hi"}"#,
    ));
    world.model.script(text_stream("Done."));

    let mut client = world.client();
    assert_eq!(
        start_run(&mut client, r#"{"prompt":"echo hi for me"}"#).status(),
        200
    );
    let (events, _comments) =
        read_stream_until_kind(&mut client, "permission.asked").expect("the question comes");
    let run = run_of(&events);

    let head = answer_run(&world, &run, r#"{"answer":"deny"}"#);
    assert_eq!(head.status(), 204);

    let (rest, _comments) = read_stream(&mut client).expect("the rest is read");
    let denied = rest
        .iter()
        .find(|event| event.event == "tool.denied")
        .expect("the call was denied");
    assert_eq!(
        denied.json().get("by").and_then(Value::as_str),
        Some("ask"),
        "the person denied it, through the ask"
    );
    let completed = rest.last().expect("run.completed").json();
    assert_eq!(
        completed.get("status").and_then(Value::as_str),
        Some("completed"),
        "the run goes on"
    );
}

/// `/answer` when nothing waits is 409. Any other word is 400,
/// and so is a run id of another shape; a run that is over is
/// 404.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_when_nothing_waits_is_409_and_any_other_word_is_400() {
    let world = start().await;
    // The pause is longer than the answer wait, so the run is
    // alive and questionless for the whole of the 409's wait.
    world
        .model
        .script(slow_stream("He", "llo.", Duration::from_secs(3)));
    let mut client = world.client();
    assert_eq!(
        start_run(&mut client, r#"{"prompt":"no question yet"}"#).status(),
        200
    );

    // A run id of another shape is 400.
    let head = answer_run(&world, "nope", r#"{"answer":"allow"}"#);
    assert_eq!(head.status(), 400, "not a run id");

    // Any other word is 400.
    let (events, _comments) =
        read_stream_until_kind(&mut client, "message.delta").expect("the turn begins");
    let run = run_of(&events);
    let head = answer_run(&world, &run, r#"{"answer":"maybe"}"#);
    assert_eq!(head.status(), 400, "no such word");

    // Nothing waits: the run goes on without a question, and the
    // answer is a conflict. The wait for the question is bounded,
    // so this is answered inside the test's own bound.
    let head = answer_run(&world, &run, r#"{"answer":"allow"}"#);
    assert_eq!(head.status(), 409, "no question is waiting");
    let (rest, _comments) = read_stream(&mut client).expect("the rest is read");
    assert_eq!(
        rest.last().expect("run.completed").json().get("status"),
        Some(&Value::from("completed")),
        "the run went on"
    );

    // A run that is over is 404, not 409.
    let head = answer_run(&world, &run, r#"{"answer":"allow"}"#);
    assert_eq!(head.status(), 404, "the run is over");
}

/// Sends one cancel to a run, and hands the head back.
fn cancel_run(world: &World, run: &str) -> crate::tcp::Head {
    let mut client = world.client();
    client
        .request("POST", &format!("/v1/runs/{run}/cancel"), None, None, None)
        .expect("the head is read")
}

/// Waits, within a bound, for the run's session file to hold its
/// last event, and hands the lines back: what `/events` serves,
/// byte for byte.
fn wait_for_the_run_to_end(world: &World, run: &str) -> Vec<String> {
    let file = world
        .store
        .path()
        .join("sessions")
        .join(format!("{run}.jsonl"));
    let deadline = std::time::Instant::now()
        .checked_add(Duration::from_secs(10))
        .expect("the bound fits the clock");
    loop {
        if let Ok(text) = std::fs::read_to_string(&file)
            && text.contains("run.completed")
        {
            return text.lines().map(str::to_owned).collect();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the run did not end inside the bound"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The whole stream and the run's session file agree: the store's own
/// read of the run holds the same events the stream carried, each
/// once, in order, compared by the `seq` and the kind of each (fix
/// round three). The first pair that disagrees names itself, and an
/// event on one side only names the side that lost it or doubled it.
fn the_stream_is_the_session(world: &World, run: &str, stream: &[Received]) {
    let store = SessionStore::open(world.store.path()).expect("the store opens");
    let stored = store
        .read(run)
        .expect("the run is read back from the store");
    let on_the_stream: Vec<(u64, String)> = stream
        .iter()
        .map(|event| (event.id, event.event.clone()))
        .collect();
    let in_the_store: Vec<(u64, String)> = stored
        .iter()
        .map(|event| {
            let line: Value =
                serde_json::from_str(&event.to_line().expect("the event's line is written"))
                    .expect("the event's line is JSON");
            (
                event.seq(),
                line.get("kind")
                    .and_then(Value::as_str)
                    .expect("the line names its kind")
                    .to_owned(),
            )
        })
        .collect();
    let count = on_the_stream.len().max(in_the_store.len());
    for position in 0..count {
        match (on_the_stream.get(position), in_the_store.get(position)) {
            (Some(on_the_stream), Some(in_the_store)) => {
                assert_eq!(
                    on_the_stream, in_the_store,
                    "event {position} disagrees: the stream and the session are not the same run"
                );
            }
            (Some(extra), None) => {
                panic!("the stream holds an event the session does not: {extra:?}")
            }
            (None, Some(missing)) => {
                panic!("the session holds an event the stream does not: {missing:?}")
            }
            (None, None) => break,
        }
    }
}

/// `/cancel` during a long answer is 202, and the stream ends
/// with `run.completed` and status `stopped`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_during_a_long_answer_is_202_and_the_stream_ends_stopped() {
    let world = start().await;
    // The pause is longer than everything this test does before
    // the cancel, so the answer is long when the cancel lands.
    world
        .model
        .script(slow_stream("He", "llo.", Duration::from_secs(5)));
    let mut client = world.client();
    assert_eq!(
        start_run(&mut client, r#"{"prompt":"a long answer"}"#).status(),
        200
    );
    let (events, _comments) =
        read_stream_until_kind(&mut client, "message.delta").expect("the answer begins");
    let run = run_of(&events);

    let head = cancel_run(&world, &run);
    assert_eq!(head.status(), 202);

    let (rest, _comments) = read_stream(&mut client).expect("the rest is read");
    let completed = rest.last().expect("run.completed is last");
    assert_eq!(completed.event, "run.completed");
    let body = completed.json();
    assert_eq!(
        body.get("status").and_then(Value::as_str),
        Some("stopped"),
        "the run ended stopped: {body}"
    );
    // The whole stream, before the cancel and after it, is the run's
    // session file: every event once, in order (fix round three).
    let mut whole = events;
    whole.extend(rest);
    the_stream_is_the_session(&world, &run, &whole);
}

/// `/cancel` while a question waits: the question is denied, and
/// the run ends `stopped` (question 59, trap C).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_while_a_question_waits_denies_it_and_the_run_ends_stopped() {
    let world = start().await;
    world.model.script(tool_call_stream(
        "call_1",
        "shell",
        r#"{"command":"echo hi"}"#,
    ));
    let mut client = world.client();
    assert_eq!(
        start_run(&mut client, r#"{"prompt":"echo hi for me"}"#).status(),
        200
    );
    let (events, _comments) =
        read_stream_until_kind(&mut client, "permission.asked").expect("the question comes");
    let run = run_of(&events);

    let head = cancel_run(&world, &run);
    assert_eq!(head.status(), 202);

    let (rest, _comments) = read_stream(&mut client).expect("the rest is read");
    let denied = rest
        .iter()
        .find(|event| event.event == "tool.denied")
        .expect("the question was denied");
    assert_eq!(
        denied.json().get("by").and_then(Value::as_str),
        Some("ask"),
        "the question is denied the way an ask's deny is: {denied:?}"
    );
    let completed = rest.last().expect("run.completed is last");
    assert_eq!(
        completed.json().get("status").and_then(Value::as_str),
        Some("stopped"),
        "the run ends stopped"
    );
    // The whole stream, before the cancel and after it, is the run's
    // session file: every event once, in order (fix round three).
    let mut whole = events;
    whole.extend(rest);
    the_stream_is_the_session(&world, &run, &whole);
}

/// A client that disconnects early does not stop the run: it ends
/// by itself, and the stored events hold all of it, which is what
/// `/events` serves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_disconnects_early_does_not_stop_the_run() {
    let world = start().await;
    world.model.script(text_stream("All done."));
    let mut client = world.client();
    assert_eq!(
        start_run(&mut client, r#"{"prompt":"gone soon"}"#).status(),
        200
    );
    // Read the first event, then drop the connection.
    let (events, _comments) =
        read_stream_until_kind(&mut client, "run.started").expect("the run begins");
    let run = run_of(&events);
    drop(client);

    let lines = wait_for_the_run_to_end(&world, &run);
    let last: Value = serde_json::from_str(lines.last().expect("the run's last event is stored"))
        .expect("the last line is JSON");
    assert_eq!(
        last.get("status").and_then(Value::as_str),
        Some("completed"),
        "the run ended by itself, not stopped"
    );
    assert_eq!(
        lines.len(),
        6,
        "every event of the run is stored: {lines:?}"
    );
}

/// A client that disconnects while its run waits for an answer:
/// the call is denied with `by: "ask"`, and the run goes on
/// (trap C).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_disconnects_while_a_question_waits_denies_the_call() {
    let world = start().await;
    world.model.script(tool_call_stream(
        "call_1",
        "shell",
        r#"{"command":"echo hi"}"#,
    ));
    world.model.script(text_stream("Done."));
    let mut client = world.client();
    assert_eq!(
        start_run(&mut client, r#"{"prompt":"gone at the ask"}"#).status(),
        200
    );
    let (events, _comments) =
        read_stream_until_kind(&mut client, "permission.asked").expect("the question comes");
    let run = run_of(&events);
    drop(client);

    let lines = wait_for_the_run_to_end(&world, &run);
    let denied = lines
        .iter()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|event| event.get("kind").and_then(Value::as_str) == Some("tool.denied"))
        .expect("the call was denied");
    assert_eq!(
        denied.get("by").and_then(Value::as_str),
        Some("ask"),
        "denied because nobody is there: {denied}"
    );
    let last = serde_json::from_str::<Value>(lines.last().expect("the run's last event is stored"))
        .expect("the last line is JSON");
    assert_eq!(
        last.get("status").and_then(Value::as_str),
        Some("completed"),
        "the run went on to its end"
    );
}

/// Runs one run to its end, on a connection of its own, and hands
/// its id back.
fn run_to_the_end(world: &World, prompt: &str) -> String {
    let mut client = world.client();
    let head = start_run(&mut client, &format!(r#"{{"prompt":"{prompt}"}}"#));
    assert_eq!(head.status(), 200, "{prompt}");
    let (events, _comments) = read_stream(&mut client).expect("the run is read");
    run_of(&events)
}

/// After two runs, `GET /v1/runs` lists both, newest first, with
/// what the store's list gives.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_two_runs_the_list_is_newest_first_with_what_the_store_gives() {
    let world = start().await;
    world.model.script(text_stream("First."));
    world.model.script(text_stream("Second."));
    let run_first = run_to_the_end(&world, "the first run");
    let run_second = run_to_the_end(&world, "the second run");
    wait_for_the_run_to_end(&world, &run_first);
    wait_for_the_run_to_end(&world, &run_second);

    let mut client = world.client();
    let head = client
        .request("GET", "/v1/runs", None, None, None)
        .expect("the head is read");
    assert_eq!(head.status(), 200);
    let body = client.body_bytes().expect("the body is read");
    let listed: Vec<Value> = serde_json::from_slice(&body).expect("the list is JSON");
    assert_eq!(
        listed
            .iter()
            .map(|run| run.get("id").and_then(Value::as_str))
            .collect::<Vec<_>>(),
        vec![Some(run_second.as_str()), Some(run_first.as_str())],
        "newest first"
    );
    // What the store's list gives: the working directory, the
    // model, and the status, and the moments a step apart.
    let second = listed.first().expect("the newest run is listed");
    assert_eq!(
        second.get("model").and_then(Value::as_str),
        Some("test-model")
    );
    assert_eq!(
        second.get("cwd").and_then(Value::as_str),
        Some(
            std::env::current_dir()
                .expect("the directory is known")
                .display()
                .to_string()
                .as_str()
        )
    );
    assert_eq!(
        second.get("status").and_then(Value::as_str),
        Some("completed")
    );
    let first = listed.last().expect("the older run is listed");
    let first_at = first.get("started_at").and_then(Value::as_u64);
    let second_at = second.get("started_at").and_then(Value::as_u64);
    assert!(
        second_at.unwrap_or_default() > first_at.unwrap_or_default(),
        "the newer run started after the older one: {first_at:?} then {second_at:?}"
    );
}

/// `GET /v1/runs/{run id}/events` equals the session file, byte
/// for byte.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_events_of_one_run_equal_its_session_file_byte_for_byte() {
    let world = start().await;
    world.model.script(text_stream("All done."));
    let run = run_to_the_end(&world, "read me back");
    wait_for_the_run_to_end(&world, &run);

    let mut client = world.client();
    let head = client
        .request("GET", &format!("/v1/runs/{run}/events"), None, None, None)
        .expect("the head is read");
    assert_eq!(head.status(), 200);
    let body = client.body_bytes().expect("the body is read");
    let file = std::fs::read(
        world
            .store
            .path()
            .join("sessions")
            .join(format!("{run}.jsonl")),
    )
    .expect("the session file is read");
    assert_eq!(body, file, "byte for byte");
}

/// A run id of another shape is 400; a well-shaped id of a run
/// that does not exist is 404.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_id_of_another_shape_is_400_and_a_missing_one_is_404() {
    let world = start().await;
    let mut client = world.client();
    let head = client
        .request("GET", "/v1/runs/nope/events", None, None, None)
        .expect("the head is read");
    assert_eq!(head.status(), 400, "not a run id");
    let missing = format!("{}22", "2".repeat(30));
    let head = client
        .request(
            "GET",
            &format!("/v1/runs/{missing}/events"),
            None,
            None,
            None,
        )
        .expect("the head is read");
    assert_eq!(head.status(), 404, "no such run");
}

/// The builder is asked with the id the run is known by: the id of
/// its `run.started` event, and the name of the file the run is
/// stored under. A hook is told the id the builder was asked with,
/// so the three can never disagree.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_builder_is_asked_with_the_id_the_run_is_known_by() {
    let world = start().await;
    world.model.script(text_stream("All done."));
    let run = run_to_the_end(&world, "known by one id");
    wait_for_the_run_to_end(&world, &run);

    let asked = world
        .asked_ids
        .lock()
        .expect("the asked lock holds")
        .clone();
    assert_eq!(
        asked,
        vec![run.clone()],
        "the builder was asked with the id of the run's own events"
    );
    // The run is stored under the same id: its session file is
    // there, and it holds the events.
    let file = world
        .store
        .path()
        .join("sessions")
        .join(format!("{run}.jsonl"));
    let stored = std::fs::read_to_string(&file).expect("the session file is read");
    assert!(
        stored.contains("run.started"),
        "the events of the run are under the id: {file:?}"
    );
}

/// A body that is not JSON is 400, with a JSON message.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_body_that_is_not_json_is_400() {
    let world = start().await;
    let mut client = world.client();
    let head = client
        .request(
            "POST",
            "/v1/runs",
            None,
            Some("this is not json at all"),
            None,
        )
        .expect("the head is read");
    assert_eq!(head.status(), 400);
    assert_eq!(
        head.header("content-type"),
        Some("application/json"),
        "a message, not a stream"
    );
    let message = String::from_utf8(client.body_bytes().expect("the body is read"))
        .expect("the body is text");
    assert!(message.contains("error"), "{message}");
}

/// A body over 1 MiB is 413, before a handler sees any of it. Two
/// bodies: one exactly one byte over the limit, one well under it —
/// the first is refused, the second taken (the tests reader,
/// item 13: the first part's body was 100 KiB over, which pins
/// `over` but not `exactly one over`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_body_over_1_mib_is_413() {
    let world = start().await;
    let mut client = world.client();
    // `{"prompt":"` is 11 characters and `"}` is 2, so 1,048,564
    // a's make the body exactly one byte past the 1 MiB limit.
    let one_over = format!("{}{}{}", r#"{"prompt":""#, "a".repeat(1_048_564), r#""}"#);
    assert_eq!(one_over.len(), 1_048_577, "one byte over the limit");
    let head = client
        .request("POST", "/v1/runs", None, Some(&one_over), None)
        .expect("the head is read");
    assert_eq!(head.status(), 413, "one byte over is refused");
    assert_eq!(
        head.header("connection"),
        Some("close"),
        "the read of the body stopped, and the head says the connection ends"
    );
    let _ = client.body_bytes().expect("the refusal's body is read");
    assert!(
        the_server_ended(&mut client),
        "the connection ended after the answer"
    );
    // The next request goes on a connection of its own: the 413 is
    // written before the body is read, and the connection ended
    // after it (fix round three).
    let mut fresh = world.client();
    let under = format!(
        "{}{}{}",
        r#"{"prompt":""#,
        "a".repeat(1_048_564 - 1),
        r#""}"#
    );
    assert_eq!(under.len(), 1_048_576, "exactly at the limit");
    let head = fresh
        .request("POST", "/v1/runs", None, Some(&under), None)
        .expect("the head is read");
    assert_eq!(head.status(), 200, "exactly at the limit is taken");
}

/// The next read on a socket the server has ended: an end of the
/// connection or a reset, at once. A read that waits for its bound
/// is a server that kept the connection open.
fn the_server_ended(client: &mut Client) -> bool {
    match client.send_raw("GET /v1/runs HTTP/1.1\r\nhost: 127.0.0.1\r\n\r\n") {
        Err(error) => matches!(
            error.kind(),
            io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
        ),
        Ok(_) => false,
    }
}

/// A body whose content type is not JSON is 415, as axum gives
/// it: the request is spelled by hand, the way [`Client::send_raw`]
/// allows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_body_of_a_content_type_that_is_not_json_is_415() {
    let world = start().await;
    let mut client = world.client();
    let request = "POST /v1/runs HTTP/1.1\r\n\
             host: 127.0.0.1\r\n\
             content-type: text/plain\r\n\
             content-length: 13\r\n\
             \r\n\
             not json here";
    let head = client.send_raw(request).expect("the head is read");
    assert_eq!(head.status(), 415);
    let _ = client.body_bytes().expect("the body is read");
}

/// A builder that refuses gives 400 with its message, and no
/// stream: the builder is asked before the first byte of the 200
/// goes out (trap D).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_builder_that_refuses_gives_400_with_its_message_and_no_stream() {
    let world = start_refusing(
        "no model is set anywhere: set --model, OMATIK_MODEL, or model in omatik.toml",
    )
    .await;
    let mut client = world.client();
    let head = client
        .request(
            "POST",
            "/v1/runs",
            None,
            Some(r#"{"prompt":"say hello"}"#),
            None,
        )
        .expect("the head is read");
    assert_eq!(head.status(), 400);
    assert_eq!(
        head.header("content-type"),
        Some("application/json"),
        "the message, not a stream"
    );
    let message = String::from_utf8(client.body_bytes().expect("the body is read"))
        .expect("the body is text");
    assert!(
        message.contains("no model is set anywhere"),
        "the builder's own message: {message}"
    );
    // Nothing started: no run is in the store, and the server
    // still serves.
    assert!(
        !world.task.is_finished(),
        "the server still serves: no handler failed"
    );
    let head = client
        .request("GET", "/v1/runs", None, None, None)
        .expect("the head is read");
    assert_eq!(head.status(), 200);
    assert_eq!(client.body_bytes().expect("the body is read"), b"[]");
}

/// Question 74, of the shape the coordinator measured: a client
/// that stays connected and reads nothing holds its run from
/// about 3,500 events on; `/cancel` answers 202; the run still
/// ends `stopped` inside a bound, while that client is connected
/// and reads nothing. Every wait has a bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_ends_the_run_while_its_client_reads_nothing() {
    let world = start().await;
    // 20,000 small deltas: far more than any socket holds, so the
    // client that never reads holds the run long before the turn
    // is over.
    let deltas: Vec<Piece> = (0..20_000)
        .map(|_| Piece {
            delay: Duration::ZERO,
            bytes: text_chunk("x"),
        })
        .collect();
    world.model.script(ScriptedResponse {
        before: Duration::ZERO,
        abort: false,
        status: 200,
        headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
        body: deltas,
    });

    // A client of plain `std::net::TcpStream`: it writes the
    // request and never reads.
    let mut silent = std::net::TcpStream::connect(world.address).expect("it connects");
    let body = r#"{"prompt":"a long answer nobody reads"}"#;
    let request = format!(
        "POST /v1/runs HTTP/1.1\r\nhost: 127.0.0.1\r\n\
             content-type: application/json\r\ncontent-length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    io::Write::write_all(&mut silent, request.as_bytes()).expect("the request is written");

    // The run is the one session in the store. Wait, with a
    // bound, until its file stops growing: the client holds the
    // run from there on.
    let file_of = |run: &str| {
        world
            .store
            .path()
            .join("sessions")
            .join(format!("{run}.jsonl"))
    };
    let started = std::time::Instant::now();
    let run = loop {
        let sessions = world.store.path().join("sessions");
        let found = std::fs::read_dir(&sessions)
            .expect("the sessions directory is read")
            .flatten()
            .find_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                name.strip_suffix(".jsonl").map(str::to_owned)
            });
        if let Some(run) = found {
            let file = file_of(&run);
            let first = std::fs::read_to_string(&file)
                .unwrap_or_default()
                .lines()
                .count();
            std::thread::sleep(Duration::from_millis(1_000));
            let second = std::fs::read_to_string(&file)
                .unwrap_or_default()
                .lines()
                .count();
            if first == second && first > 0 {
                break run;
            }
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the run never stalled under the silent client"
        );
    };

    let head = cancel_run(&world, &run);
    assert_eq!(head.status(), 202);

    // The client stays connected and reads nothing: `silent` is
    // still in scope and untouched. The run ends `stopped`
    // inside a bound.
    let ended = wait_for_the_run_to_end(&world, &run);
    let completed: Value = serde_json::from_str(ended.last().expect("the run's last event"))
        .expect("the last line is JSON");
    assert_eq!(
        completed.get("status").and_then(Value::as_str),
        Some("stopped"),
        "the run ended stopped while its client read nothing: {completed}"
    );
    drop(silent);
}

/// A client that disconnects while a question waits, with a
/// second call still to come: the first call is denied with
/// `by: "ask"`, and the second ask is refused without waiting —
/// nobody is there — so the run ends by itself. This is the test
/// that pins the pump's `mark_listener_gone` (the tests reader,
/// item 9, second half; taken from the reader, of that shape):
/// without it the second ask waits forever and the run never
/// ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_gone_after_one_question_the_run_asks_again_and_ends() {
    let world = start().await;
    world.model.script(tool_call_stream(
        "call_1",
        "shell",
        r#"{"command":"echo hi"}"#,
    ));
    world.model.script(tool_call_stream(
        "call_2",
        "shell",
        r#"{"command":"echo again"}"#,
    ));
    world.model.script(text_stream("Done."));
    let mut client = world.client();
    assert_eq!(
        start_run(&mut client, r#"{"prompt":"two calls"}"#).status(),
        200
    );
    let (events, _comments) =
        read_stream_until_kind(&mut client, "permission.asked").expect("the question comes");
    let run = run_of(&events);
    drop(client);

    let lines = wait_for_the_run_to_end(&world, &run);
    let parsed: Vec<Value> = lines
        .iter()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let denied = parsed
        .iter()
        .find(|event| event.get("kind").and_then(Value::as_str) == Some("tool.denied"))
        .expect("the first call was denied");
    assert_eq!(
        denied.get("by").and_then(Value::as_str),
        Some("ask"),
        "the first call is denied because nobody is there: {denied}"
    );
    assert!(
        !lines.iter().any(|line| line.contains("tool.result")),
        "neither call ran: {lines:?}"
    );
    let denied_twice = parsed
        .iter()
        .filter(|event| event.get("kind").and_then(Value::as_str) == Some("tool.denied"))
        .count();
    assert_eq!(
        denied_twice, 2,
        "the second ask is refused the way an ask's deny is: {lines:?}"
    );
    let last = parsed.last().expect("the run's last event");
    assert_eq!(
        last.get("status").and_then(Value::as_str),
        Some("completed"),
        "the run went on to its end: {last}"
    );
}

/// A run with `max_turns` in its body ends at that limit, and the
/// model was asked that many times: the body's number, not the
/// builder's (the tests reader, item 12).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_with_max_turns_ends_at_that_limit() {
    let world = start().await;
    // One turn with a call: a read-only tool the default allows,
    // so the run goes around again, and the body's limit stops it
    // before a second turn.
    world.model.script(tool_call_stream(
        "call_1",
        "read_file",
        r#"{"path":"note.txt"}"#,
    ));
    let mut client = world.client();
    let head = start_run(&mut client, r#"{"prompt":"turn me","max_turns":1}"#);
    assert_eq!(head.status(), 200);
    let (events, _comments) = read_stream(&mut client).expect("the stream is read");
    let completed = events.last().expect("run.completed is last");
    assert_eq!(
        completed.json().get("status").and_then(Value::as_str),
        Some("limit"),
        "the run stopped at the body's limit: {completed:?}"
    );
    assert_eq!(
        world.model.requests().len(),
        1,
        "the model was asked once, not again"
    );
}

/// A run whose body names a `cwd` really runs there: a file in
/// that directory is read back by the run's call (the tests
/// reader, item 12).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_with_a_cwd_runs_in_that_directory() {
    let world = start().await;
    let cwd = TestDir::new();
    std::fs::write(cwd.path().join("note.txt"), "the cwd is mine").expect("the note is written");
    world.model.script(tool_call_stream(
        "call_1",
        "read_file",
        r#"{"path":"note.txt"}"#,
    ));
    let mut client = world.client();
    let body = format!(
        r#"{{"prompt":"read the note","cwd":"{}"}}"#,
        cwd.path().display()
    );
    let head = start_run(&mut client, &body);
    assert_eq!(head.status(), 200);
    let (events, _comments) = read_stream(&mut client).expect("the stream is read");
    let result = events
        .iter()
        .find(|event| event.event == "tool.result")
        .expect("the call ran");
    assert!(
        result.data.contains("the cwd is mine"),
        "the file of the body's cwd was read: {result:?}"
    );
}

/// `/cancel` with an id of another shape is 400, and with a
/// well-shaped id that is not there is 404 (the tests reader,
/// item 12): `/answer` and `/events` have both; `/cancel` has
/// them too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_with_a_bad_shape_is_400_and_a_missing_one_is_404() {
    let world = start().await;
    let mut client = world.client();
    let head = client
        .request("POST", "/v1/runs/nope/cancel", None, None, None)
        .expect("the head is read");
    assert_eq!(head.status(), 400, "not a run id");
    let missing = format!("{}22", "2".repeat(30));
    let head = client
        .request(
            "POST",
            &format!("/v1/runs/{missing}/cancel"),
            None,
            None,
            None,
        )
        .expect("the head is read");
    assert_eq!(head.status(), 404, "no such run");
}

/// The token is checked on a writing route too: `POST /v1/runs`
/// is 401 without the token and 200 with it (the tests reader,
/// item 13).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_writing_route_answers_401_without_the_token_and_200_with_it() {
    let model =
        FakeModelServer::start(Duration::from_secs(30)).expect("the fake model server starts");
    let builder = TestBuilder {
        address: model.address(),
        steps: std::sync::atomic::AtomicU64::new(0),
        asked: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        placeholder: TestDir::new(),
    };
    let asked_ids = std::sync::Arc::clone(&builder.asked);
    let world = start_with_parts(
        model,
        Some("a-long-token-value".to_owned()),
        asked_ids,
        Box::new(builder),
    )
    .await;

    let mut client = world.client();
    let head = client
        .request("POST", "/v1/runs", None, Some(r#"{"prompt":"x"}"#), None)
        .expect("the head is read");
    assert_eq!(head.status(), 401, "no token, no run");
    // The 401 is written before the body is read, and the connection
    // ended after it: the next request goes on a connection of its
    // own (fix round three).
    let mut client = world.client();
    let head = client
        .request(
            "POST",
            "/v1/runs",
            Some("a-long-token-value"),
            Some(r#"{"prompt":"x"}"#),
            None,
        )
        .expect("the head is read");
    assert_eq!(head.status(), 200, "the token, the run");
}
