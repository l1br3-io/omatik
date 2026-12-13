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
use std::task::{Context as TaskContext, Poll, Waker};
use std::thread;
use std::vec;

use crate::adapter::{
    AdapterError, Ask, AskQuestion, BoxFut, CallRequest, Cancel, Clock, Decision, EventSink,
    HookOutcome, Hooks, Instructions, Moment, Policy, Provider, Store, ToolOutcome, ToolSpec,
    Tools, ToolsReady, Turn, TurnItem,
};
use crate::conversation::Message;
use crate::event::{Answer, Event, Kind};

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

/// Runs one future to its end, with no runtime: when the future is not
/// ready, the poll loop sleeps a tick and polls again, so a double that
/// pends on a flag is re-polled until another thread moves the flag. Test
/// support only; a host that runs real runs supplies a real executor.
pub fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = Box::pin(future);
    let waker = Waker::noop();
    let mut context = TaskContext::from_waker(waker);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(value) => return value,
            Poll::Pending => thread::sleep(std::time::Duration::from_millis(1)),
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
    /// The provider sets the cancel flag itself with the handle it was
    /// given when it is asked, yields these pieces, then fails: the
    /// error that comes back is the cancel the provider answered with.
    /// No thread and no timing: the run loop checks the flag before each
    /// turn, so the flag is clear at that check and set when the error
    /// comes back.
    ///
    /// A test takes this one rather than `UntilCancelled` when the flag
    /// need not be set from outside the run: there a thread of the test
    /// sets it while the run waits, and here no thread is needed. It
    /// takes it rather than `CancelsAndRefuses` when the cancel lands
    /// inside the stream, after the turn was handed out, and
    /// `CancelsAndRefuses` when it lands at the call of the provider
    /// itself.
    CancelsThen(Vec<TurnItem>, AdapterError),
    /// The provider sets the cancel flag itself with the handle it was
    /// given when it is asked, and then refuses the turn: the error
    /// comes back from the ask of the provider itself, before any
    /// piece of the stream. This is the arm at the provider call, which
    /// the arms in the stream cannot cover.
    CancelsAndRefuses(AdapterError),
}

/// A provider that hands out scripted turns, one per call of `turn`, and
/// records the conversations it was asked with. A clone shares the state,
/// so a test can read what the run asked after the provider was handed
/// over.
#[derive(Debug, Clone)]
pub struct ScriptedProvider {
    turns: Arc<Mutex<vec::IntoIter<ScriptedTurn>>>,
    asked: Arc<Mutex<Vec<Vec<Message>>>>,
}

