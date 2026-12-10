//! The traits of the adapters, and the plain data they hand across.
//!
//! Every adapter is handed in as a trait object (`dyn Provider`), no method
//! is generic, and every wait returns a boxed future, so this crate needs
//! no `async-trait` crate and no runtime: whoever runs a run supplies the
//! executor. Everything is `Send`, so a host can move a run between
//! threads. This file holds only traits and plain data; no file in this
//! crate does I/O.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::conversation::Message;
use crate::event::{AllowedBy, Answer, Event, Rule};

/// A future that any executor can run.
pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What an adapter says went wrong. The core needs only its text: it goes,
/// masked like any other text, into an `error` event or a tool result.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct AdapterError {
    /// What went wrong.
    pub message: String,
}

impl AdapterError {
    /// One adapter error with this text.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// A flag the host can set from anywhere: the run looks at it before each
/// step, and every adapter that can wait long gets a clone of it.
#[derive(Debug, Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    /// A cancel flag that is not set.
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    /// Sets the flag.
    pub fn cancel(&self) {
        // The default order: a host may set the flag and then release some
        // other latch, and the run must see the two in that order.
        self.0.store(true, Ordering::SeqCst);
    }

    /// Whether the flag is set.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// The clock a run is handed: the core reads no clock of its own, so a test
/// gets the same events every time.
pub trait Clock: Send + Sync {
    /// Now, in milliseconds since the epoch.
    fn now_ms(&self) -> u64;
}

/// A tool this run has, as the model is told of it.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSpec {
    /// The tool's name, as the model spells it in a call.
    pub name: String,
    /// One line on what the tool does.
    pub description: String,
    /// The tool's arguments, as one JSON schema object.
    pub schema: serde_json::Value,
    /// Whether the tool changes nothing it works on. The policy sees this
    /// flag: when no rule matches, a read-only tool is allowed and every
    /// other tool asks.
    pub read_only: bool,
}

/// A tool call the model asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallRequest {
    /// The call's id: the id the model gave, or one the run made up.
    pub call: String,
    /// The tool the model asked for.
    pub tool: String,
    /// The arguments the model gave the tool, as an object.
    pub arguments: serde_json::Map<String, serde_json::Value>,
}

/// One piece of a turn, as the provider hands it over.
#[derive(Debug, Clone, PartialEq)]
pub enum TurnItem {
    /// A piece of the model's text.
    Text {
        /// The piece itself.
        text: String,
    },
    /// The model asked for a tool call.
    ToolCall(CallRequest),
    /// The turn's token figures, whenever the provider reports them. The
    /// cost is the provider's to know; the core carries it as it came.
    Usage {
        /// The tokens the turn took in.
        input: u64,
        /// The tokens the turn wrote.
        output: u64,
        /// The two together.
        total: u64,
        /// What the turn cost, in millionths of a dollar, or none when the
        /// provider knows no price.
        cost_micros: Option<u64>,
    },
}

/// What the policy says about one tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// The call may run, and what allowed it: a rule's number, the
    /// built-in default, or a person's earlier answer.
    Allow {
        /// What allowed the call.
        allowed_by: AllowedBy,
    },
    /// The rule that asks wants a person's answer.
    Ask {
        /// The rule that asked: its number, or the built-in default.
        rule: Rule,
    },
    /// The call may not run.
    Deny {
        /// Why the call was stopped.
        reason: String,
    },
}

/// A question for the person: the call that needs an answer, and the rule
/// that asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskQuestion {
    /// The call the question is about.
    pub request: CallRequest,
    /// The rule that asked: its number, counting from 1, or the word
    /// `default` when no rule matched.
    pub rule: Rule,
}

/// The four moments a run asks the hooks about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Moment {
    /// Right after `run.started`.
    RunStarted,
    /// After the policy allowed a call, before the tool runs.
    BeforeTool,
    /// After `tool.result`.
    AfterTool,
    /// Before `run.completed`.
    RunFinished,
}

impl Moment {
    /// The moment as the `hook.ran` event spells it.
    pub fn event_text(&self) -> &'static str {
        match self {
            Self::RunStarted => "run-started",
            Self::BeforeTool => "before-tool",
            Self::AfterTool => "after-tool",
            Self::RunFinished => "run-finished",
        }
    }
}

/// What one hook did at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookOutcome {
    /// The hook's command, as the event spells it.
    pub hook: String,
    /// Whether the hook blocked the action.
    pub blocked: bool,
    /// What the hook said went wrong, or none. A hook that fails lets the
    /// action through; only a block stops it.
    pub error: Option<String>,
    /// How long the hook ran, in milliseconds.
    pub duration_ms: u64,
}

/// What one tool run came to, as the `tool.result` event needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutcome {
    /// What the tool wrote.
    pub output: String,
    /// What the tool said went wrong, or none.
    pub error: Option<String>,
    /// How long the tool ran, in milliseconds.
    pub duration_ms: u64,
    /// Whether a cap cut the output short.
    pub truncated: bool,
}

