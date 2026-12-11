//! The routes. Every request is untrusted input: no handler indexes
//! into a path parameter, and every body is read into a typed struct
//! that refuses unknown fields, with a size the server caps before a
//! handler sees any of it. (The two clippy warnings of `SPEC.md`,
//! `clippy::indexing_slicing` and `clippy::arithmetic_side_effects`,
//! stand on this file from sv-3 on, when a handler first reads a run
//! id out of a path.)
//!
//! The five routes (SPEC-serve.md, "The routes"):
//!
//! | Method and path | Answer |
//! |---|---|
//! | `POST /v1/runs` | a stream of the run's events, server-sent |
//! | `POST /v1/runs/{run id}/answer` | 204 |
//! | `POST /v1/runs/{run id}/cancel` | 202 |
//! | `GET /v1/runs` | the list of runs, newest first |
//! | `GET /v1/runs/{run id}/events` | the stored events, one JSON per line |

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::extract::{DefaultBodyLimit, FromRequest, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware;
use axum::response::{IntoResponse, Json, Response};
use omatik_core::event::RunStatus;
use omatik_core::run::{RunId, RunInput};
use omatik_store::prelude::{RunSummary, SummaryStatus};
use serde::Deserialize;

use crate::stream::{StreamSink, stream_body};
use crate::{ActiveRun, Inner, check_host, check_token, error_json, server_header};

/// The most bytes a request body may hold. The layer is put on in
/// [`router`].
const BODY_LIMIT: usize = 1024 * 1024;

/// The routes, with their layers: the body limit, the `Server:`
/// header on every answer, the `Host` check, and the token check in
/// front of every handler.
pub(crate) fn router(state: Arc<Inner>) -> Router {
    Router::new()
        .route("/v1/runs", axum::routing::get(list_runs))
        .route("/v1/runs", axum::routing::post(start_run))
        .layer(middleware::from_fn_with_state(state.clone(), check_token))
        .layer(middleware::from_fn_with_state(state.clone(), check_host))
        .layer(middleware::from_fn(server_header))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(state)
}

/// The body of a request, read as JSON that must fit its type. Every
/// way it can be wrong is 400, with axum's own message for what it
/// was: text that is not JSON, a field of the wrong kind, a missing
/// field, an unknown field. Two answers stay as axum gives them: a
/// content type that is missing or not JSON is 415, and a body over
/// the limit is 413 — that one is the bytes rejection inside axum's
/// JSON rejection (axum-core 0.5.6), so only the 422 class is
/// rewritten here.
pub(crate) struct Body<T>(pub(crate) T);

impl<S, T> FromRequest<S> for Body<T>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(value)) => Ok(Self(value)),
            Err(rejection) => {
                let status = match rejection.status() {
                    StatusCode::UNPROCESSABLE_ENTITY => StatusCode::BAD_REQUEST,
                    other => other,
                };
                Err(error_json(status, rejection.body_text()))
            }
        }
    }
}

/// The body of `POST /v1/runs`, read into a type that refuses unknown
/// fields.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunBody {
    /// The user's text. Required.
    prompt: String,
    /// The working directory the run starts in. With none, the run
    /// starts in the directory the server itself runs in, as
    /// `omatik run` does without `--cwd`.
    cwd: Option<String>,
    /// The run to continue: the line of runs it continues is the
    /// conversation the new run starts from, oldest first.
    resume: Option<String>,
    /// How many turns the run may take. With none, the limit of the
    /// settings.
    max_turns: Option<u32>,
}

