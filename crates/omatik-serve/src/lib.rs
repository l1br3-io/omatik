//! `omatik serve`: the server that starts runs and streams their events,
//! so that other programs can drive omatik (requirement 8).
//!
//! The server is the contract between the core and its clients. A client
//! that knows only the routes and the stream can start a run, follow its
//! events, answer its questions, cancel it, and read an old run back.
//! One server-sent event per omatik event, and the event line unchanged
//! in `data`: one format serves a script, a session file, and a client
//! on the network.
//!
//! The server does not put an agent together itself: the binary hands
//! [`AgentBuilder`] in, built on its `assemble()`, and for each run the
//! server adds what is its own — the question, the cancel handle, and
//! the stream. So this crate depends on `omatik-core` and `omatik-store`
//! only; a dependency on the `omatik` crate would be a cycle, and cargo
//! refuses it.
//!
//! Every request is untrusted. A body is at most 1 MiB and is read into
//! typed structs that refuse unknown fields; a run id must have the
//! shape of one; the token of an address others can reach is compared
//! in constant time; and the server reports the omatik version in
//! `Server:` and nothing else about the machine. A server never starts
//! without a token on an address that is not loopback.

#![warn(missing_docs)]

pub mod guard;

mod routes;
mod stream;

#[cfg(feature = "testing")]
pub mod tcp;

#[cfg(test)]
mod testdir;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;

use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Json, Response};
use omatik_core::adapter::{AdapterError, Ask, AskQuestion, BoxFut, Cancel, Clock};
use omatik_core::event::Answer;
use omatik_core::run::{Adapters, RunId};
use omatik_core::secrets::Secrets;
use omatik_store::SessionStore;
use tokio::sync::mpsc;

pub mod prelude {
    //! The items a user of `omatik-serve` almost always names.

    pub use crate::guard::{Guard, Refusal, guard};
    pub use crate::{AgentBuilder, BuiltAgent, ServeError, ServeParts, serve};
}

/// What the server reports about itself in `Server:`, and nothing else
/// about the machine.
const SERVER_HEADER: &str = concat!("omatik/", env!("CARGO_PKG_VERSION"));

/// The door the host keeps while the server serves: cancel every run
/// in progress, and end serving. The host of `omatik serve` holds one
/// for its interrupt target — the first Ctrl-C cancels every run, and
/// when the last has ended (within a bound) serving ends — and a test
/// can hold one to stop its server.
#[derive(Clone)]
pub struct ServeControl {
    /// The end-of-serving signal: `true` means the server is to stop
    /// and return.
    stop: watch::Sender<bool>,
    /// The request that every run in progress be cancelled: the
    /// server applies it to its registry. A request that lands while
    /// the server is mid-apply is folded into the one it is applying —
    /// cancelling twice cancels once, and that is the whole of it.
    cancel_all: watch::Sender<bool>,
    /// How many runs are in progress: one added when a run's task is
    /// spawned, one taken when it has ended, whatever its end.
    runs_open: Arc<AtomicUsize>,
}

