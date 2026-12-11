//! The `run` command: the prompt in, the run on tokio, the exit code
//! out. The Ctrl-C handling lives here too, for `chat` to reuse.
//!
//! `main` reads the machine's current directory and environment at the
//! edge and hands them in; everything here takes values and returns
//! values or errors.

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::SystemTime;

use omatik_core::adapter::{Cancel, Clock};
use omatik_core::conversation::{Message, from_events};
use omatik_core::event::{Kind, RunStatus};
use omatik_core::run::{RunId, RunInput, RunOutput};
use omatik_store::{SessionStore, StoreError};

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
    /// Whether standard error is a terminal, which `main` finds out
    /// once, at the edge: the lines it writes there get the same care
    /// as the lines of text mode.
    pub err_is_terminal: bool,
    /// What the command line carried for the settings.
    pub flags: Flags,
    /// The run to resume, when there is one.
    pub resume: Option<String>,
    /// Whether the latest run in the directory is continued.
    pub continue_latest: bool,
}

/// What went wrong before or while the run. Each one is a usage error:
/// the exit code is 2 and the reason is on standard error, in one
/// line - except for an `omatik.toml` that does not parse, where the
/// parser's own message is a few lines. Each one's own text says the
/// whole reason, with nothing left to the chain.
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
    /// The run to resume cannot be read: it is not a run id, it is not
    /// in the store, or no run started in the directory.
    #[error("this run cannot be resumed: {0}")]
    Resume(String),
    /// The store could not open for the run to resume.
    #[error(transparent)]
    Store(#[from] StoreError),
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

    // The run to resume, before anything runs: a run that cannot be
    // found is a usage error. `--resume` names the run; `--continue`
    // takes the latest one started in the working directory, and with
    // both, the named one wins.
    let resumed = if let Some(id) = &request.resume {
        let store = SessionStore::open(&resolved.home)?;
        Some(resume_from(&store, id)?)
    } else if request.continue_latest {
        let store = SessionStore::open(&resolved.home)?;
        let summary = store
            .latest(&resolved.working_directory.display().to_string())?
            .ok_or_else(|| RunError::Resume("no run started in this directory".to_owned()))?;
        Some(resume_from(&store, &summary.id)?)
    } else {
        None
    };

    // The run's id is made once, before the agent is put together, and
    // handed to both the hooks' JSON and the run itself, so a hook sees
    // the id the run's events carry. The cancel flag is made before
    // the agent too, and is the one flag of the whole run: the servers
    // the agent holds get it, so a cancel while a server is still
    // starting ends their wait at once (question 78 of the mcp spec).
    let run_id = RunId::random();
    let cancel = Cancel::new();
    let agent = {
        // Each warning of the policy file is one line on standard
        // error, before the run's first event; every usage error above
        // printed its own reason alone. A standard error that cannot
        // take the line is no reason to stop: the warnings are
        // advisory, and the run goes on.
        let warnings = file_text
            .as_ref()
            .map(|file| file.warnings.as_slice())
            .unwrap_or(&[]);
        let _ = write_warnings(&mut std::io::stderr(), warnings, request.err_is_terminal);
        // The sink is this command's to give: what text or JSON mode
        // has always handed, on the standard streams. The cost on a
        // text mode's last line is shown when both prices are set in
        // the policy file, which is read here already.
        let sink: Box<dyn omatik_core::adapter::EventSink> = match request.mode {
            Mode::Text { out_is_terminal } => Box::new(crate::output::TextSink::new(
                std::io::stdout(),
                std::io::stderr(),
                out_is_terminal,
                request.err_is_terminal,
                settings::prices(&file_settings),
            )),
            Mode::Json => Box::new(crate::output::JsonSink::new(std::io::stdout())),
        };
        assemble(
            &resolved,
            file_text.as_ref(),
            sink,
            environment,
            &run_id,
            &[],
            cancel.clone(),
        )?
    };
    let (conversation, resumed) = resumed
        .map(|(id, conversation)| (conversation, Some(id)))
        .unwrap_or_else(|| (Vec::new(), None));
    run_agent(
        agent,
        &prompt,
        &working_directory,
        conversation,
        resumed,
        run_id,
        cancel,
    )
}

