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
use omatik_core::conversation::{Message, Part};
use omatik_core::event::{
    Event, Kind, MessageCompleted, Prompt, Role as PromptRole, RunStatus, ToolCall, ToolDenied,
    ToolResult,
};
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
        let _ = write_warnings(&mut std::io::stderr(), warnings);
        assemble(&resolved, file_text.as_ref(), request.mode, environment)?
    };
    let (conversation, resumed) = resumed
        .map(|(id, conversation)| (conversation, Some(id)))
        .unwrap_or_else(|| (Vec::new(), None));
    run_agent(agent, &prompt, &working_directory, conversation, resumed)
}

/// Writes each warning of the policy file as one line on `err`,
/// starting with `omatik: `, each with its line break.
///
/// # Errors
/// When the writer cannot take a line.
fn write_warnings<W: std::io::Write>(err: &mut W, warnings: &[String]) -> std::io::Result<()> {
    for warning in warnings {
        writeln!(err, "omatik: {warning}")?;
    }
    Ok(())
}

/// The run to start from: its id, and the conversation its events
/// hold.
///
/// # Errors
/// `RunError::Resume` when the run is not a run id, or cannot be read
/// from the store.
fn resume_from(store: &SessionStore, id: &str) -> Result<(RunId, Vec<Message>), RunError> {
    // The run id is checked before the store reads: what keeps the run
    // safe is plain in the order, and no text outside `sessions/` is
    // opened for a text that was never a run id.
    let id =
        RunId::from_text(id).ok_or_else(|| RunError::Resume("it is not a run id".to_owned()))?;
    let events = store
        .read(id.as_str())
        .map_err(|error| RunError::Resume(error.to_string()))?;
    Ok((id, conversation_of(&events)))
}