impl ServeControl {
    /// A control that has cancelled nothing and stopped nothing.
    pub fn new() -> Self {
        let (stop, _stop_receiver) = watch::channel(false);
        let (cancel_all, _cancel_all_receiver) = watch::channel(false);
        Self {
            stop,
            cancel_all,
            runs_open: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Cancels every run in progress, the way `/cancel` cancels one:
    /// each run's ask refuses, the run reaches its next step and ends
    /// `stopped` — a run whose client reads nothing ends too
    /// (question 74). A request asked before the server serves is
    /// stored, not lost: the applier reads the value it starts from,
    /// not only the changes after it (fix round three).
    pub fn cancel_all_runs(&self) {
        // `send_replace` stores the value whether a receiver is there
        // or not: the request is never dropped for having come early.
        self.cancel_all.send_replace(true);
    }

    /// Ends serving: the server stops taking requests and returns. A
    /// stop asked before the server serves is stored, not lost, the
    /// same way (fix round three).
    pub fn stop_serving(&self) {
        self.stop.send_replace(true);
    }

    /// A receiver of the cancel-every-run request, for a test that
    /// builds an `Inner` of its own.
    #[cfg(test)]
    pub(crate) fn subscribe_cancel_all(&self) -> watch::Receiver<bool> {
        self.cancel_all.subscribe()
    }

    /// Waits until the host stops serving. The value is looked at
    /// first: a stop asked before this wait began ends it at once,
    /// not only a change after it (fix round three).
    pub(crate) async fn wait_for_stop(&self) {
        let mut stop = self.stop.subscribe();
        if *stop.borrow_and_update() {
            return;
        }
        let _changed = stop.changed().await;
    }

    /// How many runs are in progress.
    pub fn runs_in_progress(&self) -> usize {
        self.runs_open.load(Ordering::SeqCst)
    }

    /// Waits until no run is in progress, or until the bound passes:
    /// `true` when every run has ended, `false` when the bound passed
    /// first.
    pub async fn wait_until_runs_have_ended(&self, bound: Duration) -> bool {
        let deadline = std::time::Instant::now()
            .checked_add(bound)
            .expect("the bound fits the clock");
        while self.runs_in_progress() > 0 {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(POLL_FOR_RUNS).await;
        }
        true
    }
}

impl Default for ServeControl {
    fn default() -> Self {
        Self::new()
    }
}

/// What the server is handed, once, when it is built: the store every
/// run and both reading routes share, the builder of an agent, the
/// token, the interval of the quiet line, and the host's control.
pub struct ServeParts {
    /// The store of runs. It is `Clone` (a root path), so this one
    /// store serves every run and both reading routes, and a stored
    /// run is what a stream has carried.
    pub store: SessionStore,
    /// Puts the agent of a run together around the run's working
    /// directory.
    pub builder: Box<dyn AgentBuilder>,
    /// The token every request answers to, when one was handed in:
    /// `check_token` asks for it on every route, whatever the address
    /// listens on. The guard refuses a start without one on an
    /// address that is not loopback.
    pub token: Option<String>,
    /// How long a stream may stay quiet before the comment line goes
    /// out, so a proxy does not close it. The binary hands 15 seconds;
    /// a test hands less.
    pub quiet_interval: Duration,
    /// The host's door: cancel every run, end serving.
    pub control: ServeControl,
}

/// Puts the agent of one run together, around the run's working
/// directory. The run's id goes with the ask: the binary's builder is
/// built on its `assemble()`, which hands the id to the hooks — a
/// hook's input JSON names the run by it — and the run is stored
/// under it, so the id a hook is told is the id the stream names and
/// the file is named by. The binary hands its own builder in, built
/// on its `assemble()`; a test hands in one built on the fake model
/// server. The builder is asked before a run's first byte goes out:
/// an answer that refuses becomes a 400 with its message, and no
/// stream.
pub trait AgentBuilder: Send + Sync {
    /// Builds the agent for the run `run` in the working directory
    /// `cwd`, with the run's cancel flag, made before the builder is
    /// asked, so the agent's servers hold the one flag of the run and
    /// a cancel reaches them before they start (question 78 of the
    /// mcp spec). The `Err` text is the message the 400 carries: what
    /// went wrong before the run could start (no model set, a broken
    /// `omatik.toml`).
    fn build(
        &self,
        run: &RunId,
        cwd: &std::path::Path,
        cancel: &omatik_core::adapter::Cancel,
    ) -> BoxFut<'static, Result<BuiltAgent, String>>;
}

/// What a builder hands back for one run: the adapters that are the
/// agent's own, and the fixed parts the run takes.
pub struct BuiltAgent {
    /// The adapters, as the builder built them. The server puts its
    /// own store in — one store serves every run and both reading
    /// routes — answers `ask` itself, and adds the stream's sink to
    /// what the builder built.
    pub adapters: Adapters,
    /// The model the run talks to, as the events name it.
    pub model: String,
    /// The turn limit a run takes when its request names none: the
    /// limit of the settings the builder was made from.
    pub turn_limit: u32,
    /// The secret values to mask everywhere the run writes.
    pub secrets: Secrets,
    /// The clock the run's events are stamped with. The only wall
    /// clock of the workspace is in the `omatik` crate, which this
    /// crate cannot name, so it travels with the builder's answer; a
    /// test's builder hands in one of its own.
    pub clock: Box<dyn Clock>,
}

/// Everything that can stop the server before or while it serves.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// The guard refused to listen on the address: it is not loopback,
    /// and no token was given.
    #[error(transparent)]
    Refusal(#[from] guard::Refusal),
    /// The listener's address could not be read, or serving stopped.
    #[error("the server could not serve: {source}")]
    Io {
        /// What the operating system said.
        #[from]
        source: std::io::Error,
    },
}

/// Applies the cancel-every-run request once: every run in progress
/// is marked cancelled and its cancel handle set, the way `/cancel`
/// marks and cancels one, and the question each waits on is refused.
/// The marks go on and the handles come out under one hold of the
/// lock; the cancels and the denies happen after it, so the future is
/// one another thread can drive.
async fn apply_cancel_all(state: &Arc<Inner>) {
    let (cancels, runs) = {
        let mut runs = state.runs.lock().expect("the runs lock holds");
        let mut cancels = Vec::new();
        for (run, entry) in runs.iter_mut() {
            entry.cancelled = true;
            cancels.push((run.clone(), entry.cancel.clone()));
        }
        (cancels, runs.keys().cloned().collect::<Vec<_>>())
    };
    for (_, cancel) in &cancels {
        cancel.cancel();
    }
    for run in &runs {
        let _denied = state.deny_waiting_question(run).await;
    }
}

/// Builds the server on a listener the caller already has and serves
/// until the listener is done. The guard decides first, on the address
/// the listener is on: a listener that is not loopback and was given
/// no token is refused, and nothing is served. A token that is empty
/// or made of blanks only counts as no token: on a loopback address no
/// request is asked for one, and on any other address the guard
/// refuses it.
///
/// # Errors
/// [`ServeError::Refusal`] before anything is served, and
/// [`ServeError::Io`] when the address cannot be read or serving
/// stops.
pub async fn serve(listener: tokio::net::TcpListener, parts: ServeParts) -> Result<(), ServeError> {
    // The guard decides before anything is served: an address that is
    // not loopback and was given no token is a refusal.
    let address = listener.local_addr()?;
    guard::guard(address, parts.token.clone())?;
    // On a loopback address a token that is empty or made of blanks only
    // counts as no token (question 75: an empty token is no token): no
    // request is asked for one. On an address that is not loopback the
    // guard refused such a token just now, and a usable one given on
    // loopback stays, honoured.
    let token = match parts.token {
        Some(token) if address.ip().is_loopback() && guard::is_no_token(&token) => None,
        other => other,
    };
    let state = Arc::new(Inner {
        store: parts.store,
        builder: parts.builder,
        token,
        quiet_interval: parts.quiet_interval,
        runs: Mutex::new(HashMap::new()),
        runs_open: Arc::clone(&parts.control.runs_open),
        cancel_all: parts.control.cancel_all.subscribe(),
    });
    // The host's cancel-every-run request is applied here: each run
    // in progress is marked and cancelled the way `/cancel` marks and
    // cancels one. A request that lands mid-apply is folded into it —
    // cancelling twice cancels once.
    let applier_state = Arc::clone(&state);
    let mut cancel_all = state.cancel_all.clone();
    tokio::spawn(async move {
        loop {
            // A cancel-all asked before the server served stands: the
            // value is looked at before the wait, not only the
            // changes after it (fix round three).
            if *cancel_all.borrow_and_update() {
                apply_cancel_all(&applier_state).await;
            }
            if cancel_all.changed().await.is_err() {
                break;
            }
        }
    });
    let server = axum::serve(listener, routes::router(state));
    // Serving ends when the listener is done, or when the host stops
    // it (the first Ctrl-C of `omatik serve`, after every run has
    // ended within its bound).
    tokio::select! {
        done = server => {
            done?;
        }
        _ = parts.control.wait_for_stop() => {}
    }
    Ok(())
}

/// What every handler and middleware sees: the parts the server was
/// built from. A run in progress joins here with its own question, its
/// own cancel handle and its own stream, and stands alone.
struct Inner {
    store: SessionStore,
    /// Puts the agent of a run together; the route that starts a run
    /// asks it before the run's first byte goes out.
    builder: Box<dyn AgentBuilder>,
    /// The token every request answers to, when one was handed in. The
    /// guard refuses a non-loopback start without one; a token handed
    /// in on loopback is checked all the same, because the one who
    /// handed it in asked for it, and it is what a test can reach.
    token: Option<String>,
    /// How long a stream may stay quiet before the comment line goes
    /// out.
    quiet_interval: Duration,
    /// Every run in progress, held under the id the server made for
    /// it, from before its first event to its end.
    runs: Mutex<HashMap<String, ActiveRun>>,
    /// How many runs are in progress, shared with the host's control:
    /// one added when a run's task is spawned, one taken when it has
    /// ended, whatever its end.
    runs_open: Arc<AtomicUsize>,
    /// The cancel-every-run request the host holds the other end of;
    /// the server applies it in its applier task.
    cancel_all: watch::Receiver<bool>,
}

/// One run in progress, held under its id from before its first event
/// goes out to its end: the flag `/cancel` sets, the mailbox the
/// questions wait in, whether the stream's listener is still there,
/// and whether the run was cancelled.
pub(crate) struct ActiveRun {
    /// The flag that ends the run `stopped` at its next step, set by
    /// `cancel_run`.
    pub(crate) cancel: Cancel,
    /// The questions a person is being asked, one at a time: the
    /// server is the run's `Ask`, a question waits until `/answer`
    /// comes, and `/answer` takes the question from here to answer
    /// it.
    pub(crate) questions: mpsc::Receiver<WaitingQuestion>,
    /// Whether the client that watched the stream is gone. The ask
    /// reads it when a question comes up, so no call is left waiting
    /// for a person who is not there; the stream's pump sets it when
    /// the listener is gone.
    pub(crate) listener_gone: bool,
    /// Whether the run was cancelled. The ask reads it as it reads
    /// `listener_gone`: a cancelled run asks no more, so a question
    /// that comes late is refused instead of waiting in the mailbox
    /// for an answer nobody will give (the readers' round, question
    /// 74's other half). `cancel_run` sets it under the runs lock.
    pub(crate) cancelled: bool,
}

/// One question waiting for its answer. The question itself is not
/// carried here: it went out as `permission.asked` before the ask
/// came, and the client reads it from the stream. The mailbox carries
/// the one way the answer goes back.
pub(crate) struct WaitingQuestion {
    /// The answer `/answer` sends; dropping it without a send denies
    /// the call, which is how a question whose nobody is gone is
    /// answered.
    pub(crate) answer: mpsc::Sender<Answer>,
}

/// The server's own `Ask`, one per run: the question goes to the
/// run's mailbox, and the ask waits on the answer until `/answer`
/// sends one. The core hands `Ask` no cancel flag, and owns neither
/// the question nor the answer: the server owns both, and ends the
/// wait itself when it must (a client gone, a cancel).
pub(crate) struct ServerAsk {
    /// The server, for the one look at the run's listener flag that
    /// goes with the send of the question.
    state: Arc<Inner>,
    /// The run this ask belongs to.
    run: String,
    /// The sender of the run's mailbox. The receiver stays in the
    /// run's entry in the registry, where `/answer` takes the
    /// question from.
    questions: mpsc::Sender<WaitingQuestion>,
}

impl ServerAsk {
    /// The ask of one run, on the mailbox its `/answer` reads.
    pub(crate) fn new(
        state: Arc<Inner>,
        run: String,
        questions: mpsc::Sender<WaitingQuestion>,
    ) -> Self {
        Self {
            state,
            run,
            questions,
        }
    }
}

impl Ask for ServerAsk {
    fn ask(&self, _question: &AskQuestion) -> BoxFut<'static, Result<Answer, AdapterError>> {
        // One answer, one way back: `/answer` sends it through this
        // channel, and a channel dropped with no send is nobody
        // answering, which the core treats as a deny.
        let (answer, mut answer_receiver) = mpsc::channel(1);
        let waiting = WaitingQuestion { answer };
        let questions = self.questions.clone();
        let state = Arc::clone(&self.state);
        let run = self.run.clone();
        Box::pin(async move {
            // The question goes into the mailbox only while the run's
            // listener is there and the run is not cancelled, and the
            // flags and the send happen under one hold of the lock: a
            // listener that goes, or a cancel that lands, at the same
            // moment either finds the question in the mailbox and
            // denies it, or is marked first and the ask is refused
            // here. Nothing waits without one of the three.
            let accepted = {
                let mut runs = state.runs.lock().expect("the runs lock holds");
                match runs.get_mut(run.as_str()) {
                    // The mailbox holds at most one question, and the
                    // core asks one call at a time.
                    Some(entry) if !entry.listener_gone && !entry.cancelled => {
                        questions.try_send(waiting).is_ok()
                    }
                    Some(_) | None => false,
                }
            };
            if !accepted {
                // The listener is gone, the run is cancelled, or the
                // run is over: nobody is there to answer.
                return Err(AdapterError::new("nobody is there to answer"));
            }
            match answer_receiver.recv().await {
                Some(answer) => Ok(answer),
                None => Err(AdapterError::new("nobody is there to answer")),
            }
        })
    }
}

/// How long a taker waits for a question that is still on its way.
/// The core hands the question over just after `permission.asked`
/// goes out, so a taker that starts at once can be there first; a
/// wait longer than this is a run with nothing waiting, and gets no
/// answer.
pub(crate) const QUESTION_WAIT: Duration = Duration::from_secs(1);

/// How long one poll of the mailbox rests before it looks again.
const QUESTION_POLL: Duration = Duration::from_millis(10);

/// How long one poll for the last run to end rests before it looks
/// again.
const POLL_FOR_RUNS: Duration = Duration::from_millis(100);

impl Inner {
    /// Marks the run's listener gone: no question asked from here on
    /// is left waiting, for nobody is there to answer one.
    pub(crate) fn mark_listener_gone(&self, run: &str) {
        if let Some(entry) = self.runs.lock().expect("the runs lock holds").get_mut(run) {
            entry.listener_gone = true;
        }
    }