/// Writes each warning of the policy file as one line on `err`,
/// starting with `omatik: `, each with its line break. The chat
/// session writes its own file's warnings with it, once, before the
/// banner.
///
/// # Errors
/// When the writer cannot take a line.
pub(crate) fn write_warnings<W: std::io::Write>(
    err: &mut W,
    warnings: &[String],
    err_is_terminal: bool,
) -> std::io::Result<()> {
    for warning in warnings {
        // To a terminal the whole line is escaped, which is the care
        // every line omatik writes there takes: a warning may quote a
        // file one day, and a control of direction in it must not read
        // as something else. A line break and a tab pass, so a message
        // of a few lines stays a few lines.
        let line = format!("omatik: {warning}");
        writeln!(err, "{}", crate::output::for_stream(&line, err_is_terminal))?;
    }
    Ok(())
}

/// The run to start from: its id, and the conversation the line of
/// runs it continues ended with. A resumed run names the run it began
/// from in its `run.started`, that one names its own, and so on; the
/// line is walked back run by run, oldest first. A run further back
/// that the store no longer has ends the walk there, and so does a run
/// met twice; nothing is said. The run the new one names in its own
/// `resumed` is the one the flag named. The chat session walks the
/// same line, so this one function is the only copy of the walk.
///
/// # Errors
/// `RunError::Resume` when the run is not a run id, when the run the
/// flag named cannot be read from the store, or when a run of the line
/// is there and still cannot be read back into a conversation: a run
/// of the line that is gone is a normal thing, and the walk ends there
/// without a word, but a run that is there and still cannot be read
/// back is a damaged store, and it is heard.
pub(crate) fn resume_from(
    store: &SessionStore,
    id: &str,
) -> Result<(RunId, Vec<Message>), RunError> {
    // The run id is checked before the store reads: what keeps the run
    // safe is plain in the order, and no text outside `sessions/` is
    // opened for a text that was never a run id.
    let id =
        RunId::from_text(id).ok_or_else(|| RunError::Resume("it is not a run id".to_owned()))?;
    // Each run's events are read through `from_events` on their own, so
    // the message it gives a call with no result sits where that run
    // ended, right after the call, and not after the later runs.
    let mut pieces: Vec<Vec<Message>> = Vec::new();
    let mut seen: std::collections::HashSet<RunId> = std::collections::HashSet::new();
    let mut current = Some(id.clone());
    let mut named = true;
    while let Some(one) = current {
        if !seen.insert(one.clone()) {
            // A run met twice is a line someone edited into a loop: the
            // walk stops before that run is read again.
            break;
        }
        let events = match store.read(one.as_str()) {
            Ok(events) => events,
            Err(error) => {
                // The run the flag named must be readable: a run that
                // cannot be found is a usage error.
                if named {
                    return Err(RunError::Resume(error.to_string()));
                }
                break;
            }
        };
        let resumed = events.iter().find_map(|event| match event.kind() {
            Kind::RunStarted(started) => started.resumed.clone(),
            _ => None,
        });
        let conversation =
            from_events(&events).map_err(|error| RunError::Resume(error.to_string()))?;
        pieces.push(conversation);
        // Only a text that is a run id is followed; anything else ends
        // the line.
        current = resumed.as_deref().and_then(RunId::from_text);
        named = false;
    }
    let mut conversation = Vec::new();
    for piece in pieces.into_iter().rev() {
        conversation.extend(piece);
    }
    Ok((id, conversation))
}

/// Runs a ready agent on a runtime of several worker threads, with all
/// of its drivers, and maps how the run ended to the exit code. The
/// tools' futures need a runtime, and the shell tool's wait after a
/// command needs more than one thread (question 45, on the owner's
/// standing word). A run that continues one starts from the
/// conversation read back, and its first event names the older run.
fn run_agent(
    agent: Agent,
    prompt: &str,
    working_directory: &Path,
    conversation: Vec<Message>,
    resumed: Option<RunId>,
    run: RunId,
    cancel: Cancel,
) -> Result<ExitCode, RunError> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(RunError::Runtime)?;
    // The interrupt: the first Ctrl-C sets the cancel flag, so the run
    // ends stopped at its next step; a second one ends the process at
    // once. The watcher lives on the run's runtime and goes with it,
    // and this command's run is the target it is handed. The flag is
    // the one the agent was put together with, so a cancel reaches the
    // servers before they start (question 78 of the mcp spec).
    watch_interrupt(&runtime, Arc::new(RunTarget(cancel.clone())));
    let output = runtime.block_on(omatik_core::run::run(RunInput {
        adapters: agent.adapters,
        conversation,
        resumed,
        prompt: prompt.to_owned(),
        run,
        cwd: working_directory.display().to_string(),
        model: agent.model,
        turn_limit: agent.turn_limit,
        secrets: agent.secrets,
        clock: Box::new(WallClock),
        cancel,
    }));
    // The run is over: every event is saved and every sink has taken
    // it. The runtime is shut down in the background, so the process
    // does not wait for the blocking call an adapter parked when the
    // cancel won - a request the model never finished answering. The
    // socket it holds closes when the process ends.
    runtime.shutdown_background();
    Ok(ExitCode::from(exit_code(&output)))
}

