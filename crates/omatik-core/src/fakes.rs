//! The test doubles: fakes for every adapter, a clock a test sets, and the
//! poll loop that runs a future to its end without a runtime. Built only
//! for tests: nothing here is compiled into the crate.
//!
//! The dials of the doubles (fail modes, records, waiting gates) are built
//! here and first used by the run tasks that need them; the expectation
//! below expires, one line at a time, as they come into use.
#![expect(dead_code, reason = "each dial is used by the run task that needs it")]

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::future::poll_fn;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context as TaskContext, Poll, RawWaker, RawWakerVTable, Waker};
use std::thread::{self, Thread};
use std::vec;

use crate::adapter::{
    AdapterError, Ask, AskQuestion, BoxFut, CallRequest, Cancel, Clock, Decision, EventSink,
    HookOutcome, Hooks, Instructions, Moment, Policy, Provider, Store, ToolOutcome, ToolSpec,
    Tools, ToolsReady, Turn, TurnItem,
};
use crate::conversation::Message;
use crate::event::{Answer, Event};

/// A shared log of arrivals, for a test that needs the order of events
/// across the store and the sinks.
#[derive(Debug, Clone, Default)]
pub struct Journal(Arc<Mutex<Vec<String>>>);

impl Journal {
    /// An empty journal.
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(Vec::new())))
    }

    /// Appends one entry.
    pub fn record(&self, entry: impl Into<String>) {
        self.0
            .lock()
            .expect("no test holds the journal")
            .push(entry.into());
    }

    /// Every entry, in the order they were recorded.
    pub fn entries(&self) -> Vec<String> {
        self.0.lock().expect("no test holds the journal").clone()
    }
}

/// Runs one future to its end, with no runtime: parks the thread whenever
/// the future is not ready, until its waker wakes the thread again. Test
/// support only; a host that runs real runs supplies a real executor.
pub fn block_on<F: Future>(future: F) -> F::Output {
    fn vtable() -> &'static RawWakerVTable {
        unsafe fn clone_waker(data: *const ()) -> RawWaker {
            // SAFETY: `data` is the raw part of a waker this function's
            // caller made, an `Arc<Thread>` leaked by `into_raw`. Taking a
            // copy and forgetting the original keeps the count balanced.
            let thread = unsafe { Arc::from_raw(data.cast::<Thread>()) };
            let copy = Arc::clone(&thread);
            std::mem::forget(thread);
            RawWaker::new(Arc::into_raw(copy).cast::<()>(), vtable())
        }
        unsafe fn wake(data: *const ()) {
            // SAFETY: `data` is a leaked `Arc<Thread>`; this call takes
            // ownership, unparks the thread and drops the last count.
            let thread = unsafe { Arc::from_raw(data.cast::<Thread>()) };
            thread.unpark();
        }
        unsafe fn wake_by_ref(data: *const ()) {
            // SAFETY: `data` is a leaked `Arc<Thread>`; ownership stays
            // with the waker, so the handle is forgotten after the unpark.
            let thread = unsafe { Arc::from_raw(data.cast::<Thread>()) };
            thread.unpark();
            std::mem::forget(thread);
        }
        unsafe fn drop_waker(data: *const ()) {
            // SAFETY: `data` is a leaked `Arc<Thread>`; dropping it here is
            // the one decrement that matches the one `into_raw`.
            drop(unsafe { Arc::from_raw(data.cast::<Thread>()) });
        }
        static VTABLE: RawWakerVTable =
            RawWakerVTable::new(clone_waker, wake, wake_by_ref, drop_waker);
        &VTABLE
    }

    let runner = Arc::new(thread::current());
    let raw = RawWaker::new(Arc::into_raw(runner).cast::<()>(), vtable());
    // SAFETY: `raw` was made from a leaked `Arc<Thread>` with this
    // module's vtable, which the waker now owns.
    let waker = unsafe { Waker::from_raw(raw) };
    let mut future = Box::pin(future);
    let mut context = TaskContext::from_waker(&waker);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(value) => return value,
            Poll::Pending => thread::park(),
        }
    }
}