    /// Cancels one run: the mark goes on its entry under the runs
    /// lock (so a question that comes after this is refused by the
    /// ask itself), the run's cancel flag goes up, and a question
    /// already in the mailbox is denied at the first look. `/cancel`
    /// is its one caller. The first Ctrl-C of `omatik serve` cancels
    /// every run through `apply_cancel_all`, which does the same three
    /// things for each run by itself: all the marks under one hold of
    /// the lock, then the flags, then the questions. Answers whether
    /// the run was there.
    pub(crate) async fn cancel_run(&self, run: &str) -> bool {
        let cancel = {
            let mut runs = self.runs.lock().expect("the runs lock holds");
            let Some(entry) = runs.get_mut(run) else {
                return false;
            };
            entry.cancelled = true;
            Some(entry.cancel.clone())
        };
        if let Some(cancel) = cancel {
            cancel.cancel();
        }
        let _denied = self.deny_waiting_question(run).await;
        true
    }

    /// Takes the question the run waits on, waiting a bounded time
    /// for one still on its way. The mailbox's receiver stays in the
    /// run's entry, and the lock is held only for the one look, so a
    /// question that comes while this waits is still seen.
    pub(crate) async fn take_question(&self, run: &str) -> Option<WaitingQuestion> {
        let deadline = std::time::Instant::now() + QUESTION_WAIT;
        loop {
            let taken = {
                let mut runs = self.runs.lock().expect("the runs lock holds");
                match runs.get_mut(run) {
                    Some(entry) => entry.questions.try_recv().ok(),
                    // The run is over, and its questions with it.
                    None => return None,
                }
            };
            if taken.is_some() || std::time::Instant::now() >= deadline {
                return taken;
            }
            tokio::time::sleep(QUESTION_POLL).await;
        }
    }

