//! The `serve` command: the flags, the store at the home directory,
//! and the builder that hands `omatik-serve` the agent of each run.
//!
//! The server is `omatik-serve`'s; this module is the binary's side
//! of the builder door. `assemble` puts the agent together for the
//! run's working directory — the rules and the hooks from the
//! `omatik.toml` the settings read there, the model, the base URL and
//! the key from the environment and that same file, for each run on
//! its own. It wants a sink, and the stream's sink is the server's:
//! the builder hands it one that keeps nothing, and the server adds
//! the stream's sink to what it built.
//!
//! The runtime is made in `main.rs`, as the chat arm makes one; the
//! interrupt watcher of `run.rs` watches it with this command's
//! target: the first Ctrl-C cancels every run in progress, and when
//! the last has ended — within the bound [`SERVE_STOP_BOUND`] names —
//! serving ends and the command exits 130; a second Ctrl-C ends the
//! process at once.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use omatik_core::adapter::{AdapterError, BoxFut, EventSink};
use omatik_core::event::Event;
use omatik_core::run::RunId;

use omatik_serve::ServeControl;

use crate::assemble::{Agent, assemble};
use crate::run::{InterruptTarget, WallClock};
use crate::settings::{self, Flags};

/// How long the command waits, after the first Ctrl-C, for the last
/// run to end before it stops serving anyway: longer than any run's
/// step reasonably takes to unwind after its cancel (the model
/// request a cancel cut answers within its own limits), short enough
/// that a command is not left open long after its user let go. A run
/// that outlives it is dropped with the runtime, its events stored up
/// to the step it was at.
const SERVE_STOP_BOUND: Duration = Duration::from_secs(30);

/// The sink the builder hands `assemble`: `serve` adds the stream's
/// sink to what it built, and this one keeps nothing — what a run
/// said goes to its stream and its session file, not to the server's
/// standard output (the command prints nothing about a run after its
/// listening line).
struct KeepNothingSink;

impl EventSink for KeepNothingSink {
    fn sink(&self, _event: &Event) -> BoxFut<'static, Result<(), AdapterError>> {
        Box::pin(std::future::ready(Ok(())))
    }
}

/// The builder of an agent for one run: the settings are resolved for
/// the run's working directory — the model, the base URL and the key
/// from the environment and the `omatik.toml` there, for each run on
/// its own — and `assemble` puts the agent together from them. The
/// environment is the one `main` read at its edge, held here.
pub(crate) struct ServeBuilder {
    environment: Vec<(String, String)>,
    /// The server's own token, when one was given: it is masked in
    /// everything a run writes, though no setting named it (fix round
    /// three). It was taken out of the environment before this
    /// builder was made, so no tool or hook sees it.
    token: Option<String>,
}

impl omatik_serve::AgentBuilder for ServeBuilder {
    fn build(
        &self,
        run: &RunId,
        cwd: &Path,
    ) -> BoxFut<'static, Result<omatik_serve::BuiltAgent, String>> {
        let run = run.clone();
        let environment = self.environment.clone();
        let token = self.token.clone();
        let cwd = cwd.to_path_buf();
        Box::pin(async move {
            let agent = put_together(run, cwd, environment, token.as_deref()).map_err(|error| {
                // The error's own text, and not the chain: each error
                // says the whole reason itself.
                error.to_string()
            })?;
            Ok(omatik_serve::BuiltAgent {
                adapters: agent.adapters,
                model: agent.model,
                turn_limit: agent.turn_limit,
                secrets: agent.secrets,
                clock: Box::new(WallClock),
            })
        })
    }
}