/// A clock a test sets: the run reads it, the test moves it.
#[derive(Debug, Clone)]
pub struct FakeClock(Arc<AtomicU64>);

impl FakeClock {
    /// A clock standing at this many milliseconds since the epoch.
    pub fn at(ms: u64) -> Self {
        Self(Arc::new(AtomicU64::new(ms)))
    }

    /// Moves the clock.
    pub fn set(&self, ms: u64) {
        self.0.store(ms, Ordering::Relaxed);
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// One scripted turn of the fake provider.
#[derive(Debug, Clone)]
pub enum ScriptedTurn {
    /// The pieces the turn yields, in order, then the turn ends.
    Items(Vec<TurnItem>),
    /// The turn fails before its first piece.
    Fails(AdapterError),
    /// The turn yields these pieces, then fails: the model stopped
    /// answering in the middle.
    FailsAfter(Vec<TurnItem>, AdapterError),
    /// The turn pends until the cancel flag is set, then yields its
    /// pieces, then ends.
    UntilCancelled(Vec<TurnItem>),
}

/// A provider that hands out scripted turns, one per call of `turn`.
pub struct ScriptedProvider {
    turns: Mutex<vec::IntoIter<ScriptedTurn>>,
}

impl ScriptedProvider {
    /// A provider with these turns, handed out in order.
    pub fn new(turns: Vec<ScriptedTurn>) -> Self {
        Self {
            turns: Mutex::new(turns.into_iter()),
        }
    }
}

impl Provider for ScriptedProvider {
    fn turn(
        &self,
        _conversation: &[Message],
        _tools: &[ToolSpec],
        cancel: Cancel,
    ) -> BoxFut<'static, Result<Box<dyn Turn>, AdapterError>> {
        let next = self
            .turns
            .lock()
            .expect("no test holds the provider")
            .next();
        fn scripted(
            items: Vec<TurnItem>,
            fail: Option<AdapterError>,
            wait: Option<Cancel>,
        ) -> Box<dyn Turn> {
            let mut turn = std::collections::VecDeque::new();
            for item in items {
                turn.push_back(Ok(item));
            }
            if let Some(error) = fail {
                turn.push_back(Err(error));
            }
            Box::new(FakeTurn { items: turn, wait })
        }
        Box::pin(std::future::ready(match next {
            Some(ScriptedTurn::Items(items)) => Ok(scripted(items, None, None)),
            Some(ScriptedTurn::FailsAfter(items, error)) => Ok(scripted(items, Some(error), None)),
            Some(ScriptedTurn::UntilCancelled(items)) => Ok(scripted(items, None, Some(cancel))),
            Some(ScriptedTurn::Fails(error)) => Err(error),
            None => Err(AdapterError::new("the scripted provider has no turns left")),
        }))
    }
}

/// The turn a scripted provider hands out: the pieces, and the failure at
/// the end, if any, in the order they come.
struct FakeTurn {
    items: std::collections::VecDeque<Result<TurnItem, AdapterError>>,
    wait: Option<Cancel>,
}

impl Turn for FakeTurn {
    fn next(&mut self) -> BoxFut<'_, Option<Result<TurnItem, AdapterError>>> {
        let wait = self.wait.clone();
        let items = &mut self.items;
        Box::pin(poll_fn(move |_| {
            if let Some(cancel) = &wait
                && !cancel.is_cancelled()
            {
                return Poll::Pending;
            }
            Poll::Ready(items.pop_front())
        }))
    }
}

/// Tools that are already up: a fixed list, a fixed read-only set, and a
/// fixed outcome per run. Every call that ran is kept. A clone shares the
/// state, so a test can read what ran after the tools were handed over.
#[derive(Debug, Clone)]
pub struct FakeTools {
    tools: Vec<ToolSpec>,
    problems: Vec<String>,
    read_only: Vec<String>,
    outcome: ToolOutcome,
    ran: Arc<Mutex<Vec<CallRequest>>>,
}