    /// Denies the question the run waits on, if one is there at the
    /// first look: the answer `Deny` goes back through the mailbox,
    /// the core denies the call with `by: "ask"`, and the run goes
    /// on. A question that comes later is refused by the mark the
    /// caller set (`listener_gone` or `cancelled`), so one look is
    /// the whole of it.
    pub(crate) async fn deny_waiting_question(&self, run: &str) -> bool {
        let taken = {
            let mut runs = self.runs.lock().expect("the runs lock holds");
            runs.get_mut(run)
                .and_then(|entry| entry.questions.try_recv().ok())
        };
        match taken {
            // The ask of a marked run never lands, so the asker of
            // this question is gone with the run; a send that fails
            // means nothing waits on the answer.
            Some(waiting) => waiting.answer.send(Answer::Deny).await.is_ok(),
            None => false,
        }
    }
}

/// The one answer every handler makes of something that went wrong: a
/// JSON message and the status it named.
pub(crate) fn error_json(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(serde_json::json!({ "error": message.into() }))).into_response()
}

/// An error that is written before the request's body was read: the
/// 401 of the token, the 403 of the `Host`, and the 413 of a body
/// over its limit. The server stops reading and ends the connection
/// after the answer, and this header is what says so, so a client
/// sends its next request on a connection of its own. Without the
/// header, whether the connection ends is the race of the server
/// library's drain against the client's write (hyper 1.13.1,
/// `poll_drain_or_close_read`).
pub(crate) fn error_json_close(status: StatusCode, message: impl Into<String>) -> Response {
    let mut response = error_json(status, message);
    response
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    response
}

