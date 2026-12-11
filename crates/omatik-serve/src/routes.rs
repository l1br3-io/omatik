//! The routes. Every request is untrusted input: no handler indexes
//! into a path parameter, and every body is read into a typed struct
//! that refuses unknown fields, with a size the server caps before a
//! handler sees any of it.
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

#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::extract::{DefaultBodyLimit, FromRequest, Path, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware;
use axum::response::{IntoResponse, Json, Response};
use omatik_core::event::{Answer, RunStatus};
use omatik_core::run::{RunId, RunInput};
use omatik_store::prelude::{RunSummary, SummaryStatus};
use serde::Deserialize;
use tokio::sync::mpsc;

use crate::stream::{StreamSink, stream_body};
use crate::{
    ActiveRun, Inner, ServerAsk, WaitingQuestion, check_host, check_token, error_json,
    server_header,
};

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
        .route("/v1/runs/{run_id}/answer", axum::routing::post(answer))
        .route("/v1/runs/{run_id}/cancel", axum::routing::post(cancel))
        .route("/v1/runs/{run_id}/events", axum::routing::get(run_events))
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
    let built = match state.builder.build(&run, &cwd).await {
        Ok(built) => built,
        Err(message) => return error_json(StatusCode::BAD_REQUEST, message),
    };
    let cancel = omatik_core::adapter::Cancel::new();
    // The run's questions wait in its mailbox, and `/answer` takes
    // them from there to answer them. One question at a time: the
    // core asks about one call at a time, and the ask of the next
    // call waits until the mailbox has room again.
    let (questions, question_receiver) = mpsc::channel::<WaitingQuestion>(1);
    state.runs.lock().expect("the runs lock holds").insert(
        run.as_str().to_owned(),
        ActiveRun {
            cancel: cancel.clone(),
            questions: question_receiver,
            listener_gone: false,
        },
    );
    // The stream's channel goes into the sink, so that a listener
    // that is slow holds the run to its pace, and a client that is
    // gone is nobody listening, never a failure (trap A). One store
    // serves every run and both reading routes: the server's own,
    // whatever the builder built. The questions are the server's own
    // to ask: the server is the run's `Ask`, and it ends the wait of
    // a question whose listener is gone itself (trap C).
    let (events, event_receiver) = mpsc::channel::<String>(32);
    let mut adapters = built.adapters;
    adapters.sinks.push(Box::new(StreamSink::new(events)));
    adapters.store = Box::new(state.store.clone());
    adapters.ask = Some(Box::new(ServerAsk::new(
        Arc::clone(&state),
        run.as_str().to_owned(),
        questions,
    )));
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
        stream_body(
            event_receiver,
            state.quiet_interval,
            Arc::clone(&state),
            run.as_str().to_owned(),
        ),
    )
        .into_response()
}

/// The body of `POST /v1/runs/{run id}/answer`: `allow` or `deny`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AnswerBody {
    /// What the person answered.
    answer: Answer,
}

/// `POST /v1/runs/{run id}/answer`: the answer to the question the
/// run is waiting on. The run's `Ask` waits on it, and the tool runs
/// or is denied with `by: "ask"`.
async fn answer(
    State(state): State<Arc<Inner>>,
    Path(run_id): Path<String>,
    Body(body): Body<AnswerBody>,
) -> Response {
    // A run id of another shape is 400.
    let Some(run_id) = RunId::from_text(&run_id) else {
        return error_json(StatusCode::BAD_REQUEST, "not a run id");
    };
    // The question itself may still be on its way: the core hands it
    // over just after `permission.asked` goes out, so a client that
    // answers at once can be here first. The wait is bounded, and a
    // run whose question does not come is one with nothing waiting:
    // 409.
    let Some(waiting) = state.take_question(run_id.as_str()).await else {
        // No question came inside the wait, or the run is over: by
        // the rule for a run id in a path, a run that is not there is
        // 404, and one that is there with nothing waiting is 409.
        let there = state
            .runs
            .lock()
            .expect("the runs lock holds")
            .contains_key(run_id.as_str());
        return if there {
            error_json(StatusCode::CONFLICT, "no question is waiting")
        } else {
            error_json(StatusCode::NOT_FOUND, "no such run in progress")
        };
    };
    // One answer, one way back. If the run's ask is gone already, the
    // question is no longer waiting: 409, and the run has denied the
    // call by itself.
    let delivered = waiting.answer.send(body.answer).await;
    match delivered {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(_gone) => error_json(StatusCode::CONFLICT, "no question is waiting"),
    }
}