impl FakeTools {
    /// Tools that are up, with no problems and a plain `ok` outcome.
    pub fn new(tools: Vec<ToolSpec>) -> Self {
        Self {
            tools,
            problems: Vec::new(),
            read_only: Vec::new(),
            outcome: ToolOutcome {
                output: "ok".to_owned(),
                error: None,
                duration_ms: 1,
                truncated: false,
            },
            ran: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Some tool sources that would not start.
    pub fn with_problems(mut self, problems: Vec<String>) -> Self {
        self.problems = problems;
        self
    }

    /// The tools that are read-only, by name.
    pub fn with_read_only(mut self, names: &[&str]) -> Self {
        self.read_only = names.iter().map(|name| (*name).to_owned()).collect();
        self
    }

    /// The outcome every run hands back.
    pub fn with_outcome(mut self, outcome: ToolOutcome) -> Self {
        self.outcome = outcome;
        self
    }

    /// Every call that ran, in the order they ran.
    pub fn ran(&self) -> Vec<CallRequest> {
        self.ran.lock().expect("no test holds the tools").clone()
    }
}

impl Tools for FakeTools {
    fn ready(&self) -> BoxFut<'static, ToolsReady> {
        Box::pin(std::future::ready(ToolsReady {
            tools: self.tools.clone(),
            problems: self.problems.clone(),
        }))
    }

    fn read_only(&self, name: &str) -> bool {
        self.read_only.iter().any(|one| one == name)
    }

    fn run(&self, request: &CallRequest, _cancel: Cancel) -> BoxFut<'static, ToolOutcome> {
        self.ran
            .lock()
            .expect("no test holds the tools")
            .push(request.clone());
        Box::pin(std::future::ready(self.outcome.clone()))
    }
}

/// A policy that answers from a table, and records what it was asked. A
/// call whose tool has no rule reads as none: the run then applies its
/// built-in default, which this fake does not second-guess.
pub struct FakePolicy {
    table: HashMap<String, Decision>,
    asked: Mutex<Vec<CallRequest>>,
}

impl FakePolicy {
    /// A policy with an empty table.
    pub fn new() -> Self {
        Self {
            table: HashMap::new(),
            asked: Mutex::new(Vec::new()),
        }
    }

    /// One rule: this tool gets this decision.
    pub fn with_rule(mut self, tool: &str, decision: Decision) -> Self {
        self.table.insert(tool.to_owned(), decision);
        self
    }

    /// Every call the policy was asked about, in order.
    pub fn asked(&self) -> Vec<CallRequest> {
        self.asked.lock().expect("no test holds the policy").clone()
    }
}

impl Default for FakePolicy {
    fn default() -> Self {
        Self::new()
    }
}

impl Policy for FakePolicy {
    fn decide(&self, request: &CallRequest, _read_only: bool) -> BoxFut<'static, Option<Decision>> {
        self.asked
            .lock()
            .expect("no test holds the policy")
            .push(request.clone());
        Box::pin(std::future::ready(self.table.get(&request.tool).cloned()))
    }
}

/// An asker that answers from a script, or fails. A clone shares the
/// state, so a test can read what it was asked after it was handed over.
#[derive(Debug, Clone)]
pub struct FakeAsk {
    answers: Arc<Mutex<VecDeque<Answer>>>,
    fail: Option<String>,
    asked: Arc<Mutex<Vec<AskQuestion>>>,
}

impl FakeAsk {
    /// An asker that answers allow, every time.
    pub fn allowing() -> Self {
        Self::answers(vec![Answer::Allow])
    }

    /// An asker that answers deny, every time.
    pub fn denying() -> Self {
        Self::answers(vec![Answer::Deny])
    }