/// `POST /v1/runs`: a run is put together around its working
/// directory, held under the id the server made for it, and its
/// events go out as one server-sent event each, until
/// `run.completed`.
async fn start_run(State(state): State<Arc<Inner>>, Body(body): Body<RunBody>) -> Response {
    // A prompt that is blank is refused, the way `omatik run` refuses
    // one (question 61).
    if body.prompt.trim().is_empty() {
        return error_json(StatusCode::BAD_REQUEST, "the prompt is blank");
    }
    // The run's working directory: the body's, or the one the server
    // runs in. Nothing calls `set_current_dir`; the builder builds
    // the tools, the hooks and the instructions around the path.
    let cwd = match body.cwd.as_deref() {
        Some(cwd) => PathBuf::from(cwd),
        None => match std::env::current_dir() {
            Ok(cwd) => cwd,
            Err(error) => {
                return error_json(
                    StatusCode::BAD_REQUEST,
                    format!("the working directory cannot be read: {error}"),
                );
            }
        },
    };
    if !cwd.is_dir() {
        return error_json(
            StatusCode::BAD_REQUEST,
            format!("not a directory: {}", cwd.display()),
        );
    }
    // The line of runs the body's `resume` names, read back before
    // anything runs: a problem found before the run can start is 400
    // with a JSON message and no stream. A text that is no run id,
    // and a run the store does not have, are that kind of problem
    // too (question 71).
    let (resumed, conversation) = match body.resume.as_deref() {
        Some(resume) => match state.store.resume_from(resume) {
            Ok((resumed, conversation)) => (Some(resumed), conversation),
            Err(error) => return error_json(StatusCode::BAD_REQUEST, error.to_string()),
        },
        None => (None, Vec::new()),
    };
    // The run's id is made by the server, before the builder is
    // asked. A client learns it from `run.started`, the first event
    // of the stream, and calls `/answer` or `/cancel` with it, so
    // the run is held under the id before the first event goes out
    // (trap B).
    let run = RunId::random();
    // The builder is asked before the first byte of the 200 goes
    // out: a problem it finds is 400 with its message, and no
    // stream (trap D).
    let built = match state.builder.build(&cwd).await {
        Ok(built) => built,
        Err(message) => return error_json(StatusCode::BAD_REQUEST, message),
    };
    let cancel = omatik_core::adapter::Cancel::new();
    state.runs.lock().expect("the runs lock holds").insert(
        run.as_str().to_owned(),
        ActiveRun {
            cancel: cancel.clone(),
        },
    );
    // The stream's channel goes into the sink, so that a listener
    // that is slow holds the run to its pace, and a client that is
    // gone is nobody listening, never a failure (trap A). One store
    // serves every run and both reading routes: the server's own,
    // whatever the builder built.
    let (events, event_receiver) = tokio::sync::mpsc::channel::<String>(32);
    let mut adapters = built.adapters;
    adapters.sinks.push(Box::new(StreamSink::new(events)));
    adapters.store = Box::new(state.store.clone());
    let input = RunInput {
        adapters,
        conversation,
        resumed,
        prompt: body.prompt,
        run: run.clone(),
        cwd: cwd.display().to_string(),
        model: built.model,
        turn_limit: body.max_turns.unwrap_or(built.turn_limit),
        secrets: built.secrets,
        clock: built.clock,
        cancel,
    };
    // The run stands alone: its own question, its own cancel handle,
    // its own stream; any number can be active at once. When it is
    // over, it is not held under its id any more, so `/answer` and
    // `/cancel` for it find nothing.
    let runs = Arc::clone(&state);
    let run_id = run.clone();
    tokio::spawn(async move {
        let _ = omatik_core::run::run(input).await;
        runs.runs
            .lock()
            .expect("the runs lock holds")
            .remove(run_id.as_str());
    });
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/event-stream")],
        stream_body(event_receiver, state.quiet_interval),
    )
        .into_response()
}

/// `GET /v1/runs`: the list of the store. Newest first from sv-5 on;
/// the order is that task's to settle, with its test.
async fn list_runs(State(state): State<Arc<Inner>>) -> Response {
    match state.store.list() {
        Ok(runs) => Json(runs_json(&runs)).into_response(),
        Err(error) => error_json(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

/// The list of runs, as the client reads it: what the store's list
/// gives, one object per run, and the status as its word.
fn runs_json(runs: &[RunSummary]) -> serde_json::Value {
    serde_json::Value::Array(
        runs.iter()
            .map(|run| {
                serde_json::json!({
                    "id": run.id,
                    "started_at": run.started_at,
                    "cwd": run.cwd,
                    "model": run.model,
                    "status": status_text(run.status),
                })
            })
            .collect(),
    )
}

/// How a run stands, as one word.
fn status_text(status: SummaryStatus) -> &'static str {
    match status {
        SummaryStatus::Ended(RunStatus::Completed) => "completed",
        SummaryStatus::Ended(RunStatus::Stopped) => "stopped",
        SummaryStatus::Ended(RunStatus::Limit) => "limit",
        SummaryStatus::Ended(RunStatus::Failed) => "failed",
        SummaryStatus::Incomplete => "incomplete",
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::net::SocketAddr;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use omatik_core::adapter::{BoxFut, Clock, Store as _};
    use omatik_core::event::{
        Event, Kind, MessageCompleted, Prompt, RunCompleted, RunStarted, RunStatus,
    };
    use omatik_core::run::Adapters;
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
    }

    impl AgentBuilder for TestBuilder {
        fn build(&self, cwd: &Path) -> BoxFut<'static, Result<BuiltAgent, String>> {
            let address = self.address;
            let cwd = cwd.to_path_buf();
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
                let placeholder = SessionStore::open(cwd.join("placeholder-store"))
                    .map_err(|error| error.to_string())?;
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
                    clock: Box::new(TestClock),
                })
            })
        }
    }

    /// The clock of the tests: every event of every run is stamped
    /// with the same moment, so a test reads them without knowing
    /// when it ran (the trait is one method).
    struct TestClock;

    impl Clock for TestClock {
        fn now_ms(&self) -> u64 {
            1_765_300_000_000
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
                builder: Box::new(TestBuilder {
                    address: model.address(),
                }),
                token: None,
                quiet_interval: QUIET,
            },
        ));
        World {
            model,
            store,
            _work: work_dir,
            work,
            address,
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
                "total_tokens": input + output,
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
                    delay: PAUSE,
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
    fn read_stream(client: &mut Client) -> io::Result<(Vec<Received>, u64)> {
        let mut events = Vec::new();
        let mut comments = 0;
        let mut id = None;
        let mut event = None;
        let mut data = None;
        while let Some(line) = client.body_line()? {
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
                comments += 1;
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
        assert_eq!(session, format!("{}\n", data_lines.join("\n")));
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
        for (name, body) in [
            ("no prompt at all", "{}"),
            ("a blank prompt", r#"{"prompt":"   "}"#),
            ("an unknown field", r#"{"prompt":"x","nope":1}"#),
            ("a prompt of the wrong kind", r#"{"prompt":5}"#),
            (
                "a cwd that is not a directory",
                r#"{"prompt":"x","cwd":"/definitely/not/a/directory"}"#,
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
                message.contains("error"),
                "{name}: the message names what went wrong: {message}"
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
        let request = &world.model.requests()[0];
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
}