impl ScriptedProvider {
    /// A provider with these turns, handed out in order.
    pub fn new(turns: Vec<ScriptedTurn>) -> Self {
        Self {
            turns: Arc::new(Mutex::new(turns.into_iter())),
            asked: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Every conversation the provider was asked with, in order.
    pub fn asked_with(&self) -> Vec<Vec<Message>> {
        self.asked
            .lock()
            .expect("no test holds the provider")
            .clone()
    }
}

impl Provider for ScriptedProvider {
    fn turn(
        &self,
        conversation: &[Message],
        _tools: &[ToolSpec],
        cancel: Cancel,
    ) -> BoxFut<'static, Result<Box<dyn Turn>, AdapterError>> {
        self.asked
            .lock()
            .expect("no test holds the provider")
            .push(conversation.to_vec());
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
            Some(ScriptedTurn::CancelsThen(items, error)) => {
                cancel.cancel();
                Ok(scripted(items, Some(error), None))
            }
            Some(ScriptedTurn::CancelsAndRefuses(error)) => {
                cancel.cancel();
                Err(error)
            }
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
    /// The flag the fake sets when it is asked to decide. The run hands
    /// no flag to a policy, so a test hands one over itself.
    cancel_on_decide: Option<Cancel>,
    asked: Mutex<Vec<CallRequest>>,
}

impl FakePolicy {
    /// A policy with an empty table.
    pub fn new() -> Self {
        Self {
            table: HashMap::new(),
            cancel_on_decide: None,
            asked: Mutex::new(Vec::new()),
        }
    }

    /// One rule: this tool gets this decision.
    pub fn with_rule(mut self, tool: &str, decision: Decision) -> Self {
        self.table.insert(tool.to_owned(), decision);
        self
    }

    /// Asked to decide, the fake sets this flag, then answers from its
    /// table as before.
    pub fn with_cancel_on_decide(mut self, cancel: Cancel) -> Self {
        self.cancel_on_decide = Some(cancel);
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
        if let Some(cancel) = &self.cancel_on_decide {
            cancel.cancel();
        }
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
    cancel_at: Option<Moment>,
    asked: Arc<Mutex<HooksAsked>>,
}

impl FakeHooks {
    /// Hooks with nothing scripted: every moment comes back empty.
    pub fn new() -> Self {
        Self {
            outcomes: HashMap::new(),
            cancel_at: None,
            asked: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// What the hooks hand back at this moment.
    pub fn with_outcomes(mut self, moment: Moment, outcomes: Vec<HookOutcome>) -> Self {
        self.outcomes.insert(moment, outcomes);
        self
    }

    /// Asked at this moment, the fake sets the flag it was handed, then
    /// answers from its table as before.
    pub fn with_cancel_at(mut self, moment: Moment) -> Self {
        self.cancel_at = Some(moment);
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
    fn run(
        &self,
        moment: Moment,
        call: Option<&CallRequest>,
        cancel: Cancel,
    ) -> BoxFut<'static, Vec<HookOutcome>> {
        self.asked
            .lock()
            .expect("no test holds the hooks")
            .push((moment, call.cloned()));
        if self.cancel_at == Some(moment) {
            cancel.cancel();
        }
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
/// on, or fail one chosen save. A clone shares the state, so a test can
/// read what a run saved after the store was handed over.
#[derive(Debug, Clone, Default)]
pub struct FakeStore {
    events: Arc<Mutex<Vec<Event>>>,
    saves: Arc<AtomicU64>,
    fail_from: Option<u64>,
    fail_on: Option<u64>,
    journal: Option<Journal>,
}

impl FakeStore {
    /// A store that saves everything.
    pub fn new() -> Self {
        Self {
            events: Arc::new(Mutex::new(Vec::new())),
            saves: Arc::new(AtomicU64::new(0)),
            fail_from: None,
            fail_on: None,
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

    /// The store fails this one save, counting from 1, and saves again
    /// from the next one on.
    pub fn failing_on(self, ordinal: u64) -> Self {
        Self {
            fail_on: Some(ordinal),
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
        if self.fail_on == Some(ordinal) || self.fail_from.is_some_and(|from| ordinal >= from) {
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
/// chosen event on, or fail one chosen event. A clone shares the state,
/// so a test can read what a run sank after the sink was handed over.
#[derive(Debug, Clone)]
pub struct RecordingSink {
    name: Arc<str>,
    events: Arc<Mutex<Vec<Event>>>,
    takes: Arc<AtomicU64>,
    fail_from: Option<u64>,
    fail_on: Option<u64>,
    /// The first event of a kind this sink refuses.
    refuse: Option<Refusal>,
    gate: Option<Arc<AtomicBool>>,
    journal: Option<Journal>,
}

/// The first event of a kind a sink refuses: the label names the event
/// in the refusal, and the flag says the refusal has been spent.
#[derive(Debug, Clone)]
struct Refusal {
    spent: Arc<AtomicBool>,
    label: &'static str,
    of_kind: fn(&Kind) -> bool,
}

impl RecordingSink {
    /// A sink under this name that takes everything at once.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into().into(),
            events: Arc::new(Mutex::new(Vec::new())),
            takes: Arc::new(AtomicU64::new(0)),
            fail_from: None,
            fail_on: None,
            refuse: None,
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

    /// The sink fails this one event, counting from 1, and takes again
    /// from the next one on.
    pub fn failing_on(self, ordinal: u64) -> Self {
        Self {
            fail_on: Some(ordinal),
            ..self
        }
    }

    /// The sink refuses the first event of this kind it is handed — the
    /// label names it in the refusal — and takes again from the next one
    /// on. Refusal by kind, not by the count of takes: an event added to
    /// the run cannot move the refusal onto another event.
    pub fn refusing_first_of(mut self, label: &'static str, of_kind: fn(&Kind) -> bool) -> Self {
        self.refuse = Some(Refusal {
            spent: Arc::new(AtomicBool::new(false)),
            label,
            of_kind,
        });
        self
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
        if self.fail_on == Some(ordinal) || self.fail_from.is_some_and(|from| ordinal >= from) {
            return Box::pin(std::future::ready(Err(AdapterError::new(format!(
                "sink {} could not take event {ordinal}",
                self.name
            )))));
        }
        if let Some(refusal) = &self.refuse
            && (refusal.of_kind)(event.kind())
            && !refusal.spent.swap(true, Ordering::Relaxed)
        {
            return Box::pin(std::future::ready(Err(AdapterError::new(format!(
                "sink {} could not take the {}",
                self.name, refusal.label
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Kind, RunStarted};

    fn an_event(seq: u64) -> Event {
        Event::new(
            "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b",
            seq,
            1_765_300_000_000,
            Kind::RunStarted(RunStarted {
                cwd: "/home/me/app".to_owned(),
                model: "qwen3:8b".to_owned(),
                resumed: None,
            }),
        )
    }

    /// The store's `failing_from` fails from that save on: the saves
    /// before it go through, and every save from it on fails.
    #[test]
    fn a_failing_store_fails_from_that_save_on() {
        let store = FakeStore::new().failing_from(3);
        block_on(store.save(&an_event(1))).expect("save 1 went through");
        block_on(store.save(&an_event(2))).expect("save 2 went through");
        assert!(block_on(store.save(&an_event(3))).is_err(), "save 3 failed");
        assert!(block_on(store.save(&an_event(4))).is_err(), "save 4 failed");
        assert_eq!(store.events().len(), 2, "the saves before it are stored");
    }

    /// The store's `failing_on` fails that one save only.
    #[test]
    fn a_failing_on_store_fails_that_one_save() {
        let store = FakeStore::new().failing_on(3);
        block_on(store.save(&an_event(1))).expect("save 1 went through");
        block_on(store.save(&an_event(2))).expect("save 2 went through");
        assert!(block_on(store.save(&an_event(3))).is_err(), "save 3 failed");
        block_on(store.save(&an_event(4))).expect("save 4 went through");
        assert_eq!(store.events().len(), 3, "the failed save is the only gap");
    }

    /// The sink's `failing_from` fails from that take on.
    #[test]
    fn a_failing_sink_fails_from_that_take_on() {
        let sink = RecordingSink::new("stdout").failing_from(3);
        block_on(sink.sink(&an_event(1))).expect("take 1 went through");
        block_on(sink.sink(&an_event(2))).expect("take 2 went through");
        assert!(block_on(sink.sink(&an_event(3))).is_err(), "take 3 failed");
        assert!(block_on(sink.sink(&an_event(4))).is_err(), "take 4 failed");
        assert_eq!(sink.events().len(), 2, "the takes before it are kept");
    }

    /// The sink's `failing_on` fails that one take only.
    #[test]
    fn a_failing_on_sink_fails_that_one_take() {
        let sink = RecordingSink::new("stdout").failing_on(3);
        block_on(sink.sink(&an_event(1))).expect("take 1 went through");
        block_on(sink.sink(&an_event(2))).expect("take 2 went through");
        assert!(block_on(sink.sink(&an_event(3))).is_err(), "take 3 failed");
        block_on(sink.sink(&an_event(4))).expect("take 4 went through");
        assert_eq!(sink.events().len(), 3, "the failed take is the only gap");
    }
}