/// What the first Ctrl-C drives: the piece that watches the signal is
/// one, and the target is what changes (design B of the chunk). `run`
/// hands the watcher its own run, and the chat session hands itself.
pub(crate) trait InterruptTarget: Send + Sync + 'static {
    /// The first interrupt: stop what is going on — the run in
    /// progress, its open question included — or, with nothing going,
    /// end what is watching.
    fn interrupt(&self);
}

/// The run of `omatik run`, as the watcher's target: the first Ctrl-C
/// sets the run's cancel flag, so the run ends stopped at its next
/// step.
struct RunTarget(Cancel);

impl InterruptTarget for RunTarget {
    fn interrupt(&self) {
        self.0.cancel();
    }
}

/// Watches the interrupt signal on the runtime while its target has
/// work: the first Ctrl-C stops what is going on through the target,
/// and a second one ends the process at once. The watcher lives until
/// the runtime does. When the signal cannot be watched, the work goes
/// on without this one: nothing else is here to stop it.
pub(crate) fn watch_interrupt(
    runtime: &tokio::runtime::Runtime,
    target: std::sync::Arc<dyn InterruptTarget>,
) {
    runtime.spawn(async move {
        let Ok(mut interrupt) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
        else {
            return;
        };
        interrupt.recv().await;
        target.interrupt();
        // The second Ctrl-C ends the process at once, with the exit
        // code of an interrupted run. It has no test: every wait of
        // this build watches the flag — a model turn (the provider
        // selects against it), a hook and a shell call and a server's
        // call (each ends on the flag), and a server's start (the mcp
        // piece's ready watches it, question 78) — so the first
        // Ctrl-C ends the run within a poll slice, and the path
        // cannot be reached in a test. It is read at review and is on
        // the findings list.
        interrupt.recv().await;
        std::process::exit(130);
    });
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

/// The wall clock of the machine, for the events' moments. The chat
/// session stamps its runs with it too, one clock, one place.
pub(crate) struct WallClock;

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
    use super::{RunOutput, WallClock, exit_code, write_warnings};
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

    /// One warning of the policy file is one line on the writer,
    /// starting with `omatik: `, ending with a line break.
    #[test]
    fn a_warning_is_one_line_starting_with_omatik() {
        let mut buffer = Vec::new();
        write_warnings(
            &mut buffer,
            &[
                "mcp servers are a part this build does not have: the mcp table is ignored"
                    .to_owned(),
            ],
            false,
        )
        .expect("the line is written");
        assert_eq!(
            String::from_utf8(buffer).expect("the line is text"),
            "omatik: mcp servers are a part this build does not have: \
             the mcp table is ignored\n"
        );

        // Two warnings, two lines, in the order they were collected.
        let mut buffer = Vec::new();
        write_warnings(
            &mut buffer,
            &["the first".to_owned(), "the second".to_owned()],
            false,
        )
        .expect("the lines are written");
        assert_eq!(
            String::from_utf8(buffer).expect("the lines are text"),
            "omatik: the first\nomatik: the second\n"
        );
    }

    /// A warning that holds a control of direction or an escape: to a
    /// terminal both come out written as `\u` and four digits, and to a
    /// file the bytes are the ones that went in.
    #[test]
    fn a_warning_is_escaped_only_to_a_terminal() {
        let warning = "the mcp line: \u{202e}reversed \u{1b}[31m".to_owned();

        let mut buffer = Vec::new();
        write_warnings(&mut buffer, std::slice::from_ref(&warning), true)
            .expect("the line is written");
        assert_eq!(
            String::from_utf8(buffer).expect("the line is text"),
            "omatik: the mcp line: \\u202ereversed \\u001b[31m\n",
            "to a terminal the controls are written as \\u and four digits"
        );

        let mut buffer = Vec::new();
        write_warnings(&mut buffer, &[warning], false).expect("the line is written");
        assert_eq!(
            String::from_utf8(buffer).expect("the line is text"),
            "omatik: the mcp line: \u{202e}reversed \u{1b}[31m\n",
            "to a file the bytes are the ones that went in"
        );
    }
}
