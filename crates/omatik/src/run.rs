//! The `run` command: the prompt in, the run on tokio, the exit code
//! out. The Ctrl-C handling lives here too, for `chat` to reuse.
//!
//! `main` reads the machine's current directory and environment at the
//! edge and hands them in; everything here takes values and returns
//! values or errors.

use std::path::Path;
use std::process::ExitCode;
use std::time::SystemTime;

use omatik_core::adapter::{Cancel, Clock};
use omatik_core::event::RunStatus;
use omatik_core::run::{RunId, RunInput, RunOutput};

use crate::assemble::{Agent, assemble};
use crate::output::Mode;
use crate::settings::{self, Flags, SettingsError, read_policy_file};

/// What the command line carried for one run.
#[derive(Debug, Clone)]
pub struct RunRequest {
    /// The prompt: the argument, `-` for standard input, or standard
    /// input when there is no argument.
    pub prompt: Option<String>,
    /// The output mode, with the terminal flags `main` found at the
    /// edge.
    pub mode: Mode,
    /// What the command line carried for the settings.
    pub flags: Flags,
    /// The run to resume, when there is one.
    pub resume: Option<String>,
    /// Whether the latest run in the directory is continued.
    pub continue_latest: bool,
}

/// What went wrong before or while the run. Each one is a usage error:
/// the exit code is 2 and the message is one line on standard error.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RunError {
    /// No prompt was given: not as an argument, and nothing on standard
    /// input.
    #[error("no prompt was given: give it as an argument, or pipe it on standard input")]
    NoPrompt,
    /// The prompt on standard input could not be read.
    #[error("the prompt on standard input could not be read: {0}")]
    Prompt(#[source] std::io::Error),
    /// The settings could not be resolved, or `omatik.toml` could not
    /// be read.
    #[error(transparent)]
    Settings(#[from] SettingsError),
    /// The run's working directory is not a directory: the run stops
    /// before anything runs.
    #[error("not a directory: {}", path.display())]
    NotADirectory {
        /// The path that is not a directory.
        path: std::path::PathBuf,
    },
    /// The agent could not be put together.
    #[error(transparent)]
    Assemble(#[from] crate::assemble::AssembleError),
    /// The runtime that runs the run could not start.
    #[error("the runtime could not start: {0}")]
    Runtime(#[source] std::io::Error),
}

/// Runs one run: the prompt, the agent, the run on tokio, and the exit
/// code for how it ended.
///
/// # Errors
/// A usage error, [`RunError`], before the run starts: no prompt,
/// settings that do not resolve, a working directory that is not a
/// directory, or an agent that cannot be put together. A run that ends
/// stopped, at its limit or failed is not an error here: its exit code
/// says what happened.
pub fn run(
    request: RunRequest,
    current_directory: &Path,
    environment: Vec<(String, String)>,
) -> Result<ExitCode, RunError> {
    // The prompt: the argument, `-` for standard input, or standard
    // input when there is no argument.
    let prompt = match request.prompt.as_deref() {
        Some("-") | None => std::io::read_to_string(std::io::stdin()).map_err(RunError::Prompt)?,
        Some(text) => text.to_owned(),
    };
    if prompt.trim().is_empty() {
        return Err(RunError::NoPrompt);
    }

    // The settings, and the policy file read once for them.
    let (working_directory, policy_path) = settings::paths(&request.flags, current_directory);
    let file_text = read_policy_file(&policy_path)?;
    let file_settings = file_text
        .as_ref()
        .map(|file| file.settings.clone())
        .unwrap_or_default();
    let lookup = |name: &str| {
        environment
            .iter()
            .find(|(variable, _)| variable == name)
            .map(|(_, value)| value.clone())
    };
    let resolved = settings::resolve(&request.flags, &file_settings, current_directory, lookup)?;

    // A working directory that is not one stops the run before anything
    // runs.
    if !resolved.working_directory.is_dir() {
        return Err(RunError::NotADirectory {
            path: resolved.working_directory,
        });
    }

    let agent = assemble(&resolved, file_text.as_ref(), request.mode, environment)?;
    run_agent(agent, &prompt, &working_directory)
}

/// Runs a ready agent on a runtime of several worker threads, with all
/// of its drivers, and maps how the run ended to the exit code. The
/// tools' futures need a runtime, and the shell tool's wait after a
/// command needs more than one thread (question 45, on the owner's
/// standing word).
fn run_agent(agent: Agent, prompt: &str, working_directory: &Path) -> Result<ExitCode, RunError> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(RunError::Runtime)?;
    let output = runtime.block_on(omatik_core::run::run(RunInput {
        adapters: agent.adapters,
        conversation: Vec::new(),
        resumed: None,
        prompt: prompt.to_owned(),
        run: RunId::random(),
        cwd: working_directory.display().to_string(),
        model: agent.model,
        turn_limit: agent.turn_limit,
        secrets: agent.secrets,
        clock: Box::new(WallClock),
        cancel: Cancel::new(),
    }));
    Ok(ExitCode::from(exit_code(&output)))
}

/// The exit code for how a run ended: 0 done and nothing denied, 1
/// failed, 3 done but a call was denied, 4 at the turn limit, 130
/// stopped (P9).
fn exit_code(output: &RunOutput) -> u8 {
    match output.status {
        RunStatus::Completed if output.totals.denied == 0 => 0,
        RunStatus::Completed => 3,
        RunStatus::Failed => 1,
        RunStatus::Limit => 4,
        RunStatus::Stopped => 130,
    }
}

/// The wall clock of the machine, for the events' moments.
struct WallClock;

impl Clock for WallClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(u64::MAX, |since| {
                u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{RunOutput, WallClock, exit_code};
    use omatik_core::adapter::Clock as _;
    use omatik_core::event::RunStatus;
    use omatik_core::run::Totals;

    /// A run output with a status and nothing denied.
    fn an_output(status: RunStatus, denied: u64) -> RunOutput {
        RunOutput {
            status,
            totals: Totals {
                denied,
                ..Default::default()
            },
            conversation: Vec::new(),
            failure: None,
        }
    }

    /// Each status maps to its exit code, and a completion with a
    /// denied call maps to 3 (P9).
    #[test]
    fn each_status_maps_to_its_exit_code() {
        assert_eq!(exit_code(&an_output(RunStatus::Completed, 0)), 0);
        assert_eq!(exit_code(&an_output(RunStatus::Completed, 1)), 3);
        assert_eq!(exit_code(&an_output(RunStatus::Completed, 7)), 3);
        assert_eq!(exit_code(&an_output(RunStatus::Failed, 0)), 1);
        assert_eq!(exit_code(&an_output(RunStatus::Limit, 0)), 4);
        assert_eq!(exit_code(&an_output(RunStatus::Stopped, 0)), 130);
    }

    /// The wall clock reads milliseconds since the epoch: a moment
    /// after 2001-09-09, when the count passed a billion seconds.
    #[test]
    fn the_wall_clock_reads_milliseconds_since_the_epoch() {
        assert!(WallClock.now_ms() > 1_000_000_000_000);
    }
}