/// The conversation a stored run ended with, read back from its
/// events: the user's prompt, then each turn's assistant text and tool
/// calls, and what came of the calls. A denial carries the reason the
/// model was given in the run, as the call's result; a call that
/// neither ran to a result nor was denied carries a result that says
/// the run ended, so the history never holds a call without its
/// answer. The system text is not part of a stored conversation; the
/// events' text is as it was stored, masked.
fn conversation_of(events: &[Event]) -> Vec<Message> {
    let mut conversation = Vec::new();
    let mut assistant_parts: Vec<Part> = Vec::new();
    // The calls, in the order they were asked for, and the ones that
    // already carry an answer in the conversation.
    let mut calls: Vec<String> = Vec::new();
    let mut answered: std::collections::HashSet<String> = std::collections::HashSet::new();
    let assistant_is_whole = |conversation: &mut Vec<Message>, parts: &mut Vec<Part>| {
        if !parts.is_empty() {
            conversation.push(Message {
                role: omatik_core::conversation::Role::Assistant,
                parts: std::mem::take(parts),
            });
        }
    };
    for event in events {
        match event.kind() {
            Kind::Prompt(Prompt {
                role: PromptRole::User,
                text,
            }) => {
                conversation.push(Message {
                    role: omatik_core::conversation::Role::User,
                    parts: vec![Part::Text { text: text.clone() }],
                });
            }
            Kind::MessageCompleted(MessageCompleted { text }) => {
                if !text.is_empty() {
                    assistant_parts.push(Part::Text { text: text.clone() });
                }
            }
            Kind::ToolCall(ToolCall {
                call,
                tool,
                arguments,
            }) => {
                calls.push(call.clone());
                assistant_parts.push(Part::ToolCall {
                    call: call.clone(),
                    tool: tool.clone(),
                    arguments: arguments.clone(),
                });
            }
            Kind::ToolResult(ToolResult {
                call,
                output,
                error,
                ..
            }) => {
                // The turn's assistant message is whole before its
                // results arrive.
                assistant_is_whole(&mut conversation, &mut assistant_parts);
                answered.insert(call.clone());
                conversation.push(Message {
                    role: omatik_core::conversation::Role::Tool,
                    parts: vec![Part::ToolResult {
                        call: call.clone(),
                        output: output.clone(),
                        error: error.clone(),
                    }],
                });
            }
            Kind::ToolDenied(ToolDenied { call, reason, .. }) => {
                // A denied call has no `tool.result`: the run gave the
                // model the reason as the call's result, so the
                // conversation read back carries it the same way.
                assistant_is_whole(&mut conversation, &mut assistant_parts);
                answered.insert(call.clone());
                conversation.push(Message {
                    role: omatik_core::conversation::Role::Tool,
                    parts: vec![Part::ToolResult {
                        call: call.clone(),
                        output: reason.clone(),
                        error: None,
                    }],
                });
            }
            // The turn is whole: its usage is the last thing it emits.
            Kind::Usage(_) => {
                assistant_is_whole(&mut conversation, &mut assistant_parts);
            }
            _ => {}
        }
    }
    assistant_is_whole(&mut conversation, &mut assistant_parts);
    for call in &calls {
        if answered.contains(call) {
            continue;
        }
        answered.insert(call.clone());
        // A call the run stopped or failed on has no result in the
        // events, and a real endpoint can refuse a history that holds
        // a call without its answer. The call may have run in part, so
        // the message tells the model to look before it tries again.
        conversation.push(Message {
            role: omatik_core::conversation::Role::Tool,
            parts: vec![Part::ToolResult {
                call: call.clone(),
                output: "the run ended before this call had a result: it may have run in part, \
                     so look at what it did before you try it again"
                    .to_owned(),
                error: None,
            }],
        });
    }
    conversation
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
) -> Result<ExitCode, RunError> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(RunError::Runtime)?;
    // The interrupt: the first Ctrl-C sets the cancel flag, so the run
    // ends stopped at its next step; a second one ends the process at
    // once. The watcher lives on the run's runtime and goes with it.
    let cancel = Cancel::new();
    watch_interrupt(&runtime, cancel.clone());
    let output = runtime.block_on(omatik_core::run::run(RunInput {
        adapters: agent.adapters,
        conversation,
        resumed,
        prompt: prompt.to_owned(),
        run: RunId::random(),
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

/// Watches the interrupt signal on the runtime while a run goes on:
/// the first Ctrl-C sets the cancel flag, so the run ends stopped at
/// its next step, and a second one ends the process at once. The
/// watcher lives until the runtime does. When the signal cannot be
/// watched, the run goes on without this one: nothing else is here to
/// stop it.
fn watch_interrupt(runtime: &tokio::runtime::Runtime, cancel: Cancel) {
    runtime.spawn(async move {
        let Ok(mut interrupt) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
        else {
            return;
        };
        interrupt.recv().await;
        cancel.cancel();
        // The second Ctrl-C ends the process at once, with the exit
        // code of an interrupted run. It has no test: nothing in this
        // build ignores a cancel for long, so the path cannot be
        // reached in a test. It is read at review and is on the
        // findings list.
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
    use super::{RunOutput, WallClock, conversation_of, exit_code, write_warnings};
    use omatik_core::adapter::Clock as _;
    use omatik_core::conversation::{Message, Part, Role};
    use omatik_core::event::{
        DeniedBy, Event, Kind, MessageCompleted, Prompt, Role as PromptRole, RunStatus, ToolCall,
        ToolDenied, ToolResult,
    };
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

    /// One event of a stored run, at a fixed moment.
    fn an_event(seq: u64, kind: Kind) -> Event {
        Event::new(
            "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b",
            seq,
            1_765_300_000_000,
            kind,
        )
    }

    /// The opening of a stored run: the user's prompt, the model's
    /// completed text, and the call it asked for.
    fn a_prompt_a_text_and_a_call() -> Vec<Event> {
        vec![
            an_event(
                1,
                Kind::Prompt(Prompt {
                    role: PromptRole::User,
                    text: "Clean the build.".to_owned(),
                }),
            ),
            an_event(
                2,
                Kind::MessageCompleted(MessageCompleted {
                    text: "I will remove it.".to_owned(),
                }),
            ),
            an_event(
                3,
                Kind::ToolCall(ToolCall {
                    call: "call_1".to_owned(),
                    tool: "shell".to_owned(),
                    arguments: [("command".to_owned(), serde_json::json!("rm -rf build"))]
                        .into_iter()
                        .collect(),
                }),
            ),
        ]
    }

    /// A denied call reads back with the reason the model was given in
    /// the run: the assistant's call, then a tool message whose output
    /// is the reason, with no error.
    #[test]
    fn a_denied_call_reads_back_with_its_reason() {
        let mut events = a_prompt_a_text_and_a_call();
        events.push(an_event(
            4,
            Kind::ToolDenied(ToolDenied {
                call: "call_1".to_owned(),
                tool: "shell".to_owned(),
                by: DeniedBy::Ask,
                reason: "nobody is there to answer".to_owned(),
            }),
        ));
        let conversation = conversation_of(&events);

        assert_eq!(
            conversation,
            vec![
                Message {
                    role: Role::User,
                    parts: vec![Part::Text {
                        text: "Clean the build.".to_owned(),
                    }],
                },
                Message {
                    role: Role::Assistant,
                    parts: vec![
                        Part::Text {
                            text: "I will remove it.".to_owned(),
                        },
                        Part::ToolCall {
                            call: "call_1".to_owned(),
                            tool: "shell".to_owned(),
                            arguments: [("command".to_owned(), serde_json::json!("rm -rf build"))]
                                .into_iter()
                                .collect(),
                        },
                    ],
                },
                Message {
                    role: Role::Tool,
                    parts: vec![Part::ToolResult {
                        call: "call_1".to_owned(),
                        output: "nobody is there to answer".to_owned(),
                        error: None,
                    }],
                },
            ],
            "the denial is the result the model was given"
        );
    }

    /// A call whose run ended before anything came of it reads back
    /// with a tool message that says the run ended and the call may
    /// have run in part, so the model looks before it tries the call
    /// again. No error is named.
    #[test]
    fn a_call_with_nothing_after_it_reads_back_with_the_run_ended_result() {
        let events = a_prompt_a_text_and_a_call();
        let conversation = conversation_of(&events);

        let last = conversation.last().expect("the call's message");
        let Message { role, parts } = last;
        assert_eq!(*role, Role::Tool);
        match parts.first() {
            Some(Part::ToolResult {
                call,
                output,
                error,
            }) => {
                assert_eq!(call, "call_1");
                assert_eq!(error, &None, "no error is named");
                assert!(
                    output.contains("ended") && output.contains("may have run in part"),
                    "says the run ended and the call may have run: {output:?}"
                );
                assert!(
                    output.contains("look"),
                    "tells the model to look first: {output:?}"
                );
            }
            other => panic!("the call's message is {other:?}"),
        }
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
        )
        .expect("the lines are written");
        assert_eq!(
            String::from_utf8(buffer).expect("the lines are text"),
            "omatik: the first\nomatik: the second\n"
        );
    }

    /// A call that has its result reads back as it always did: nothing
    /// is added for it.
    #[test]
    fn a_call_with_its_result_reads_back_as_it_always_did() {
        let mut events = a_prompt_a_text_and_a_call();
        events.push(an_event(
            4,
            Kind::ToolResult(ToolResult {
                call: "call_1".to_owned(),
                tool: "shell".to_owned(),
                output: "removed".to_owned(),
                error: None,
                duration_ms: 12,
                truncated: false,
                allowed_by: omatik_core::event::AllowedBy::Rule,
            }),
        ));
        let conversation = conversation_of(&events);

        assert_eq!(conversation.len(), 3, "no message is added for the call");
        let last = conversation.last().expect("the result's message");
        let Message { role, parts } = last;
        assert_eq!(*role, Role::Tool);
        assert_eq!(
            parts.first(),
            Some(&Part::ToolResult {
                call: "call_1".to_owned(),
                output: "removed".to_owned(),
                error: None,
            }),
            "the result as it was"
        );
    }
}