/// What the tools handed back when they got ready.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolsReady {
    /// The tools this run has.
    pub tools: Vec<ToolSpec>,
    /// One text per tool source that would not start. The run goes on with
    /// the tools that did come up.
    pub problems: Vec<String>,
}

/// Talks to the model.
pub trait Provider: Send + Sync {
    /// Streams the model's next turn. The cancel flag is handed over
    /// because a turn can wait long.
    ///
    /// # Errors
    /// When the model cannot be asked at all. A failure in the middle of a
    /// turn comes out of [`Turn::next`] instead.
    fn turn(
        &self,
        conversation: &[Message],
        tools: &[ToolSpec],
        cancel: Cancel,
    ) -> BoxFut<'static, Result<Box<dyn Turn>, AdapterError>>;
}

/// One turn, one piece at a time.
pub trait Turn: Send {
    /// The next piece of the turn, or none when the turn is whole.
    ///
    /// # Errors
    /// When the model stops answering mid-turn.
    fn next(&mut self) -> BoxFut<'_, Option<Result<TurnItem, AdapterError>>>;
}

/// The tools of a run.
pub trait Tools: Send + Sync {
    /// Gets ready: the tools this run has, and any tool source that would
    /// not start.
    fn ready(&self) -> BoxFut<'static, ToolsReady>;

    /// Whether the tool is read-only.
    fn read_only(&self, name: &str) -> bool;

    /// Runs one tool call. The cancel flag is handed over because a tool
    /// can wait long; the time limit is the adapter's to keep.
    fn run(&self, request: &CallRequest, cancel: Cancel) -> BoxFut<'static, ToolOutcome>;
}

/// Answers allow, ask or deny for a tool call.
pub trait Policy: Send + Sync {
    /// What a rule says about the call, or none when no rule matches: the
    /// run then applies its built-in default, which allows a read-only
    /// tool and asks about every other.
    fn decide(&self, request: &CallRequest, read_only: bool) -> BoxFut<'static, Option<Decision>>;
}

/// Answers a question while a person is there.
pub trait Ask: Send + Sync {
    /// Asks the person.
    ///
    /// # Errors
    /// When nobody answers: the run treats that as a deny.
    fn ask(&self, question: &AskQuestion) -> BoxFut<'static, Result<Answer, AdapterError>>;
}

/// Runs the user's scripts at the fixed moments. A hook can only block.
pub trait Hooks: Send + Sync {
    /// Runs every hook of the moment, in the adapter's own order. The call
    /// is handed over at the two tool moments. The cancel flag is handed
    /// over because a hook can wait long; the time limit is the adapter's
    /// to keep.
    fn run(
        &self,
        moment: Moment,
        call: Option<&CallRequest>,
        cancel: Cancel,
    ) -> BoxFut<'static, Vec<HookOutcome>>;
}

/// Gives the text that goes in front of the prompt.
pub trait Instructions: Send + Sync {
    /// The system text, or none when there is none.
    fn system_text(&self) -> BoxFut<'static, Option<String>>;
}

/// May replace the conversation right before the model is asked. What it
/// hands back is what the model gets; what is stored stays as it was.
pub trait Context: Send + Sync {
    /// The conversation the model gets.
    fn prepare(&self, conversation: &[Message]) -> BoxFut<'static, Vec<Message>>;
}

/// Saves every event, and reads a run back.
pub trait Store: Send + Sync {
    /// Saves one event. A store that cannot write stops the run: the audit
    /// is a requirement.
    ///
    /// # Errors
    /// When the event could not be saved.
    fn save(&self, event: &Event) -> BoxFut<'static, Result<(), AdapterError>>;

    /// The lines of a run, for reading it back.
    ///
    /// # Errors
    /// When the run's events could not be read.
    fn lines(&self, run: &str) -> BoxFut<'static, Result<Vec<String>, AdapterError>>;
}

/// Where events go, besides the store. A sink that cannot take an event
/// stops the run, the same as the store.
pub trait EventSink: Send + Sync {
    /// Takes one event. The next step waits until every sink has taken it.
    ///
    /// # Errors
    /// When the event could not be taken.
    fn sink(&self, event: &Event) -> BoxFut<'static, Result<(), AdapterError>>;
}

