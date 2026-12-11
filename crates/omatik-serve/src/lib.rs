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

#[cfg(feature = "testing")]
pub mod tcp;

#[cfg(test)]
mod testdir;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Json, Response};
use omatik_core::adapter::{BoxFut, Clock};
use omatik_core::event::RunStatus;
use omatik_core::run::Adapters;
use omatik_core::secrets::Secrets;
use omatik_store::SessionStore;
use omatik_store::prelude::{RunSummary, SummaryStatus};

pub mod prelude {
    //! The items a user of `omatik-serve` almost always names.

    pub use crate::guard::{self, Guard};
    pub use crate::{AgentBuilder, BuiltAgent, ServeError, ServeParts, serve};
}

/// The most bytes a request body may hold (SPEC-serve.md, "Requests
/// are untrusted"): 1 MiB. A body over it is answered 413.
const BODY_LIMIT: usize = 1024 * 1024;

/// What the server reports about itself in `Server:`, and nothing else
/// about the machine.
const SERVER_HEADER: &str = concat!("omatik/", env!("CARGO_PKG_VERSION"));

/// What the server is handed, once, when it is built: the store every
/// run and both reading routes share, the builder of an agent, the
/// token, and the interval of the quiet line.
pub struct ServeParts {
    /// The store of runs. It is `Clone` (a root path), so this one
    /// store serves every run and both reading routes, and a stored
    /// run is what a stream has carried.
    pub store: SessionStore,
    /// Puts the agent of a run together around the run's working
    /// directory.
    pub builder: Box<dyn AgentBuilder>,
    /// The token a request must carry, when the address is not
    /// loopback. On loopback none is asked for, whatever is here.
    pub token: Option<String>,
    /// How long a stream may stay quiet before the comment line goes
    /// out, so a proxy does not close it. The binary hands 15 seconds;
    /// a test hands less.
    pub quiet_interval: Duration,
}

/// Puts the agent of one run together, around the run's working
/// directory. The binary hands its own builder in, built on its
/// `assemble()`; a test hands in one built on the fake model server.
/// The builder is asked before a run's first byte goes out: an answer
/// that refuses becomes a 400 with its message, and no stream.
pub trait AgentBuilder: Send + Sync {
    /// Builds the agent for a working directory. The `Err` text is the
    /// message the 400 carries: what went wrong before the run could
    /// start (no model set, a broken `omatik.toml`).
    fn build(&self, cwd: &std::path::Path) -> BoxFut<'static, Result<BuiltAgent, String>>;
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

/// Builds the server on a listener the caller already has and serves
/// until the listener is done. The guard decides first, on the address
/// the listener is on: a listener that is not loopback and was given
/// no token is refused, and nothing is served.
///
/// # Errors
/// [`ServeError::Refusal`] before anything is served, and
/// [`ServeError::Io`] when the address cannot be read or serving
/// stops.
pub async fn serve(listener: tokio::net::TcpListener, parts: ServeParts) -> Result<(), ServeError> {
    // The guard decides before anything is served: an address that is
    // not loopback and was given no token is a refusal.
    guard::guard(listener.local_addr()?, parts.token.clone())?;
    let state = Arc::new(Inner {
        store: parts.store,
        builder: parts.builder,
        token: parts.token,
        quiet_interval: parts.quiet_interval,
    });
    axum::serve(listener, router(state)).await?;
    Ok(())
}

/// What every handler and middleware sees: the parts the server was
/// built from. A run in progress joins here with its own question, its
/// own cancel handle and its own stream, and stands alone.
struct Inner {
    store: SessionStore,
    /// Read by the route that starts a run, from sv-2 on.
    #[expect(
        dead_code,
        reason = "the route that starts a run reads it from sv-2 on"
    )]
    builder: Box<dyn AgentBuilder>,
    /// The token every request answers to, when one was handed in. The
    /// guard refuses a non-loopback start without one; a token handed
    /// in on loopback is checked all the same, because the one who
    /// handed it in asked for it, and it is what a test can reach.
    token: Option<String>,
    /// Read by the stream of a run, from sv-2 on.
    #[expect(dead_code, reason = "the stream of a run reads it from sv-2 on")]
    quiet_interval: Duration,
}

/// The routes, with their layers: the body limit, the `Server:` header
/// on every answer, and the token check in front of every handler.
fn router(state: Arc<Inner>) -> Router {
    Router::new()
        .route("/v1/runs", axum::routing::get(list_runs))
        .layer(middleware::from_fn_with_state(state.clone(), check_token))
        .layer(middleware::from_fn_with_state(state.clone(), check_host))
        .layer(middleware::from_fn(server_header))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(state)
}

/// The one answer every handler makes of something that went wrong: a
/// JSON message and the status it named.
pub(crate) fn error_json(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(serde_json::json!({ "error": message.into() }))).into_response()
}

/// The token check: when a token was handed in, every request needs
/// `Authorization: Bearer <token>`, compared in constant time. With
/// none handed in, nothing is checked: a loopback server needs no
/// token, and a non-loopback one was refused at the start.
async fn check_token(State(state): State<Arc<Inner>>, request: Request, next: Next) -> Response {
    if let Some(expected) = &state.token {
        let presented = request
            .headers()
            .get("authorization")
            .and_then(|value| value.to_str().ok());
        if !guard::authorizes(expected, presented) {
            return error_json(
                StatusCode::UNAUTHORIZED,
                "a token is required: Authorization: Bearer <token>",
            );
        }
    }
    next.run(request).await
}

/// The `Host` check: without a token, only a loopback name is
/// answered, so a page cannot drive the server through a name whose
/// owner makes it land on 127.0.0.1 (question 73). With a token, any
/// `Host` is answered: the token is the protection. A missing `Host`
/// counts as a name that is not loopback.
async fn check_host(State(state): State<Arc<Inner>>, request: Request, next: Next) -> Response {
    if state.token.is_none() {
        let host = request
            .headers()
            .get("host")
            .and_then(|value| value.to_str().ok());
        if !guard::host_is_loopback(host) {
            return error_json(
                StatusCode::FORBIDDEN,
                "a Host that is not loopback needs a token: Authorization: Bearer <token>",
            );
        }
    }
    next.run(request).await
}

/// The `Server:` header on every answer: the omatik version, and
/// nothing else about the machine.
async fn server_header(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::SERVER, HeaderValue::from_static(SERVER_HEADER));
    response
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
    use std::net::SocketAddr;
    use std::time::Duration;

    use omatik_core::adapter::BoxFut;
    use omatik_store::SessionStore;

    use crate::tcp::Client;
    use crate::testdir::TestDir;
    use crate::{AgentBuilder, BuiltAgent, ServeParts, serve};

    /// The quiet interval a test hands in: short, so a stream test
    /// never waits near its own bound.
    const QUIET: Duration = Duration::from_millis(50);

    /// A builder that refuses: no test of this module starts a run.
    struct NoBuilder;

    impl AgentBuilder for NoBuilder {
        fn build(&self, _cwd: &std::path::Path) -> BoxFut<'static, Result<BuiltAgent, String>> {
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
        let mut client = server.client();

        let head = client
            .request("GET", "/v1/runs", None, None, None)
            .expect("the head is read");
        assert_eq!(head.status(), 401, "no token, no answer");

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
}