/// The errors a run can refuse with, before anything starts. Each
/// one's own text says the whole reason, with nothing left to the
/// chain.
#[derive(Debug, thiserror::Error)]
enum BuildError {
    /// The settings could not be resolved, or `omatik.toml` could not
    /// be read.
    #[error(transparent)]
    Settings(#[from] crate::settings::SettingsError),
    /// The agent could not be put together.
    #[error(transparent)]
    Assemble(#[from] crate::assemble::AssembleError),
}

/// Puts the agent of one run together, the way `run()` puts its own:
/// the settings for the run's working directory, the policy file
/// there read once, and `assemble`.
fn put_together(
    run: RunId,
    cwd: PathBuf,
    environment: Vec<(String, String)>,
    token: Option<&str>,
) -> Result<Agent, BuildError> {
    let flags = Flags {
        // The run's working directory is the body's: `paths` makes it
        // the working directory, and the policy file is the
        // `omatik.toml` there.
        cwd: Some(cwd.clone()),
        // The body may name the limit of turns; without it, the file's
        // number or the default stands (a flag beats the file).
        max_turns: None,
        ..Flags::default()
    };
    let (working_directory, policy_path) = settings::paths(&flags, &cwd);
    let policy_file = settings::read_policy_file(&policy_path)?;
    let file_settings = policy_file
        .as_ref()
        .map(|file| file.settings.clone())
        .unwrap_or_default();
    let lookup = |name: &str| {
        environment
            .iter()
            .find(|(variable, _)| variable == name)
            .map(|(_, value)| value.clone())
    };
    let settings = settings::resolve(&flags, &file_settings, &working_directory, lookup)?;
    // The run's id goes into `assemble`: the hooks' input names the
    // run by it. The sink is one that keeps nothing — the stream's
    // sink is the server's, added to what `assemble` built. The
    // token, when there is one, goes with it as a value to mask: it
    // is in nothing a run writes (fix round three).
    let sink = Box::new(KeepNothingSink);
    let extra_secrets: Vec<String> = token
        .map(|token| vec![token.to_owned()])
        .unwrap_or_default();
    let agent = assemble(
        &settings,
        policy_file.as_ref(),
        sink,
        environment,
        &run,
        &extra_secrets,
    )?;
    Ok(agent)
}

/// What the first Ctrl-C drives: the piece that watches the signal is
/// `run.rs`'s one, and this command's target cancels every run in
/// progress, then — the last having ended within the bound, or the
/// bound having passed — ends serving.
struct ServeTarget {
    control: ServeControl,
}

impl InterruptTarget for ServeTarget {
    fn interrupt(&self) {
        self.control.cancel_all_runs();
        let control = self.control.clone();
        tokio::spawn(async move {
            // Whether every run ended or the bound passed, serving
            // stops; a run that outlived the bound is dropped with the
            // runtime, its events stored up to the step it was at.
            let _ended = control.wait_until_runs_have_ended(SERVE_STOP_BOUND).await;
            control.stop_serving();
        });
    }
}

/// The `serve` command: the token (the flag beats the environment
/// value; an empty one is refused, question 75), the store at the home
/// directory, the guard's answer before the bind, the listening line,
/// the runtime's watcher with this command's target, and the server
/// until it ends — 130, the exit code of an interrupted run.
///
/// # Errors
/// A usage error or a refusal: the reason is on standard error, and
/// the exit code is 2.
pub fn command(
    address: String,
    token: Option<String>,
    runtime: tokio::runtime::Runtime,
    environment: Vec<(String, String)>,
) -> anyhow::Result<ExitCode> {
    let lookup = |name: &str| {
        environment
            .iter()
            .find(|(variable, _)| variable == name)
            .map(|(_, value)| value.clone())
    };
    // The flag beats the environment value, as everywhere else: the
    // token is the flag's when it is given, else OMATIK_SERVE_TOKEN.
    // An empty token, or one of blanks only, is no token (question 75)
    // from either place — refused here, before the server is built.
    let token = match token.or_else(|| lookup("OMATIK_SERVE_TOKEN")) {
        Some(token) if token.trim().is_empty() => {
            anyhow::bail!(
                "the token is empty or blanks only, which is no token: \
                 give --token a long random text, or set OMATIK_SERVE_TOKEN"
            );
        }
        other => other,
    };
    let address: std::net::SocketAddr = address
        .parse()
        .map_err(|error| anyhow::anyhow!("not an address: {address}: {error}"))?;
    // The token, when there is one, is not in the environment of any
    // run: the tools and the hooks get the environment without
    // OMATIK_SERVE_TOKEN, whichever way the token was given (fix
    // round three).
    let run_environment: Vec<(String, String)> = environment
        .iter()
        .filter(|(variable, _)| *variable != "OMATIK_SERVE_TOKEN")
        .cloned()
        .collect();
    // The guard decides before the bind: a refusal to start says why,
    // and nothing listens.
    omatik_serve::guard::guard(address, token.clone())
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let home =
        omatik_store::paths::default_dir(&lookup).map_err(|error| anyhow::anyhow!("{error}"))?;
    let store =
        omatik_store::SessionStore::open(&home).map_err(|error| anyhow::anyhow!("{error}"))?;
    let control = omatik_serve::ServeControl::new();
    crate::run::watch_interrupt(
        &runtime,
        std::sync::Arc::new(ServeTarget {
            control: control.clone(),
        }),
    );
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind(address))
        .map_err(|error| anyhow::anyhow!("the address {address} could not be bound: {error}"))?;
    // The one line about the server itself: the address as it was
    // bound, the port the system picked when it was 0. After this
    // line, nothing about a run is printed — a client reads the
    // stream.
    let bound = listener.local_addr()?;
    // The one line about the server itself: the address as it was
    // bound, the port the system picked when it was 0. After this
    // line, nothing about a run is printed — a client reads the
    // stream.
    eprintln!("omatik serve listening on {bound}");
    runtime.block_on(omatik_serve::serve(
        listener,
        omatik_serve::ServeParts {
            store,
            builder: Box::new(ServeBuilder {
                environment: run_environment,
                token: token.clone(),
            }),
            token,
            quiet_interval: Duration::from_secs(15),
            control,
        },
    ))?;
    // Serving is over: the runtime shuts down in the background, so
    // the command does not wait for the blocking call an adapter
    // parked when a cancel won - a request the model never finished
    // answering. The socket it holds closes when the process ends.
    runtime.shutdown_background();
    // Serving ended after the host stopped it: every run was
    // cancelled by the first Ctrl-C, and the command exits with the
    // code of an interrupted run.
    Ok(ExitCode::from(130))
}