#[cfg(test)]
mod tests {
    use crate::adapter::*;
    use crate::conversation::{Message, Role};
    use crate::event::{Answer, Event, Kind, Rule, RunStarted};
    use crate::fakes::{
        FakeAsk, FakeClock, FakeHooks, FakeInstructions, FakePolicy, FakeStore, FakeTools,
        RecordingSink, ScriptedProvider, ScriptedTurn, block_on,
    };
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context as TaskContext, Poll};

    /// A future that is not ready at once: it pends on its first poll,
    /// waking the runner, and is ready on its next.
    struct NotReadyAtOnce {
        polled: Arc<AtomicBool>,
    }

    impl NotReadyAtOnce {
        fn new() -> Self {
            Self {
                polled: Arc::new(AtomicBool::new(false)),
            }
        }
    }

    impl Future for NotReadyAtOnce {
        type Output = u32;

        fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<u32> {
            if self.polled.swap(true, Ordering::Relaxed) {
                Poll::Ready(7)
            } else {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        }
    }

    /// The poll loop runs a future that is not ready at once and returns
    /// its value.
    #[test]
    fn the_poll_loop_runs_a_future_that_is_not_ready_at_once() {
        assert_eq!(block_on(NotReadyAtOnce::new()), 7);
    }

    /// Every adapter the host hands in, as the trait objects the core
    /// takes.
    struct Host {
        provider: Box<dyn Provider>,
        tools: Box<dyn Tools>,
        policy: Box<dyn Policy>,
        ask: Box<dyn Ask>,
        hooks: Box<dyn Hooks>,
        instructions: Box<dyn Instructions>,
        context: Box<dyn Context>,
        store: Box<dyn Store>,
        sink: Box<dyn EventSink>,
        clock: Box<dyn Clock>,
    }

    /// A context that changes nothing, for this test alone.
    struct PassthroughContext;

    impl Context for PassthroughContext {
        fn prepare(&self, conversation: &[Message]) -> BoxFut<'static, Vec<Message>> {
            Box::pin(std::future::ready(conversation.to_vec()))
        }
    }

    fn a_tool_spec() -> ToolSpec {
        ToolSpec {
            name: "shell".to_owned(),
            description: "Run a shell command.".to_owned(),
            schema: serde_json::json!({ "type": "object" }),
            read_only: false,
        }
    }

    fn a_call() -> CallRequest {
        CallRequest {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            arguments: [("command".to_owned(), serde_json::json!("ls"))]
                .into_iter()
                .collect(),
        }
    }

    fn an_event() -> Event {
        Event::new(
            "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b",
            1,
            1_765_300_000_123,
            Kind::RunStarted(RunStarted {
                cwd: "/home/me/app".to_owned(),
                model: "qwen3:8b".to_owned(),
                resumed: None,
            }),
        )
    }

    /// Each of the traits is used as `dyn Trait`, and one call of every
    /// method goes through the poll loop.
    #[test]
    fn every_trait_is_used_as_a_trait_object() {
        let host = Host {
            provider: Box::new(ScriptedProvider::new(vec![ScriptedTurn::Items(vec![
                TurnItem::Text {
                    text: "All ".to_owned(),
                },
            ])])),
            tools: Box::new(FakeTools::new(vec![a_tool_spec()])),
            policy: Box::new(FakePolicy::new()),
            ask: Box::new(FakeAsk::allowing()),
            hooks: Box::new(FakeHooks::new()),
            instructions: Box::new(FakeInstructions::none()),
            context: Box::new(PassthroughContext),
            store: Box::new(FakeStore::new()),
            sink: Box::new(RecordingSink::new("stdout")),
            clock: Box::new(FakeClock::at(1_765_300_000_000)),
        };

        let cancel = Cancel::new();
        let mut turn = block_on(host.provider.turn(&[], &[a_tool_spec()], cancel.clone()))
            .expect("the provider gave a turn");
        assert_eq!(
            block_on(turn.next()),
            Some(Ok(TurnItem::Text {
                text: "All ".to_owned()
            }))
        );
        assert_eq!(block_on(turn.next()), None);

        let ready = block_on(host.tools.ready());
        assert_eq!(ready.tools.len(), 1);
        assert!(ready.problems.is_empty());
        assert!(!host.tools.read_only("shell"));
        let outcome = block_on(host.tools.run(&a_call(), cancel.clone()));
        assert_eq!(outcome.output, "ok");
        assert_eq!(
            block_on(host.policy.decide(&a_call(), false)),
            None,
            "no rule matched"
        );
        assert_eq!(
            block_on(host.ask.ask(&AskQuestion {
                request: a_call(),
                rule: Rule::Default,
            }))
            .expect("the asker answered"),
            Answer::Allow
        );
        assert!(
            block_on(host.hooks.run(Moment::RunStarted, None, Cancel::new())).is_empty(),
            "no hooks are scripted"
        );
        assert_eq!(block_on(host.instructions.system_text()), None);
        assert_eq!(block_on(host.context.prepare(&[])), Vec::<Message>::new());
        block_on(host.store.save(&an_event())).expect("the store saved");
        assert_eq!(block_on(host.store.lines("no such run")), Ok(Vec::new()));
        block_on(host.sink.sink(&an_event())).expect("the sink took the event");
        assert_eq!(host.clock.now_ms(), 1_765_300_000_000);
    }

    /// A message with a tool role, so the role set is exercised where the
    /// adapters hand conversations across.
    #[test]
    fn a_conversation_holds_every_role() {
        let conversation = vec![
            Message {
                role: Role::System,
                parts: vec![],
            },
            Message {
                role: Role::User,
                parts: vec![],
            },
            Message {
                role: Role::Assistant,
                parts: vec![],
            },
            Message {
                role: Role::Tool,
                parts: vec![],
            },
        ];
        let context = PassthroughContext;
        assert_eq!(block_on(context.prepare(&conversation)), conversation);
    }
}
