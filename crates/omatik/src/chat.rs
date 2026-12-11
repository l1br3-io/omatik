//! The chat session: one prompt, one run, plain lines, the terminal's
//! own scrollback. The loop reads a line, starts a run, and shows what
//! happens; the answer streams as whole lines, a line written when it
//! is whole.
//!
//! The session never touches a terminal: it is given its lines
//! ([`Lines`]), the facts `main` found at the edge, and a tokio
//! runtime to wait on ([`serve`]). Nothing on the runtime's side waits
//! on the terminal: one thread of the session's own is the only user
//! of the `Lines`, and everything the session and its runs write goes
//! to it over a channel. A read that waits on a person holds nothing
//! of the session back, and a line typed while a run is going is read
//! when the next prompt waits, so no line is lost.

pub(crate) mod ask;

use std::io::Write as _;
use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use omatik_core::adapter::{AdapterError, Cancel, EventSink};
use omatik_core::conversation::Message;
use omatik_core::event::{Event, Kind, RunStatus};
use omatik_core::prelude::BoxFut;
use omatik_core::run::{RunId, RunInput};

use crate::assemble::{Agent, AssembleError, assemble};
use crate::output::TextSink;
use crate::run::WallClock;
use crate::settings::{self, FileText, Flags, Settings, SettingsError, read_policy_file};
use omatik_store::SessionStore;