/// `POST /v1/runs/{run id}/cancel`: the run's cancel flag goes up,
/// and the run ends `stopped` at its next step. While a question
/// waits, it is denied first: the core hands `Ask` no cancel flag, so
/// the server ends the wait itself, and it owns both the question and
/// the cancel handle (question 59, trap C).
async fn cancel(State(state): State<Arc<Inner>>, Path(run_id): Path<String>) -> Response {
    // A run id of another shape is 400.
    let Some(run_id) = RunId::from_text(&run_id) else {
        return error_json(StatusCode::BAD_REQUEST, "not a run id");
    };
    let cancel = {
        let runs = state.runs.lock().expect("the runs lock holds");
        runs.get(run_id.as_str()).map(|entry| entry.cancel.clone())
    };
    // A run that is not there, or is over, is 404, by the rule for a
    // run id in a path.
    let Some(cancel) = cancel else {
        return error_json(StatusCode::NOT_FOUND, "no such run in progress");
    };
    cancel.cancel();
    // The question that waits is denied, so that the run is not left
    // in an ask while it stops. The wait for a question still on its
    // way is bounded.
    let _denied = state.deny_waiting_question(run_id.as_str()).await;
    StatusCode::ACCEPTED.into_response()
}

/// `GET /v1/runs`: the list of the store, newest first. The store
/// lists oldest first; a client reads a run's page from the newest
/// down.
async fn list_runs(State(state): State<Arc<Inner>>) -> Response {
    match state.store.list() {
        Ok(mut runs) => {
            runs.reverse();
            Json(runs_json(&runs)).into_response()
        }
        Err(error) => error_json(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

/// `GET /v1/runs/{run id}/events`: the stored events of one run, one
/// JSON per line, byte for byte what its session file holds — for a
/// client that lost the stream. The lines come through the core's
/// `Store` trait; the store's own reader is private to that crate.
async fn run_events(State(state): State<Arc<Inner>>, Path(run_id): Path<String>) -> Response {
    // A run id of another shape is 400.
    let Some(run_id) = RunId::from_text(&run_id) else {
        return error_json(StatusCode::BAD_REQUEST, "not a run id");
    };
    // A well-shaped id of a run the store does not list is 404. The
    // list is the store's own existence answer; a run it lists and
    // still cannot read back is the server's fault, and says so.
    let listed = match state.store.list() {
        Ok(runs) => runs.iter().any(|run| run.id == run_id.as_str()),
        Err(error) => {
            return error_json(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    if !listed {
        return error_json(StatusCode::NOT_FOUND, "no such run");
    }
    let lines = match omatik_core::adapter::Store::lines(&state.store, run_id.as_str()).await {
        Ok(lines) => lines,
        Err(error) => {
            return error_json(StatusCode::INTERNAL_SERVER_ERROR, error.message);
        }
    };
    let mut body = lines.join("\n");
    body.push('\n');
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        body,
    )
        .into_response()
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
        };
        let asked_ids = std::sync::Arc::clone(&builder.asked);
        start_with_parts(model, asked_ids, Box::new(builder)).await
    }

    /// Starts the server whose builder refuses every ask, with the
    /// message the refusals carry: what a client sees when the run
    /// cannot start (no model set, in the real binary).
    async fn start_refusing(message: &'static str) -> World {
        let model =
            FakeModelServer::start(Duration::from_secs(30)).expect("the fake model server starts");
        start_with_parts(
            model,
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
    fn read_stream(client: &mut Client) -> io::Result<(Vec<Received>, u64)> {
        let mut events = Vec::new();
        let mut comments: u64 = 0;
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
        let mut events = Vec::new();
        let mut comments: u64 = 0;
        let mut id = None;
        let mut event = None;
        let mut data = None;
        while let Some(line) = client.body_line()? {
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
        let last: Value =
            serde_json::from_str(lines.last().expect("the run's last event is stored"))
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
        let last =
            serde_json::from_str::<Value>(lines.last().expect("the run's last event is stored"))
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

    /// A body over 1 MiB is 413, before a handler sees any of it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_body_over_1_mib_is_413() {
        let world = start().await;
        let mut client = world.client();
        // The prompt alone is 100 KiB past the limit, so the whole
        // body is over it whatever the rest carries.
        let body = format!("{}{}", r#"{"prompt":""#, "a".repeat(1_100_000));
        let head = client
            .request("POST", "/v1/runs", None, Some(&body), None)
            .expect("the head is read");
        assert_eq!(head.status(), 413);
        assert_eq!(
            head.header("content-type"),
            Some("application/json"),
            "a message, not a stream"
        );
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
}