    /// An asker that answers in this order; the last answer repeats.
    pub fn answers(answers: Vec<Answer>) -> Self {
        Self {
            answers: Arc::new(Mutex::new(answers.into_iter().collect())),
            fail: None,
            asked: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// An asker that fails with this text: the run treats that as a deny.
    pub fn failing(message: impl Into<String>) -> Self {
        Self {
            answers: Arc::new(Mutex::new(VecDeque::new())),
            fail: Some(message.into()),
            asked: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Every question the asker was handed, in order.
    pub fn asked(&self) -> Vec<AskQuestion> {
        self.asked.lock().expect("no test holds the asker").clone()
    }
}

impl Ask for FakeAsk {
    fn ask(&self, question: &AskQuestion) -> BoxFut<'static, Result<Answer, AdapterError>> {
        self.asked
            .lock()
            .expect("no test holds the asker")
            .push(question.clone());
        if let Some(message) = &self.fail {
            return Box::pin(std::future::ready(Err(AdapterError::new(message.clone()))));
        }
        let mut answers = self.answers.lock().expect("no test holds the asker");
        let answer = match answers.len() {
            0 => Answer::Allow,
            1 => answers.front().copied().expect("one answer is held"),
            _ => answers.pop_front().expect("more than one answer is held"),
        };
        Box::pin(std::future::ready(Ok(answer)))
    }
}

/// What a hooks fake was asked: the moment, and the call of the two tool
/// moments.
type HooksAsked = Vec<(Moment, Option<CallRequest>)>;

/// A hooks fake that records what it was asked, and answers from a table
/// of scripted outcomes. A clone shares the state, so a test can read what
/// the hooks were asked after they were handed over.
#[derive(Debug, Clone)]
pub struct FakeHooks {
    outcomes: HashMap<Moment, Vec<HookOutcome>>,
    asked: Arc<Mutex<HooksAsked>>,
}

impl FakeHooks {
    /// Hooks with nothing scripted: every moment comes back empty.
    pub fn new() -> Self {
        Self {
            outcomes: HashMap::new(),
            asked: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// What the hooks hand back at this moment.
    pub fn with_outcomes(mut self, moment: Moment, outcomes: Vec<HookOutcome>) -> Self {
        self.outcomes.insert(moment, outcomes);
        self
    }

    /// Every moment the hooks were asked about, with the call of the two
    /// tool moments, in order.
    pub fn asked(&self) -> HooksAsked {
        self.asked.lock().expect("no test holds the hooks").clone()
    }
}

impl Default for FakeHooks {
    fn default() -> Self {
        Self::new()
    }
}

impl Hooks for FakeHooks {
    fn run(&self, moment: Moment, call: Option<&CallRequest>) -> BoxFut<'static, Vec<HookOutcome>> {
        self.asked
            .lock()
            .expect("no test holds the hooks")
            .push((moment, call.cloned()));
        let scripted = self.outcomes.get(&moment).cloned().unwrap_or_default();
        Box::pin(std::future::ready(scripted))
    }
}

/// An instructions fake: a fixed system text, or none.
pub struct FakeInstructions(Option<String>);

impl FakeInstructions {
    /// No system text.
    pub fn none() -> Self {
        Self(None)
    }

    /// This system text, every time.
    pub fn text(text: impl Into<String>) -> Self {
        Self(Some(text.into()))
    }
}

impl Instructions for FakeInstructions {
    fn system_text(&self) -> BoxFut<'static, Option<String>> {
        Box::pin(std::future::ready(self.0.clone()))
    }
}

/// A store that keeps events in memory, and can fail from a chosen save
/// on. A clone shares the state, so a test can read what a run saved after
/// the store was handed over.
#[derive(Debug, Clone, Default)]
pub struct FakeStore {
    events: Arc<Mutex<Vec<Event>>>,
    saves: Arc<AtomicU64>,
    fail_from: Option<u64>,
    journal: Option<Journal>,
}

impl FakeStore {
    /// A store that saves everything.
    pub fn new() -> Self {
        Self {
            events: Arc::new(Mutex::new(Vec::new())),
            saves: Arc::new(AtomicU64::new(0)),
            fail_from: None,
            journal: None,
        }
    }

    /// The store fails from this save on, counting from 1.
    pub fn failing_from(self, ordinal: u64) -> Self {
        Self {
            fail_from: Some(ordinal),
            ..self
        }
    }

    /// The store records each saved event in this journal, as
    /// `store <seq>`, the moment it is saved.
    pub fn with_journal(self, journal: Journal) -> Self {
        Self {
            journal: Some(journal),
            ..self
        }
    }

    /// Every event that was saved, in the order they were saved.
    pub fn events(&self) -> Vec<Event> {
        self.events.lock().expect("no test holds the store").clone()
    }
}

impl Store for FakeStore {
    fn save(&self, event: &Event) -> BoxFut<'static, Result<(), AdapterError>> {
        let ordinal = self.saves.fetch_add(1, Ordering::Relaxed) + 1;
        if self.fail_from == Some(ordinal) {
            return Box::pin(std::future::ready(Err(AdapterError::new(format!(
                "the store could not write event {ordinal}"
            )))));
        }
        self.events
            .lock()
            .expect("no test holds the store")
            .push(event.clone());
        if let Some(journal) = &self.journal {
            journal.record(format!("store {}", event.seq()));
        }
        Box::pin(std::future::ready(Ok(())))
    }

    fn lines(&self, run: &str) -> BoxFut<'static, Result<Vec<String>, AdapterError>> {
        let lines = self
            .events
            .lock()
            .expect("no test holds the store")
            .iter()
            .filter(|event| event.run() == run)
            .map(|event| event.to_line().expect("a stored event writes back"))
            .collect::<Vec<_>>();
        Box::pin(std::future::ready(Ok(lines)))
    }
}

/// A sink that records every event it took, and can wait, or fail from a
/// chosen event on. A clone shares the state, so a test can read what a
/// run sank after the sink was handed over.
#[derive(Debug, Clone)]
pub struct RecordingSink {
    name: Arc<str>,
    events: Arc<Mutex<Vec<Event>>>,
    takes: Arc<AtomicU64>,
    fail_from: Option<u64>,
    gate: Option<Arc<AtomicBool>>,
    journal: Option<Journal>,
}

impl RecordingSink {
    /// A sink under this name that takes everything at once.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into().into(),
            events: Arc::new(Mutex::new(Vec::new())),
            takes: Arc::new(AtomicU64::new(0)),
            fail_from: None,
            gate: None,
            journal: None,
        }
    }

    /// The sink fails from this event on, counting from 1.
    pub fn failing_from(self, ordinal: u64) -> Self {
        Self {
            fail_from: Some(ordinal),
            ..self
        }
    }

    /// The sink does not finish taking an event until this flag is set.
    pub fn waiting_for(mut self, gate: Arc<AtomicBool>) -> Self {
        self.gate = Some(gate);
        self
    }

    /// The sink records each event it finished taking in this journal, as
    /// `<name> <seq>`.
    pub fn with_journal(self, journal: Journal) -> Self {
        Self {
            journal: Some(journal),
            ..self
        }
    }

    /// Every event the sink finished taking, in the order it took them.
    pub fn events(&self) -> Vec<Event> {
        self.events.lock().expect("no test holds the sink").clone()
    }
}

impl EventSink for RecordingSink {
    fn sink(&self, event: &Event) -> BoxFut<'static, Result<(), AdapterError>> {
        let ordinal = self.takes.fetch_add(1, Ordering::Relaxed) + 1;
        if self.fail_from == Some(ordinal) {
            return Box::pin(std::future::ready(Err(AdapterError::new(format!(
                "sink {} could not take event {ordinal}",
                self.name
            )))));
        }
        let name = self.name.to_owned();
        let events = Arc::clone(&self.events);
        let journal = self.journal.clone();
        let gate = self.gate.clone();
        let mut owned = Some(event.clone());
        Box::pin(poll_fn(move |_| {
            if let Some(gate) = &gate
                && !gate.load(Ordering::Relaxed)
            {
                return Poll::Pending;
            }
            let Some(owned) = owned.take() else {
                // Polled again after it finished: nothing is left to take.
                return Poll::Ready(Ok(()));
            };
            let seq = owned.seq();
            events.lock().expect("no test holds the sink").push(owned);
            if let Some(journal) = &journal {
                journal.record(format!("{name} {seq}"));
            }
            Poll::Ready(Ok(()))
        }))
    }
}