/// The token check: when a token was handed in, every request needs
/// `Authorization: Bearer <token>`, compared in constant time. With
/// none handed in, nothing is checked: a loopback server needs no
/// token, and a non-loopback one was refused at the start. A token
/// that is empty or made of blanks only is no token here too: `serve`
/// takes it out on loopback before the server is built.
pub(crate) async fn check_token(
    State(state): State<Arc<Inner>>,
    request: Request,
    next: Next,
) -> Response {
    if let Some(expected) = &state.token {
        let presented = request
            .headers()
            .get("authorization")
            .and_then(|value| value.to_str().ok());
        if !guard::authorizes(expected, presented) {
            // Written before the body is read: the connection ends
            // after it, and the head says so.
            let mut response = error_json_close(
                StatusCode::UNAUTHORIZED,
                "a token is required: Authorization: Bearer <token>",
            );
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
            return response;
        }
    }
    next.run(request).await
}

/// The `Host` check: without a token, only a loopback name is
/// answered, so a page cannot drive the server through a name whose
/// owner makes it land on 127.0.0.1 (question 73). With a token, any
/// `Host` is answered: the token is the protection. A missing `Host`
/// counts as a name that is not loopback.
pub(crate) async fn check_host(
    State(state): State<Arc<Inner>>,
    request: Request,
    next: Next,
) -> Response {
    if state.token.is_none() {
        let host = request
            .headers()
            .get("host")
            .and_then(|value| value.to_str().ok());
        if !guard::host_is_loopback(host) {
            // Written before the body is read: the connection ends
            // after it, and the head says so.
            return error_json_close(
                StatusCode::FORBIDDEN,
                "a Host that is not loopback needs a token: Authorization: Bearer <token>",
            );
        }
    }
    next.run(request).await
}