/// What went wrong before the session began. Each one is a usage
/// error: the exit code is 2, the reason is on standard error, and no
/// banner is written. Each one's own text says the whole reason, with
/// nothing left to the chain.
#[derive(Debug, thiserror::Error)]
pub enum ChatError {
    /// The settings could not be resolved, or `omatik.toml` could not
    /// be read.
    #[error(transparent)]
    Settings(#[from] SettingsError),
    /// The session's working directory is not a directory: the session
    /// stops before anything runs.
    #[error("not a directory: {}", path.display())]
    NotADirectory {
        /// The path that is not a directory.
        path: std::path::PathBuf,
    },
    /// The first agent could not be put together: the provider's
    /// settings are not usable, the rules or hooks of `omatik.toml`
    /// break one of their checks, or the store could not open.
    #[error(transparent)]
    Assemble(#[from] AssembleError),
    /// The runtime that runs the session could not start.
    #[error("the runtime could not start: {0}")]
    Runtime(#[source] std::io::Error),
}

/// What the session reads and writes. The real one is the terminal; a
/// test passes its own.
pub trait Lines: Send + 'static {
    /// Reads one line, without its line break, or none when the input
    /// is over. The call may block: the session reads on a thread of
    /// its own, so a blocked read holds nothing of the session back.
    fn read_line(&mut self) -> Option<String>;

    /// Writes the text as it is given. A whole line carries its own
    /// line break; the prompt `> ` carries none, so what a person
    /// types follows it on the line it opens.
    fn write_line(&mut self, line: &str);
}

/// The real lines: standard input in, standard output out. Used only
/// by the session's own thread, which is the only reader of the
/// `Lines`.
pub struct TerminalLines;

impl Lines for TerminalLines {
    fn read_line(&mut self) -> Option<String> {
        let mut line = String::new();
        match std::io::stdin().read_line(&mut line) {
            Ok(0) => None,
            Ok(_) => Some(line.trim_end_matches(['\n', '\r']).to_owned()),
            Err(_) => None,
        }
    }

    fn write_line(&mut self, line: &str) {
        let mut out = std::io::stdout();
        let _ = out.write_all(line.as_bytes());
        let _ = out.flush();
    }
}

/// One chat session: what it reads and writes, the machine's facts
/// `main` found once at the edge, and the flags of the command line.
pub struct ChatRequest {
    /// The lines the session reads and writes.
    pub lines: Box<dyn Lines>,
    /// Whether the stream the model's text goes to is a terminal,
    /// which `main` finds out once, at the edge: the care for a
    /// terminal on the model's text is the text sink's own.
    pub out_is_terminal: bool,
    /// Whether standard error is a terminal, which `main` finds out
    /// once, at the edge. The session writes one thing there, the
    /// warnings of the policy file, and they get that care; every
    /// line of the session itself goes to the one stream of `Lines`,
    /// whose own flag decides the care for it.
    pub err_is_terminal: bool,
    /// Whether the session's own colors are on, which `main` decides
    /// once, at the edge: no `NO_COLOR`, and standard output a
    /// terminal.
    pub colors: bool,
    /// What the command line carried for the settings. The flags of
    /// `run`, and no flag is new.
    pub flags: Flags,
    /// The run to begin the chain at, when there is one.
    pub resume: Option<String>,
    /// Whether the latest run in the directory begins the chain.
    pub continue_latest: bool,
    /// Where a stop arrives from, when a test plays the signal
    /// watcher: the session does with each arrival what it does with a
    /// stop. None when only the real signal watches.
    pub stop: Option<tokio::sync::mpsc::UnboundedReceiver<()>>,
}

/// One message for the session's lines thread: the only two things
/// that ever happen to the `Lines`.
#[derive(Debug)]
pub(crate) enum Out {
    /// Write this text as it is.
    Write(String),
    /// Read one line and hand it on.
    Arm,
}

/// The colors of the session's own: plain ANSI, and the whole list of
/// what the session ever writes when colors are on — the prompt line,
/// the question, and a failed run's line. The test checks against
/// this list.
const BOLD: &str = "1";
const RED: &str = "31";
const YELLOW: &str = "33";

/// Everything the session and its runs write goes through here, on its
/// way to the lines' one thread. The model's text arrives in pieces
/// (the text sink writes each piece as it comes): what is not a whole
/// line yet is kept, a line goes out at the line break, and the rest
/// goes out when the run has ended, so an answer that ends with no
/// line break is not lost. The lines of the session's own are whole
/// when they are written.
///
/// The care for a terminal: everything the session writes goes to the
/// one stream of `Lines`, so one flag decides it — the flag of that
/// stream. The text sink escapes the model's text and the activity
/// lines with it ([`session_sink`]), and the lines of the session's
/// own are escaped here with it. Both are
/// [`crate::output::for_stream`], and no second copy of the care is
/// written.
pub(crate) struct Router {
    /// Where finished text goes: to the lines' one thread.
    out: std::sync::mpsc::Sender<Out>,
    /// Whether the stream the lines go to is a terminal.
    out_is_terminal: bool,
    /// Whether the session's own colors are on.
    colors: bool,
    /// The model's text that is not a whole line yet.
    model_partial: String,
    /// The sink's activity lines that are not whole lines yet. A
    /// message of a few lines leaves a tail with no line break behind.
    activity_partial: String,
}

impl Router {
    /// A piece of the model's text, as the text sink escaped it. The
    /// pieces are text, so the whole is text as it came.
    fn feed_model_text(&mut self, bytes: &[u8]) {
        self.model_partial.push_str(&String::from_utf8_lossy(bytes));
        Self::emit_lines(&mut self.model_partial, &self.out);
    }

    /// The rest of the model's text, when the run has ended.
    fn finish_model_text(&mut self) {
        Self::emit_tail(&mut self.model_partial, &self.out);
    }

    /// A piece the sink wrote on its activity stream.
    fn feed_activity(&mut self, bytes: &[u8]) {
        self.activity_partial
            .push_str(&String::from_utf8_lossy(bytes));
        Self::emit_lines(&mut self.activity_partial, &self.out);
    }

    /// The sink's activity tail, when the run has ended.
    fn finish_activity(&mut self) {
        Self::emit_tail(&mut self.activity_partial, &self.out);
    }

    /// Everything whole in the buffer, one line each, as it came.
    fn emit_lines(buffer: &mut String, out: &std::sync::mpsc::Sender<Out>) {
        while let Some(position) = buffer.find('\n') {
            let line = buffer.drain(..=position).collect::<String>();
            let _ = out.send(Out::Write(line));
        }
    }

    /// A tail with no line break of its own: out as a line, with one.
    fn emit_tail(buffer: &mut String, out: &std::sync::mpsc::Sender<Out>) {
        if !buffer.is_empty() {
            let tail = std::mem::take(buffer);
            let _ = out.send(Out::Write(tail + "\n"));
        }
    }

    /// One line of the session's own, whole, escaped and colored, with
    /// its line break. The text is escaped before any color is put
    /// around it, so a control of direction outside cannot ride in on
    /// the color.
    fn write_own(&mut self, line: &str, color: Option<&'static str>) {
        let body = crate::output::for_stream(line, self.out_is_terminal);
        let line = match (self.colors, color) {
            (true, Some(code)) => format!("\u{1b}[{code}m{body}\u{1b}[0m"),
            _ => body.into_owned(),
        };
        let _ = self.out.send(Out::Write(line + "\n"));
    }

    /// The prompt, written with no line break, so the answer follows
    /// it on the line it opens.
    fn write_prompt(&mut self) {
        let prompt = if self.colors {
            format!("\u{1b}[{BOLD}m> \u{1b}[0m")
        } else {
            "> ".to_owned()
        };
        let _ = self.out.send(Out::Write(prompt));
    }
}

/// The writer the model's text arrives on: the stream a text sink for
/// this session hands the run.
#[derive(Clone)]
struct ModelText {
    router: Arc<Mutex<Router>>,
}

impl std::io::Write for ModelText {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.router
            .lock()
            .expect("the router lock holds")
            .feed_model_text(bytes);
        Ok(bytes.len())
    }

    // The sink flushes after every piece, so the reader sees the text
    // as it arrives; a flush of this writer lets no partial line out.
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The writer the sink's activity lines arrive on.
#[derive(Clone)]
struct ActivityLines {
    router: Arc<Mutex<Router>>,
}

impl std::io::Write for ActivityLines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.router
            .lock()
            .expect("the router lock holds")
            .feed_activity(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The session's one thread of its own, the only user of the `Lines`.
/// It writes what it is handed and reads when it is armed; while a
/// read waits on a person, what the session writes waits behind it and
/// goes out first when the read is over. That is the shape that keeps
/// the session testable (design C of the chunk): the runtime's side
/// never waits on the terminal, it waits on channels — so a run
/// streams while nobody types, and a stop is noticed while a question
/// waits for an answer.
fn spawn_lines_owner(
    lines: Box<dyn Lines>,
    inbox: std::sync::mpsc::Receiver<Out>,
    reads: tokio::sync::mpsc::UnboundedSender<Option<String>>,
) {
    let started = std::thread::Builder::new()
        .name("omatik-chat-lines".to_owned())
        .spawn(move || {
            let mut lines = lines;
            // A read is armed and then waited for; between reads, the
            // writes go out as they come. While a read waits on a
            // person, what the session writes waits behind it, and
            // goes out when the read is over — first, so the person
            // reads what happened before the line they typed is taken
            // as the next prompt. An arm among those is the duplicate
            // of the read just delivered: its waiter was gone, and the
            // delivered line is its answer.
            loop {
                match inbox.recv() {
                    Ok(Out::Write(text)) => lines.write_line(&text),
                    Ok(Out::Arm) => {
                        let line = lines.read_line();
                        while let Ok(Out::Write(text)) = inbox.try_recv() {
                            lines.write_line(&text);
                        }
                        // The session is gone: the thread is done, and
                        // the line it read is nobody's.
                        if reads.send(line).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
    // A thread that cannot start leaves a session that cannot read.
    started.expect("the lines thread starts");
}

/// What one run in progress leaves at the place a stop arrives.
struct RunGate {
    /// The run's cancel flag, none when no run is going.
    cancel: Option<Cancel>,
    /// Where a question that waits for an answer learns that the stop
    /// came: the gate fires it once, at the stop, and the questions of
    /// the run each watch it. Set when the run begins, taken by the
    /// stop.
    pending_ask: Option<tokio::sync::watch::Sender<bool>>,
}

/// What a stop arrives at: the run in progress, and the question it
/// may have open. One place, so the signal watcher and a test's stop
/// feed do exactly the same thing.
struct Shared {
    gate: Mutex<RunGate>,
    /// Tells the session loop to leave, when a stop comes with no run
    /// going.
    leave: tokio::sync::mpsc::UnboundedSender<()>,
}

impl Shared {
    /// A stop: with a run in progress, the run is cancelled and its
    /// pending question denied; with no run going, the session ends.
    /// The cancel and the question are taken under one lock, so a
    /// stop that lands between a question's check and its wait is
    /// seen whichever way it lands.
    fn stop(&self) {
        let mut gate = self.gate.lock().expect("the gate lock holds");
        match gate.cancel.take() {
            Some(cancel) => {
                cancel.cancel();
                if let Some(stop_ask) = gate.pending_ask.take() {
                    let _ = stop_ask.send(true);
                }
            }
            None => {
                let _ = self.leave.send(());
            }
        }
    }
}

/// The session, as the watcher of `run.rs` sees it: the first Ctrl-C
/// stops what is going on — the run in progress, its open question
/// included — and with no run going, ends the session.
struct SessionTarget(Arc<Shared>);

impl crate::run::InterruptTarget for SessionTarget {
    fn interrupt(&self) {
        self.0.stop();
    }
}

/// The tokens and the cost of the session so far: the totals of its
/// runs, added up. The cost of a run is its tokens at the prices of
/// the policy file, the same numbers a run's own last line shows; with
/// no price set, there is no cost.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct SessionUsage {
    input: u64,
    output: u64,
    cost_micros: Option<u64>,
}

impl SessionUsage {
    /// Adds one run's totals, at the session's prices.
    fn add(&mut self, totals: &omatik_core::run::Totals, prices: Option<(u64, u64)>) {
        self.input = self.input.saturating_add(totals.input);
        self.output = self.output.saturating_add(totals.output);
        self.cost_micros = match prices {
            Some((input_price, output_price)) => Some(
                self.cost_micros
                    .unwrap_or_default()
                    .saturating_add(crate::settings::cost_micros(totals.input, input_price))
                    .saturating_add(crate::settings::cost_micros(totals.output, output_price)),
            ),
            None => None,
        };
    }

    /// The line `/usage` writes.
    fn line(&self) -> String {
        let mut line = format!(
            "tokens this session: in {}, out {}",
            self.input, self.output
        );
        if let Some(cost) = self.cost_micros {
            line.push_str(&format!(", cost ${}", crate::output::dollars(cost)));
        }
        line
    }
}

/// One chat session: the parts that stay the same for every prompt,
/// and the chain the prompts build.
struct Session {
    settings: Settings,
    file_text: Option<FileText>,
    environment: Vec<(String, String)>,
    /// Whether the stream the lines go to is a terminal, found once
    /// at the edge.
    out_is_terminal: bool,
    /// The prices of the policy file, both set or none: the cost on a
    /// run's last line.
    prices: Option<(u64, u64)>,
    router: Arc<Mutex<Router>>,
    shared: Arc<Shared>,
    /// Where a read is armed: the lines' one thread. The prompt line
    /// and a question each arm one read, never at the same time.
    outbox: std::sync::mpsc::Sender<Out>,
    /// Where the armed read hands its line.
    reads: Arc<tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<Option<String>>>>,
    /// The calls `a` remembered, for the rest of the session.
    remembered: Arc<Mutex<Vec<ask::CallKey>>>,
    /// The tokens and the cost of the session so far.
    usage: SessionUsage,
    /// The conversation the next run starts from: what the last run
    /// ended with, whatever way it ended.
    conversation: Vec<Message>,
    /// The run the next one resumes, whatever way the last ended.
    last_run: Option<RunId>,
    /// The agent put together before the banner, for the first prompt,
    /// with the run's id and the cancel flag it was put together with:
    /// the flag is the first prompt's own, so a cancel reaches the
    /// servers it holds (question 78 of the mcp spec).
    ready: Option<(Agent, RunId, Cancel)>,
    /// The chain the flags asked for, read back before the loop: the
    /// run to begin at and the conversation it ended with. An error is
    /// the one line the session says about it, and the session goes on
    /// from nothing.
    begin_chain: Result<Option<(RunId, Vec<Message>)>, String>,
}

/// The sink of one run of the session: a text sink on the session's
/// two writers, with the prices of the policy file. Every stream it
/// writes is the one stream the lines go to, so the flag of that
/// stream decides the care for a terminal on the model's text and on
/// the activity lines alike; standard error is not in it. The sinks
/// are the caller's to give (design A of the chunk), and a session
/// gives its own.
fn session_sink(
    router: &Arc<Mutex<Router>>,
    out_is_terminal: bool,
    prices: Option<(u64, u64)>,
) -> TextSink<ModelText, ActivityLines> {
    TextSink::new(
        ModelText {
            router: Arc::clone(router),
        },
        ActivityLines {
            router: Arc::clone(router),
        },
        out_is_terminal,
        out_is_terminal,
        prices,
    )
}

/// The sink of the session's runs: the session's text sink, with the
/// lines a chat does not say. Text mode's `?` line says nobody is
/// here to give an answer; in a chat the session is the run's ask,
/// and the question is the two lines of the spec. A fatal error is
/// the run's failure, and the session says it once, in one line of
/// its own after the run; an error that is not fatal is a problem the
/// run goes on past, and the sink writes it.
struct ChatSink {
    inner: TextSink<ModelText, ActivityLines>,
}

impl EventSink for ChatSink {
    fn sink(&self, event: &Event) -> BoxFut<'static, Result<(), AdapterError>> {
        let skipped = match event.kind() {
            Kind::PermissionAsked(_) => true,
            Kind::Error(fields) => fields.fatal,
            _ => false,
        };
        if skipped {
            return Box::pin(std::future::ready(Ok(())));
        }
        self.inner.sink(event)
    }
}

impl Session {
    /// The sink of one run.
    fn sink(&self) -> ChatSink {
        ChatSink {
            inner: session_sink(&self.router, self.out_is_terminal, self.prices),
        }
    }

    /// One prompt, one run. The run writes through the session's sink
    /// as it goes; when it is over the session says what happened, and
    /// the chain continues from what the run ended with — completed,
    /// stopped or failed — so the next prompt is heard after the one
    /// that got no answer (question 56).
    async fn run_prompt(&mut self, prompt: &str) {
        // The gate is set before anything of the run exists: a stop
        // that lands while the agent is being put together cancels
        // this run, and is not mistaken for a stop at the prompt line.
        // The run's question signal is at the gate with it, so a stop
        // that lands at any point of the run — before a question is
        // written included — reaches it. The flag is the one the
        // agent was put together with: the first prompt takes the one
        // the pre-banner agent holds, a later prompt makes a fresh one
        // for the agent it assembles here, so a cancel reaches the
        // servers before they start (question 78 of the mcp spec).
        let ready = self.ready.take();
        let cancel = match &ready {
            Some((_, _, cancel)) => cancel.clone(),
            None => Cancel::new(),
        };
        let (stop_ask, stop_asked) = tokio::sync::watch::channel(false);
        *self.shared.gate.lock().expect("the gate lock holds") = RunGate {
            cancel: Some(cancel.clone()),
            pending_ask: Some(stop_ask),
        };
        // One run id per prompt, the way `run` makes one per run, so
        // the hooks' JSON and the events name the same run. The first
        // prompt uses the agent put together before the banner; every
        // later prompt puts an agent together again from the text that
        // was read once, hooks included, so the hooks of `omatik.toml`
        // run at every prompt.
        let (agent, run_id) = match ready {
            Some((agent, run_id, _)) => (agent, run_id),
            None => {
                let run_id = RunId::random();
                let sink: Box<dyn EventSink> = Box::new(self.sink());
                match assemble(
                    &self.settings,
                    self.file_text.as_ref(),
                    sink,
                    self.environment.clone(),
                    &run_id,
                    &[],
                    cancel.clone(),
                ) {
                    Ok(agent) => (agent, run_id),
                    Err(error) => {
                        // An agent that cannot be put together after
                        // the session began is written like a failed
                        // run, and the session goes on from its last
                        // run. The gate is emptied: with no run going,
                        // a stop is a stop at the prompt line again.
                        *self.shared.gate.lock().expect("the gate lock holds") = RunGate {
                            cancel: None,
                            pending_ask: None,
                        };
                        self.router
                            .lock()
                            .expect("the router lock holds")
                            .write_own(&format!("error: {error}"), Some(RED));
                        return;
                    }
                }
            }
        };
        let Agent {
            mut adapters,
            model,
            turn_limit,
            secrets,
        } = agent;
        // `a` wraps the assembled policy, whatever it is: a call the
        // session remembers is allowed with the origin `ask` before
        // the policy is asked, and nothing else changes. With no
        // `omatik.toml` there is no assembled policy, and the wrapper
        // is still there, so the remembered call is remembered.
        adapters.policy = Some(Box::new(ask::AskPolicy::new(
            adapters.policy.take(),
            Arc::clone(&self.remembered),
        )) as Box<dyn omatik_core::adapter::Policy>);
        // The session is the run's ask: the question and its three
        // answers, with the stop of this run at hand and the run's own
        // secrets, so the question is masked like the events are.
        adapters.ask = Some(Box::new(ask::AskLines::new(
            Arc::clone(&self.router),
            self.outbox.clone(),
            Arc::clone(&self.reads),
            cancel.clone(),
            secrets.clone(),
            stop_asked,
            Arc::clone(&self.remembered),
        )));
        let output = omatik_core::run::run(RunInput {
            adapters,
            conversation: std::mem::take(&mut self.conversation),
            resumed: self.last_run.clone(),
            prompt: prompt.to_owned(),
            run: run_id.clone(),
            cwd: self.settings.working_directory.display().to_string(),
            model,
            turn_limit,
            secrets,
            clock: Box::new(WallClock),
            cancel,
        })
        .await;
        *self.shared.gate.lock().expect("the gate lock holds") = RunGate {
            cancel: None,
            pending_ask: None,
        };

        // The run is over: the answer's last line, if it had no line
        // break of its own, goes out now, and then what the session
        // has to say about how it ended.
        {
            let mut router = self.router.lock().expect("the router lock holds");
            router.finish_model_text();
            router.finish_activity();
            if let Some(failure) = &output.failure {
                router.write_own(&format!("error: {failure}"), Some(RED));
            }
            if output.status == RunStatus::Stopped {
                router.write_own("the run was stopped.", None);
            }
            if output.status == RunStatus::Limit {
                router.write_own("the run reached its turn limit.", None);
            }
        }
        self.conversation = output.conversation;
        self.last_run = Some(run_id);
        self.usage.add(&output.totals, self.prices);
    }

    /// The session: the banner, then, for every line, either a command
    /// or a prompt. It ends with the exit code of how the session was
    /// left: 0 on `/quit` or a closed input, 130 on a stop with no run
    /// going.
    async fn run(mut self, mut leave: tokio::sync::mpsc::UnboundedReceiver<()>) -> u8 {
        self.router
            .lock()
            .expect("the router lock holds")
            .write_own("omatik chat. Type /help for the commands.", None);
        match std::mem::replace(&mut self.begin_chain, Ok(None)) {
            Ok(Some((run, conversation))) => {
                self.last_run = Some(run);
                self.conversation = conversation;
            }
            Ok(None) => {}
            Err(reason) => {
                // A run that cannot be found is one line, and the
                // session goes on from nothing.
                self.router
                    .lock()
                    .expect("the router lock holds")
                    .write_own(&format!("this run cannot be resumed: {reason}"), None);
            }
        }
        loop {
            {
                let mut router = self.router.lock().expect("the router lock holds");
                router.write_prompt();
            }
            // The read is armed after the prompt is in the queue, so
            // the lines' thread meets them in this order. The
            // receiver's lock is held only for this wait: a question
            // of a run takes it for its own wait, and the two waits
            // never happen at once, because the loop waits only where
            // no run is going.
            let line = {
                let mut reads = self.reads.lock().await;
                let _ = self.outbox.send(Out::Arm);
                tokio::select! {
                    read = reads.recv() => read.flatten(),
                    _ = leave.recv() => return 130,
                }
            };
            let Some(text) = line else {
                // No line at all: the input is over, and the session
                // ends the way /quit does.
                return 0;
            };
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            match trimmed {
                "/quit" => return 0,
                "/new" => {
                    // A new session begins with nothing of the one
                    // before: the model forgets the earlier exchange,
                    // and the calls `a` remembered are forgotten too
                    // (question 72).
                    self.conversation = Vec::new();
                    self.last_run = None;
                    // The usage starts at zero again, the way the
                    // session begins with nothing of the one before.
                    self.usage = SessionUsage::default();
                    self.remembered
                        .lock()
                        .expect("the remembered lock holds")
                        .clear();
                }
                "/usage" => {
                    let line = self.usage.line();
                    self.router
                        .lock()
                        .expect("the router lock holds")
                        .write_own(&line, None);
                }
                "/help" => {
                    let mut router = self.router.lock().expect("the router lock holds");
                    router.write_own("/help   the commands", None);
                    router.write_own(
                        "/new    a new session: the model forgets the earlier exchange",
                        None,
                    );
                    router.write_own(
                        "/usage  the tokens and the cost of this session so far",
                        None,
                    );
                    router.write_own("/quit   leave", None);
                }
                _ if trimmed.starts_with('/') => {
                    self.router
                        .lock()
                        .expect("the router lock holds")
                        .write_own("that is not a command. /help lists the commands.", None);
                }
                prompt => self.run_prompt(prompt).await,
            }
        }
    }
}

/// One chat session: the settings, the lines, the banner, and every
/// prompt as a run of its own. `main.rs` calls it with the machine's
/// facts found at the edge and a runtime of its own; a test calls it
/// with a world and lines of its own.
///
/// # Errors
/// [`ChatError`]: a usage error before the session begins — settings
/// that do not resolve, a working directory that is not a directory,
/// settings that cannot make an agent, or a runtime that cannot
/// start. Such an error is exit code 2, and no banner is written.
pub fn serve(
    request: ChatRequest,
    runtime: tokio::runtime::Runtime,
    current_directory: &Path,
    environment: Vec<(String, String)>,
) -> Result<ExitCode, ChatError> {
    // The settings, and the policy file read once for them. A usage
    // error here ends the command before anything is written.
    let (_, policy_path) = settings::paths(&request.flags, current_directory);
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
    if !resolved.working_directory.is_dir() {
        return Err(ChatError::NotADirectory {
            path: resolved.working_directory,
        });
    }

    // The lines: one thread of the session's own is their only user,
    // and everything goes to it over a channel, so nothing on the
    // runtime's side waits on the terminal (design C of the chunk).
    let (outbox, inbox) = std::sync::mpsc::channel::<Out>();
    let (reads, reads_receiver) = tokio::sync::mpsc::unbounded_channel::<Option<String>>();
    spawn_lines_owner(request.lines, inbox, reads);
    let router = Arc::new(Mutex::new(Router {
        out: outbox.clone(),
        out_is_terminal: request.out_is_terminal,
        colors: request.colors,
        model_partial: String::new(),
        activity_partial: String::new(),
    }));
    let (leave, leave_receiver) = tokio::sync::mpsc::unbounded_channel::<()>();
    let shared = Arc::new(Shared {
        gate: Mutex::new(RunGate {
            cancel: None,
            pending_ask: None,
        }),
        leave,
    });
    let reads = Arc::new(tokio::sync::Mutex::new(reads_receiver));

    // Each warning of the policy file is one line on standard error,
    // before the banner, the way `run` writes them; a stream that
    // cannot take the line is no reason to stop: the warnings are
    // advisory, and the session goes on.
    let warnings = file_text
        .as_ref()
        .map(|file| file.warnings.as_slice())
        .unwrap_or(&[]);
    let _ = crate::run::write_warnings(&mut std::io::stderr(), warnings, request.err_is_terminal);

    // The first agent, before the banner: settings that cannot make an
    // agent are a usage error, and no banner is written (question 56).
    // Its sink is the session's own (design A of the chunk: the sinks
    // are the caller's to give, and `serve` will use this same door),
    // and its run id is the first prompt's. Its cancel flag goes with
    // it, kept with the ready agent: the first prompt's run uses that
    // one, so a cancel reaches the servers before they start
    // (question 78 of the mcp spec).
    let prices = settings::prices(&file_settings);
    let run_id = RunId::random();
    let cancel = Cancel::new();
    let sink: Box<dyn EventSink> = Box::new(ChatSink {
        inner: session_sink(&router, request.out_is_terminal, prices),
    });
    let agent = assemble(
        &resolved,
        file_text.as_ref(),
        sink,
        environment.clone(),
        &run_id,
        &[],
        cancel.clone(),
    )?;

    // The chain the flags ask for, read back by the store's
    // `resume_from`, the one copy of the walk, the way `run` reads it
    // back. A run that cannot be found is one line, and the session
    // goes on from nothing.
    let begin_chain = if let Some(id) = &request.resume {
        match SessionStore::open(&resolved.home) {
            Err(error) => Err(error.to_string()),
            Ok(store) => store
                .resume_from(id)
                .map(Some)
                .map_err(|error| error.to_string()),
        }
    } else if request.continue_latest {
        match SessionStore::open(&resolved.home) {
            Err(error) => Err(error.to_string()),
            Ok(store) => match store.latest(&resolved.working_directory.display().to_string()) {
                Err(error) => Err(error.to_string()),
                Ok(None) => Err("no run started in this directory".to_owned()),
                Ok(Some(summary)) => store
                    .resume_from(&summary.id)
                    .map(Some)
                    .map_err(|error| error.to_string()),
            },
        }
    } else {
        Ok(None)
    };

    // The real signal watches for the whole session, the way it
    // watches for `omatik run`, and the session is the target it is
    // handed (design B of the chunk): the first Ctrl-C stops what is
    // going on, a second ends the process at once.
    crate::run::watch_interrupt(&runtime, Arc::new(SessionTarget(Arc::clone(&shared))));

    // A stop the caller feeds is a stop, the way the signal watcher's
    // one is: each arrival does what a stop does.
    if let Some(mut feed) = request.stop {
        let shared_for_feed = Arc::clone(&shared);
        runtime.spawn(async move {
            while feed.recv().await.is_some() {
                shared_for_feed.stop();
            }
        });
    }

    let session = Session {
        settings: resolved,
        file_text,
        environment,
        out_is_terminal: request.out_is_terminal,
        prices,
        router: Arc::clone(&router),
        shared,
        outbox,
        reads,
        remembered: Arc::new(Mutex::new(Vec::new())),
        usage: SessionUsage::default(),
        conversation: Vec::new(),
        last_run: None,
        ready: Some((agent, run_id, cancel)),
        begin_chain,
    };
    let code = runtime.block_on(session.run(leave_receiver));
    // The session is over: every run has ended, every sink has taken
    // its events. The runtime is shut down in the background, the way
    // `run_agent` shuts one down, so the process does not wait for a
    // request the cancel parked.
    runtime.shutdown_background();
    Ok(ExitCode::from(code))
}

#[cfg(test)]
mod tests {
    use super::{ActivityLines, ModelText, Out, Router};
    use omatik_core::adapter::EventSink as _;
    use omatik_core::event::{Event, Kind, ToolCall};
    use std::future::Future;
    use std::sync::{Arc, Mutex};

    /// Runs one future of a test that brings no runtime of its own.
    fn wait<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the test runtime builds")
            .block_on(future)
    }

    /// A tool call of the shell, with the command as the model wrote it.
    fn a_shell_call(command: &str) -> Event {
        let mut arguments = serde_json::Map::new();
        arguments.insert(
            "command".to_owned(),
            serde_json::Value::String(command.to_owned()),
        );
        Event::new(
            "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b",
            1,
            1_765_300_000_123,
            Kind::ToolCall(ToolCall {
                call: "call_1".to_owned(),
                tool: "shell".to_owned(),
                arguments,
            }),
        )
    }

    /// The sink of the session, as the session builds it: the flag of
    /// the lines' stream on every stream it writes.
    fn the_session_s_sink(
        router: &Arc<std::sync::Mutex<Router>>,
    ) -> crate::output::TextSink<ModelText, ActivityLines> {
        super::session_sink(router, true, None)
    }

    /// A router with the receiver of its own thread, and what came
    /// through as one text.
    fn a_router(out_is_terminal: bool, colors: bool) -> (Router, std::sync::mpsc::Receiver<Out>) {
        let (out, inbox) = std::sync::mpsc::channel();
        (
            Router {
                out,
                out_is_terminal,
                colors,
                model_partial: String::new(),
                activity_partial: String::new(),
            },
            inbox,
        )
    }

    /// The texts that came through, in order.
    fn taken(inbox: &std::sync::mpsc::Receiver<Out>) -> Vec<String> {
        let mut texts = Vec::new();
        while let Ok(Out::Write(text)) = inbox.try_recv() {
            texts.push(text);
        }
        texts
    }

    /// The model's text goes out a line at a time, and the rest goes
    /// out when the run has ended: an answer that ends with no line
    /// break must not be lost.
    #[test]
    fn the_model_text_waits_for_whole_lines_and_the_rest_goes_out_at_the_end() {
        let (mut router, inbox) = a_router(false, false);
        router.feed_model_text(b"the first line\nthe ");
        assert_eq!(
            taken(&inbox),
            ["the first line\n"],
            "the whole line went out"
        );
        router.feed_model_text(b"rest");
        assert_eq!(taken(&inbox), Vec::<String>::new(), "the rest is held");
        router.finish_model_text();
        assert_eq!(
            taken(&inbox),
            ["the rest\n"],
            "the rest goes out, with a break"
        );
    }

    /// A piece that is several lines emits each one, and an empty tail
    /// emits nothing: a run whose answer ended with a line break adds
    /// no line of its own.
    #[test]
    fn an_answer_that_ends_with_a_line_break_adds_nothing() {
        let (mut router, inbox) = a_router(false, false);
        router.feed_model_text(b"one\ntwo\n");
        router.finish_model_text();
        assert_eq!(taken(&inbox), ["one\n", "two\n"]);
    }

    /// The sink's activity line arrives in two pieces, as the sink
    /// writes the line and then its break, and goes out whole.
    #[test]
    fn the_activity_line_arrives_in_pieces_and_goes_out_whole() {
        let (mut router, inbox) = a_router(false, false);
        router.feed_activity(b"tokens: in 1304, out 150");
        assert_eq!(taken(&inbox), Vec::<String>::new());
        router.feed_activity(b"\n");
        assert_eq!(taken(&inbox), ["tokens: in 1304, out 150\n"]);
    }

    /// A line of the session's own is escaped only to a terminal, and
    /// the color, when colors are on, is put around the escaped text:
    /// a control of direction outside cannot ride in on the color.
    #[test]
    fn a_line_of_the_session_is_escaped_then_colored() {
        let (mut router, inbox) = a_router(true, false);
        router.write_own("the line: \u{202e}reversed", Some(super::RED));
        assert_eq!(
            taken(&inbox),
            ["the line: \\u202ereversed\n"],
            "to a terminal the control of direction is escaped"
        );

        let (mut router, inbox) = a_router(false, true);
        router.write_own("a failure", Some(super::RED));
        assert_eq!(
            taken(&inbox),
            ["\u{1b}[31ma failure\u{1b}[0m\n"],
            "to anything else the text is as it came, and the color around it"
        );
    }

    /// The prompt carries no line break, colored or not.
    #[test]
    fn the_prompt_carries_no_line_break() {
        let (mut router, inbox) = a_router(false, false);
        router.write_prompt();
        assert_eq!(taken(&inbox), ["> "]);

        let (mut router, inbox) = a_router(false, true);
        router.write_prompt();
        assert_eq!(taken(&inbox), ["\u{1b}[1m> \u{1b}[0m"]);
    }

    /// The sink of the session escapes an activity line by the flag of
    /// the stream the lines go to: with the model's stream a terminal
    /// and standard error something else, the escape is still written
    /// as JSON writes it (one stream, one flag).
    #[test]
    fn the_session_s_sink_escapes_by_the_stream_of_the_lines() {
        let (router, inbox) = a_router(true, false);
        let sink = the_session_s_sink(&Arc::new(Mutex::new(router)));
        wait(sink.sink(&a_shell_call("echo \u{1b}m\r"))).expect("the sink takes the call");
        assert_eq!(
            taken(&inbox),
            ["> shell: echo \\u001bm\\u000d\n"],
            "the escape is written as JSON writes it, on the lines' flag alone"
        );
    }

    /// A line of the session's own is escaped by the flag of the
    /// stream the lines go to, whatever standard error is.
    #[test]
    fn a_line_of_the_session_is_escaped_by_the_stream_of_the_lines() {
        let (mut router, inbox) = a_router(true, false);
        router.write_own("the line: \u{202e}reversed", Some(super::RED));
        assert_eq!(
            taken(&inbox),
            ["the line: \\u202ereversed\n"],
            "the flag of the lines' stream decides"
        );
    }
}

#[cfg(test)]
mod usage_tests {
    use super::SessionUsage;
    use omatik_core::run::Totals;

    /// Two runs of 1304 in and 150 out, at the prices of the example:
    /// the tokens add up, and the costs add up to the runs' own.
    #[test]
    fn two_runs_add_up_in_tokens_and_in_cost() {
        let mut usage = SessionUsage::default();
        let totals = Totals {
            input: 1304,
            output: 150,
            ..Default::default()
        };
        usage.add(&totals, Some((150_000, 600_000)));
        usage.add(&totals, Some((150_000, 600_000)));
        assert_eq!(usage.input, 2608);
        assert_eq!(usage.output, 300);
        assert_eq!(usage.cost_micros, Some(572));
        assert_eq!(
            usage.line(),
            "tokens this session: in 2608, out 300, cost $0.000572"
        );
    }

    /// With no price set, there is no cost, and the line names the
    /// tokens alone.
    #[test]
    fn with_no_price_there_is_no_cost() {
        let mut usage = SessionUsage::default();
        usage.add(
            &Totals {
                input: 1304,
                output: 150,
                ..Default::default()
            },
            None,
        );
        assert_eq!(usage.cost_micros, None);
        assert_eq!(usage.line(), "tokens this session: in 1304, out 150");
    }

    /// A session that begins again starts at zero: the default usage
    /// holds nothing, and its line says so.
    #[test]
    fn a_session_that_begins_again_starts_at_zero() {
        let usage = SessionUsage::default();
        assert_eq!(usage.line(), "tokens this session: in 0, out 0");
    }
}
