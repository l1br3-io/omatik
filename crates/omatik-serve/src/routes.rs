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
use std::sync::atomic::Ordering;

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
    error_json_close, server_header,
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
                // A body over its limit is refused before the whole
                // body is read, and so is a content type that is not
                // JSON — the content type is looked at first, and the
                // body only then (axum 0.8.9, src/json.rs). Both end
                // the connection after the answer, and the head says
                // so.
                if status == StatusCode::PAYLOAD_TOO_LARGE
                    || status == StatusCode::UNSUPPORTED_MEDIA_TYPE
                {
                    Err(error_json_close(status, rejection.body_text()))
                } else {
                    Err(error_json(status, rejection.body_text()))
                }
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
    // The cancel flag is made before the builder is asked, so the
    // agent's servers hold the one flag of the run and a cancel
    // reaches them before they start (question 78 of the mcp spec).
    let cancel = omatik_core::adapter::Cancel::new();
    // The builder is asked before the first byte of the 200 goes
    // out: a problem it finds is 400 with its message, and no
    // stream (trap D).
    let built = match state.builder.build(&run, &cwd, &cancel).await {
        Ok(built) => built,
        Err(message) => return error_json(StatusCode::BAD_REQUEST, message),
    };
    // The run's questions wait in its mailbox, and `/answer` takes
    // them from there to answer them. One question at a time: the
    // core asks about one call at a time, and if the mailbox still
    // held one, the ask of the next call would refuse at once (its
    // `try_send` fails) and the call would be denied — which is why
    // the mailbox never really fills.
    let (questions, question_receiver) = mpsc::channel::<WaitingQuestion>(1);
    state.runs.lock().expect("the runs lock holds").insert(
        run.as_str().to_owned(),
        ActiveRun {
            cancel: cancel.clone(),
            questions: question_receiver,
            listener_gone: false,
            cancelled: false,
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
    let stream_cancel = cancel.clone();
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
    // `/cancel` for it find nothing. The counter of runs in progress
    // is taken down with the entry, so the host's Ctrl-C knows when
    // the last has ended.
    state.runs_open.fetch_add(1, Ordering::SeqCst);
    let runs = Arc::clone(&state);
    let run_id = run.clone();
    tokio::spawn(async move {
        let _ = omatik_core::run::run(input).await;
        runs.runs
            .lock()
            .expect("the runs lock holds")
            .remove(run_id.as_str());
        runs.runs_open.fetch_sub(1, Ordering::SeqCst);
    });
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/event-stream")],
        stream_body(
            event_receiver,
            state.quiet_interval,
            Arc::clone(&state),
            run.as_str().to_owned(),
            stream_cancel,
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
    // One cancel: the mark, the flag, and the deny of a question
    // already in the mailbox. A run that is not there, or is over,
    // is 404, by the rule for a run id in a path.
    if !state.cancel_run(run_id.as_str()).await {
        return error_json(StatusCode::NOT_FOUND, "no such run in progress");
    }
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

/// `GET /v1/runs/{run id}/events`: the complete lines of a run's
/// session file, one JSON per line — for a client that lost the
/// stream. A last line that is not complete (a crash wrote it) is
/// not served. The lines come through the core's `Store` trait; the
/// store's own reader is private to that crate.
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
mod tests;