/// The `Server:` header on every answer: the omatik version, and
/// nothing else about the machine.
pub(crate) async fn server_header(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::SERVER, HeaderValue::from_static(SERVER_HEADER));
    response
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::sync::mpsc;

    use omatik_core::adapter::{Ask as _, AskQuestion, BoxFut};
    use omatik_core::event::Rule;
    use omatik_store::SessionStore;

    use crate::tcp::Client;
    use crate::testdir::TestDir;
    use crate::{AgentBuilder, BuiltAgent, Inner, ServeParts, ServerAsk, WaitingQuestion, serve};

    use super::{ActiveRun, Cancel};

    /// The quiet interval a test hands in: short, so a stream test
    /// never waits near its own bound.
    const QUIET: Duration = Duration::from_millis(50);

    /// A builder that refuses: no test of this module starts a run.
    struct NoBuilder;

    impl AgentBuilder for NoBuilder {
        fn build(
            &self,
            _run: &omatik_core::run::RunId,
            _cwd: &std::path::Path,
            _cancel: &omatik_core::adapter::Cancel,
        ) -> BoxFut<'static, Result<BuiltAgent, String>> {
            Box::pin(std::future::ready(Err(
                "no test of this module builds an agent".to_owned(),
            )))
        }
    }

    /// The server a test started, and the directory its store keeps
    /// its sessions in. The server task ends when the value drops;
    /// every process the test starts ends with the test.
    struct Running {
        _home: TestDir,
        address: SocketAddr,
        task: tokio::task::JoinHandle<Result<(), crate::ServeError>>,
    }

    impl Running {
        /// A client of the server, with a bound on one read: a wrong
        /// design fails instead of hanging.
        fn client(&self) -> Client {
            Client::connect(self.address, Duration::from_secs(5)).expect("the client connects")
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    /// A stop asked before the server serves is not lost: the
    /// interrupt watcher can land between `ServeControl::new()` and
    /// `serve`, and a Ctrl-C there cancels nothing (no run can be in
    /// progress) and asks for the stop at once. The server ends (fix
    /// round three).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stop_asked_before_serving_ends_the_server() {
        let home = TestDir::new();
        let store = SessionStore::open(home.path()).expect("the store opens");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("the listener binds");
        let control = crate::ServeControl::new();
        control.stop_serving();
        let serving = tokio::spawn(serve(
            listener,
            ServeParts {
                store,
                builder: Box::new(NoBuilder),
                token: None,
                quiet_interval: QUIET,
                control,
            },
        ));
        let ended = tokio::time::timeout(Duration::from_secs(2), serving).await;
        match ended {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => panic!("the server ended with an error: {error}"),
            Ok(Err(join)) => panic!("the serving task panicked or was cancelled: {join}"),
            Err(_elapsed) => {
                panic!("the stop asked before serving is not lost: the server did not end")
            }
        }
    }

    /// Starts the server on 127.0.0.1 with port 0: no token, or one.
    async fn start(token: Option<&str>) -> Running {
        let home = TestDir::new();
        let store = SessionStore::open(home.path()).expect("the store opens");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("the listener binds");
        let address = listener.local_addr().expect("the address is read");
        let task = tokio::spawn(serve(
            listener,
            ServeParts {
                store,
                builder: Box::new(NoBuilder),
                token: token.map(str::to_owned),
                quiet_interval: QUIET,
                control: crate::ServeControl::new(),
            },
        ));
        Running {
            _home: home,
            address,
            task,
        }
    }

    /// `GET /v1/runs` on loopback with no token is 200, with an empty
    /// list.
    ///
    /// Two workers, not one: the test's own thread stands in a plain
    /// read of the socket while the server answers, and a runtime of
    /// one worker could never drive both.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_get_of_the_runs_on_loopback_with_no_token_is_200_with_an_empty_list() {
        let server = start(None).await;
        let mut client = server.client();
        let head = client
            .request("GET", "/v1/runs", None, None, None)
            .expect("the head is read");
        assert_eq!(head.status(), 200);
        let body = client.body_bytes().expect("the body is read");
        assert_eq!(body, b"[]", "no run is in the store yet");
    }

    /// With a token: 401 without it, and 200 with it. `Server:` says
    /// `omatik/<version>`, and nothing else about the machine.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn with_a_token_a_request_without_it_is_401_and_with_it_is_200() {
        let server = start(Some("a-long-token-value")).await;

        // Each request after a 401 goes on a connection of its own:
        // the 401 ends the connection after its answer (fix round
        // three).
        let mut client = server.client();
        let head = client
            .request("GET", "/v1/runs", None, None, None)
            .expect("the head is read");
        assert_eq!(head.status(), 401, "no token, no answer");
        assert_eq!(
            head.header("www-authenticate"),
            Some("Bearer"),
            "the 401 names its challenge (RFC 7235, section 3.1)"
        );

        let mut client = server.client();
        let head = client
            .request("GET", "/v1/runs", Some("wrong-token"), None, None)
            .expect("the head is read");
        assert_eq!(head.status(), 401, "a wrong token, no answer");
        assert_eq!(
            head.header("www-authenticate"),
            Some("Bearer"),
            "the 401 names its challenge here too"
        );

        let mut client = server.client();
        let head = client
            .request("GET", "/v1/runs", Some("a-long-token-value"), None, None)
            .expect("the head is read");
        assert_eq!(head.status(), 200, "the right token, the list");
        let server_header = head
            .header("server")
            .expect("the Server header is on the answer");
        assert_eq!(
            server_header,
            concat!("omatik/", env!("CARGO_PKG_VERSION")),
            "the version, and nothing else"
        );
        let body = client.body_bytes().expect("the body is read");
        assert_eq!(body, b"[]");
    }

    /// Without a token, a request whose `Host` names something that is
    /// not loopback is refused before any handler runs: a page must
    /// not drive the server through a name that lands on 127.0.0.1
    /// (question 73).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn without_a_token_a_request_with_a_host_that_is_not_loopback_is_403() {
        let server = start(None).await;
        let mut client = server.client();
        let head = client
            .request("GET", "/v1/runs", None, None, Some("evil.example"))
            .expect("the head is read");
        assert_eq!(head.status(), 403, "a host that is not loopback, no token");
    }

    /// On a loopback address a token that is empty or made of blanks
    /// only counts as no token (question 75: an empty token is no
    /// token): a request without `Authorization` is 200, and a request
    /// whose `Host` is not loopback is 403, as on a server that was
    /// given no token.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn on_loopback_a_token_that_is_empty_or_blanks_counts_as_no_token() {
        for blanks in ["", "   "] {
            let server = start(Some(blanks)).await;
            let mut client = server.client();
            let head = client
                .request("GET", "/v1/runs", None, None, None)
                .expect("the head is read");
            assert_eq!(head.status(), 200, "no token is asked for: {blanks:?}");
            let body = client.body_bytes().expect("the body is read");
            assert_eq!(body, b"[]", "no run is in the store yet");

            // The 403 ends the connection after its answer: the request
            // goes on a connection of its own.
            let mut client = server.client();
            let head = client
                .request("GET", "/v1/runs", None, None, Some("evil.example"))
                .expect("the head is read");
            assert_eq!(
                head.status(),
                403,
                "a host that is not loopback, no token: {blanks:?}"
            );
        }
    }

    /// With a token, any `Host` is answered: the token is the
    /// protection (question 73).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn with_a_token_a_host_that_is_not_loopback_is_answered() {
        let server = start(Some("a-long-token-value")).await;
        let mut client = server.client();
        let head = client
            .request(
                "GET",
                "/v1/runs",
                Some("a-long-token-value"),
                None,
                Some("evil.example"),
            )
            .expect("the head is read");
        assert_eq!(head.status(), 200);
    }

    /// A 401 is written before the request's body is read: the server
    /// stops reading and ends the connection after the answer, and
    /// the head says so, so a client sends its next request on a
    /// connection of its own (fix round three).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_401_says_connection_close_and_ends_the_connection() {
        let server = start(Some("a-long-token-value")).await;
        let mut client = server.client();
        let head = client
            .request("POST", "/v1/runs", None, Some(r#"{"prompt":"x"}"#), None)
            .expect("the head is read");
        assert_eq!(head.status(), 401, "no token, no run");
        assert_eq!(
            head.header("connection"),
            Some("close"),
            "the head says the connection ends"
        );
        let _ = client.body_bytes().expect("the refusal's body is read");
        assert!(
            client.server_ended(),
            "the connection ended after the answer"
        );
    }

    /// A 403, the same shape: written before the body is read, and
    /// the connection ends after it (fix round three).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_403_says_connection_close_and_ends_the_connection() {
        let server = start(None).await;
        let mut client = server.client();
        let head = client
            .request(
                "POST",
                "/v1/runs",
                None,
                Some(r#"{"prompt":"x"}"#),
                Some("evil.example"),
            )
            .expect("the head is read");
        assert_eq!(head.status(), 403, "a host that is not loopback, no token");
        assert_eq!(
            head.header("connection"),
            Some("close"),
            "the head says the connection ends"
        );
        let _ = client.body_bytes().expect("the refusal's body is read");
        assert!(
            client.server_ended(),
            "the connection ended after the answer"
        );
    }

    /// A run whose ask is refused, whatever marks its entry carries:
    /// the entry of these tests, with a listener there and no cancel.
    fn a_run_entry(run: &str, state: &Arc<Inner>, questions: mpsc::Receiver<WaitingQuestion>) {
        state.runs.lock().expect("the runs lock holds").insert(
            run.to_owned(),
            ActiveRun {
                cancel: Cancel::new(),
                questions,
                listener_gone: false,
                cancelled: false,
            },
        );
    }

    /// The state of one ask test: an empty registry, built beside the
    /// test binary.
    fn a_state() -> Arc<Inner> {
        let home = TestDir::new();
        Arc::new(Inner {
            store: SessionStore::open(home.path()).expect("the store opens"),
            builder: Box::new(NoBuilder),
            token: None,
            quiet_interval: QUIET,
            runs: std::sync::Mutex::new(std::collections::HashMap::new()),
            runs_open: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            cancel_all: crate::ServeControl::new().subscribe_cancel_all(),
        })
    }

    /// After a cancel, a question that comes late is refused by the
    /// ask: the mark `cancel_run` set under the lock answers it, and
    /// the question never sits in the mailbox for an answer nobody
    /// will give (the readers' round, question 74's other half).
    #[tokio::test]
    async fn a_cancelled_run_asks_no_more() {
        let state = a_state();
        let run = "a".repeat(32);
        let (questions, question_receiver) = mpsc::channel(1);
        a_run_entry(&run, &state, question_receiver);
        let ask = ServerAsk::new(Arc::clone(&state), run.clone(), questions);

        assert!(state.cancel_run(&run).await, "the run is there");
        // A bound on the ask: on a run without the mark it never
        // returns, and a wrong design fails instead of hanging.
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            ask.ask(&AskQuestion {
                request: omatik_core::adapter::CallRequest {
                    call: "call_1".to_owned(),
                    tool: "shell".to_owned(),
                    arguments: Default::default(),
                },
                rule: Rule::Default,
            }),
        )
        .await
        .expect("the ask answers inside the bound");
        assert!(
            outcome.is_err(),
            "a cancelled run asks no more: {outcome:?}"
        );
    }

    /// A question already in the mailbox when the cancel comes is
    /// denied at the first look: the answer `Deny` goes back through
    /// the channel the question carried.
    #[tokio::test]
    async fn a_question_already_in_the_mailbox_is_denied_by_the_cancel() {
        let state = a_state();
        let run = "b".repeat(32);
        let (questions, question_receiver) = mpsc::channel(1);
        a_run_entry(&run, &state, question_receiver);
        // A question in the mailbox, with a way to see its answer.
        let (answer, mut answer_receiver) = mpsc::channel(1);
        questions
            .send(crate::WaitingQuestion { answer })
            .await
            .expect("the mailbox is empty");

        assert!(state.cancel_run(&run).await);
        let answered = answer_receiver.recv().await;
        assert_eq!(
            answered,
            Some(omatik_core::event::Answer::Deny),
            "the question in the mailbox is denied"
        );
    }

    /// `/answer` waits a bounded time for a question still on its
    /// way: one lands during the wait, and the taker holds it. With
    /// the bound gone — `QUESTION_WAIT` at zero — the question that
    /// arrives during the wait is missed, and this test fails (the
    /// tests reader, item 9, first half).
    #[tokio::test]
    async fn the_answer_waits_for_a_question_still_on_its_way() {
        let state = a_state();
        let run = "c".repeat(32);
        let (questions, question_receiver) = mpsc::channel(1);
        a_run_entry(&run, &state, question_receiver);
        // The question lands a moment after the taker starts: the
        // core hands it over just after `permission.asked` goes out,
        // and a client's `/answer` can be there before it.
        let taker = state.take_question(&run);
        let putter = async move {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            let (answer, _answer_receiver) = mpsc::channel(1);
            let _ = questions.send(WaitingQuestion { answer }).await;
        };
        let (_put, taken) = tokio::join!(putter, taker);
        assert!(taken.is_some(), "the question on its way is taken");
    }
}
