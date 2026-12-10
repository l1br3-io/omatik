//! The order of a run: what a host hands in, the steps in their fixed
//! order, and what a run hands back.
//!
//! The loop reads no clock, no random source and no environment: the clock
//! and the run's id come in with the request, and every effect goes
//! through an adapter. One function per step of the spec's order.

use crate::adapter::{
    AdapterError, Ask, AskQuestion, CallRequest, Cancel, Clock, Context, Decision, EventSink,
    HookOutcome, Hooks, Instructions, Moment, Policy, Provider, Store, ToolOutcome, ToolSpec,
    Tools, TurnItem,
};
use crate::conversation::{Message, Part, Role};
use crate::event::{
    AllowedBy, Answer, DeniedBy, ErrorEvent, Event, HookRan, Kind, MessageCompleted, MessageDelta,
    PermissionAnswered, PermissionAsked, Prompt, Role as PromptRole, Rule, RunCompleted,
    RunStarted, RunStatus, ToolCall, ToolDenied, ToolResult, Usage,
};
use crate::secrets::Secrets;

/// The id of a run: 16 bytes written as 32 hex characters.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RunId(String);

impl RunId {
    /// A run id from 16 bytes.
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        let mut text = String::with_capacity(32);
        for byte in bytes {
            text.push_str(&format!("{byte:02x}"));
        }
        Self(text)
    }

    /// A random run id, for a host that wants one. The run loop itself
    /// reads no random source.
    ///
    /// # Panics
    /// When the operating system's random source does not answer. A
    /// machine without entropy cannot run an agent; there is nothing
    /// sensible to hand back.
    pub fn random() -> Self {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).expect("the operating system's random source answered");
        Self::from_bytes(bytes)
    }

    /// A run id from its 32 lower-case hex characters, or none when the
    /// text is not one.
    pub fn from_text(text: &str) -> Option<Self> {
        if text.len() != 32
            || !text
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return None;
        }
        Some(Self(text.to_owned()))
    }

    /// The id, as its 32 hex characters.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for RunId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The counts a run sums over its turns.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Totals {
    /// How many turns the run took.
    pub turns: u64,
    /// How many tool calls the run made.
    pub calls: u64,
    /// How many tool calls were denied.
    pub denied: u64,
    /// The tokens the run took in.
    pub input: u64,
    /// The tokens the run wrote.
    pub output: u64,
    /// What the run cost, in millionths of a dollar, or none when no price
    /// is known to the provider.
    pub cost_micros: Option<u64>,
}

/// The adapters a run is given. The provider, the tools and the store are
/// required; every other one can be left out, and the spec says what
/// happens then.
pub struct Adapters {
    /// Talks to the model.
    pub provider: Box<dyn Provider>,
    /// The tools of the run.
    pub tools: Box<dyn Tools>,
    /// Saves every event.
    pub store: Box<dyn Store>,
    /// Where events go, besides the store.
    pub sinks: Vec<Box<dyn EventSink>>,
    /// Answers allow, ask or deny. Without one, the built-in default
    /// applies: a read-only tool is allowed, every other tool asks.
    pub policy: Option<Box<dyn Policy>>,
    /// Answers a question while a person is there. Without one, an ask is
    /// a deny.
    pub ask: Option<Box<dyn Ask>>,
    /// Runs the user's scripts at the fixed moments. Without one, no hook
    /// runs.
    pub hooks: Option<Box<dyn Hooks>>,
    /// Gives the text that goes in front of the prompt. Without one, no
    /// system prompt is emitted.
    pub instructions: Option<Box<dyn Instructions>>,
    /// May replace the conversation right before the model is asked.
    /// Without one, the model gets the conversation as it is stored.
    pub context: Option<Box<dyn Context>>,
}

/// What a host hands to one run.
pub struct RunInput {
    /// The adapters.
    pub adapters: Adapters,
    /// The conversation the run starts from, empty for a fresh run: a
    /// run that continues one hands in what was read back from the store.
    pub conversation: Vec<Message>,
    /// The run this one continues, when there is one: `run.started` names
    /// it.
    pub resumed: Option<RunId>,
    /// The user's text.
    pub prompt: String,
    /// The run's id.
    pub run: RunId,
    /// The working directory the run starts in.
    pub cwd: String,
    /// The model the run talks to.
    pub model: String,
    /// How many turns a run may take before it stops at the limit.
    pub turn_limit: u32,
    /// The secret values to mask everywhere the run writes.
    pub secrets: Secrets,
    /// The clock the events are stamped with.
    pub clock: Box<dyn Clock>,
    /// The flag the host can set from anywhere.
    pub cancel: Cancel,
}

/// What a run hands back when it is over.
pub struct RunOutput {
    /// How the run ended.
    pub status: RunStatus,
    /// The counts the run summed.
    pub totals: Totals,
    /// The conversation the run ended with, without the system text: that
    /// is asked of the instructions again on the next run.
    pub conversation: Vec<Message>,
    /// The text of the failure, when the run failed, and nothing when it
    /// did not: what the run's `error` event carries, taken from the
    /// event after the mask has run on it, so a secret in the failure's
    /// text is `***` here as it is in the event. A program that embeds
    /// the core without a sink holds this when the sinks hold nothing.
    pub failure: Option<String>,
}

/// The token figures of one turn, as the provider reported them.
struct TurnUsage {
    input: u64,
    output: u64,
    total: u64,
    cost_micros: Option<u64>,
}

/// What came of one turn of the model.
enum TurnOutcome {
    /// The turn had calls, and the run goes around again.
    Another,
    /// The turn was whole with no calls: the run is over.
    Done,
    /// A cancel was seen during the turn: the run ends stopped.
    Stopped,
}

/// One run: its fixed parts, the conversation it builds, and its totals.
struct Run {
    adapters: Adapters,
    prompt: String,
    run_id: RunId,
    cwd: String,
    model: String,
    turn_limit: u32,
    secrets: Secrets,
    resumed: Option<RunId>,
    clock: Box<dyn Clock>,
    cancel: Cancel,
    seq: u64,
    status: RunStatus,
    failure: Option<String>,
    /// Whether the hooks at `run_finished` have been asked on this run
    /// already. `end()` sets the flag before it asks, so that a failure
    /// on the way out — the hooks' own answer or the last event — makes
    /// `fail_with` ask no second time: a user's script would run twice.
    asked_run_finished: bool,
    system_text: Option<String>,
    conversation: Vec<Message>,
    totals: Totals,
    tools: Vec<ToolSpec>,
}

/// Runs one run, in an order nobody can change.
pub async fn run(input: RunInput) -> RunOutput {
    let mut run = Run {
        adapters: input.adapters,
        prompt: input.prompt,
        run_id: input.run,
        cwd: input.cwd,
        model: input.model,
        turn_limit: input.turn_limit,
        secrets: input.secrets,
        resumed: input.resumed,
        clock: input.clock,
        cancel: input.cancel,
        seq: 0,
        status: RunStatus::Failed,
        failure: None,
        asked_run_finished: false,
        system_text: None,
        conversation: input.conversation,
        totals: Totals::default(),
        tools: Vec::new(),
    };
    if let Err(error) = run.execute().await {
        run.fail_with(error).await;
    }
    RunOutput {
        status: run.status,
        totals: run.totals,
        conversation: run.conversation,
        failure: run.failure,
    }
}

impl Run {
    /// The steps of the order, for the turns this run takes. The cancel
    /// and the turn limit are looked at before each turn.
    async fn execute(&mut self) -> Result<(), AdapterError> {
        self.start().await?;
        self.ready().await?;
        loop {
            if self.cancel.is_cancelled() {
                return self
                    .end(RunStatus::Stopped, Some("the run was cancelled".to_owned()))
                    .await;
            }
            if self.totals.turns >= u64::from(self.turn_limit) {
                return self
                    .end(
                        RunStatus::Limit,
                        Some("the run reached its turn limit".to_owned()),
                    )
                    .await;
            }
            match self.next_turn().await? {
                TurnOutcome::Another => {}
                TurnOutcome::Done => {
                    // A cancel seen by the end of the run ends it stopped.
                    if self.cancel.is_cancelled() {
                        return self
                            .end(RunStatus::Stopped, Some("the run was cancelled".to_owned()))
                            .await;
                    }
                    return self.end(RunStatus::Completed, None).await;
                }
                TurnOutcome::Stopped => {
                    return self
                        .end(RunStatus::Stopped, Some("the run was cancelled".to_owned()))
                        .await;
                }
            }
        }
    }

    /// Step 1: start. `run.started`, the system text as a prompt when
    /// there is one, and the run's prompt as a prompt.
    async fn start(&mut self) -> Result<(), AdapterError> {
        self.emit(Kind::RunStarted(RunStarted {
            cwd: self.cwd.clone(),
            model: self.model.clone(),
            resumed: self.resumed.as_ref().map(|run| run.as_str().to_owned()),
        }))
        .await?;
        self.hooks(Moment::RunStarted, None).await?;
        if let Some(instructions) = &self.adapters.instructions
            && let Some(text) = instructions.system_text().await
        {
            // The text is masked once here and kept, so that every ask of
            // the model carries the masked form; the event is masked by
            // `emit()` like every other.
            let text = self.secrets.mask(&text);
            self.system_text = Some(text.clone());
            self.emit(Kind::Prompt(Prompt {
                role: PromptRole::System,
                text,
            }))
            .await?;
        }
        let prompt = self.secrets.mask(&self.prompt);
        self.emit(Kind::Prompt(Prompt {
            role: PromptRole::User,
            text: prompt.clone(),
        }))
        .await?;
        self.conversation.push(Message {
            role: Role::User,
            parts: vec![Part::Text { text: prompt }],
        });
        Ok(())
    }

    /// Step 2: the tools get ready. The list this run has, and any
    /// problem: a tool source that would not start. Each problem is an
    /// `error` event with `fatal: false`, and the run goes on with the
    /// tools that did come up.
    async fn ready(&mut self) -> Result<(), AdapterError> {
        let ready = self.adapters.tools.ready().await;
        self.tools = ready.tools;
        for problem in ready.problems {
            self.emit(Kind::Error(ErrorEvent {
                message: problem,
                fatal: false,
            }))
            .await?;
        }
        Ok(())
    }

    /// Steps 3 to 7: hand the conversation to the context, ask the model,
    /// take the turn apart, and run what it asked for.
    async fn next_turn(&mut self) -> Result<TurnOutcome, AdapterError> {
        // Step 3: what the context hands back is what the model gets; the
        // stored conversation is unchanged.
        let asked = match &self.adapters.context {
            Some(context) => context.prepare(&self.model_conversation()).await,
            None => self.model_conversation(),
        };
        // Step 4: the provider streams one turn. Each piece of text is a
        // `message.delta`; when the turn ends, `message.completed`, then
        // one `tool.call` for each call the model made.
        //
        // The cancel that lands while the provider is answering is
        // handled here, where the provider is asked, and not one level
        // up: an error that comes back from the provider while the flag
        // is set is the provider's answer to the cancel, and the turn
        // ends stopped; any other error goes on as before. So an error
        // from the store or a sink later in the run, the end of a
        // cancelled run included, is never mistaken for the
        // cancellation, and fails the run the robust way.
        let mut turn = match self
            .adapters
            .provider
            .turn(&asked, &self.tools, self.cancel.clone())
            .await
        {
            Err(_) if self.cancel.is_cancelled() => return Ok(TurnOutcome::Stopped),
            turn => turn?,
        };
        let mut text = String::new();
        let mut usage: Option<TurnUsage> = None;
        let mut calls = Vec::new();
        while let Some(item) = turn.next().await {
            // The same rule for a piece of the stream: an error while the
            // flag is set is the provider's answer to the cancel.
            let item = match item {
                Err(_) if self.cancel.is_cancelled() => return Ok(TurnOutcome::Stopped),
                item => item?,
            };
            match item {
                TurnItem::Text { text: piece } => {
                    self.emit(Kind::MessageDelta(MessageDelta {
                        text: piece.clone(),
                    }))
                    .await?;
                    text.push_str(&piece);
                }
                TurnItem::ToolCall(call) => {
                    // The `tool.call` events come after
                    // `message.completed`, one for each call the model
                    // made.
                    calls.push(call);
                }
                TurnItem::Usage {
                    input,
                    output,
                    total,
                    cost_micros,
                } => {
                    usage = Some(TurnUsage {
                        input,
                        output,
                        total,
                        cost_micros,
                    });
                }
            }
        }
        self.emit(Kind::MessageCompleted(MessageCompleted {
            text: text.clone(),
        }))
        .await?;
        for call in &calls {
            self.emit(Kind::ToolCall(ToolCall {
                call: call.call.clone(),
                tool: call.tool.clone(),
                arguments: call.arguments.clone(),
            }))
            .await?;
        }
        // A cancel seen while the model was answering ends the run before
        // the turn is taken apart.
        if self.cancel.is_cancelled() {
            return Ok(TurnOutcome::Stopped);
        }

        // Step 6, then step 7, when the model asked for calls; step 5,
        // when it did not.
        let mut results = Vec::new();
        let had_calls = !calls.is_empty();
        if calls.is_empty() {
            self.emit_usage(usage).await?;
            // The text is masked on the copy that enters the conversation;
            // the events were masked by `emit()`.
            let text = self.secrets.mask(&text);
            let mut parts = Vec::new();
            if !text.is_empty() {
                parts.push(Part::Text { text });
            }
            self.conversation.push(Message {
                role: Role::Assistant,
                parts,
            });
        } else {
            for request in calls {
                // A cancel is looked at before each call: nothing of this
                // tool follows in the events.
                if self.cancel.is_cancelled() {
                    return Ok(TurnOutcome::Stopped);
                }
                match self.one_call(request).await? {
                    Some(recorded) => results.push(recorded),
                    // The cancel was seen while the permission was being
                    // decided: nothing of this tool follows.
                    None => return Ok(TurnOutcome::Stopped),
                }
            }
            self.emit_usage(usage).await?;
            // Step 7: add the turn to the conversation: the model's text,
            // its calls, and what came of them. The text and the JSON of
            // the arguments are masked on the copy that is stored, so
            // nothing a secret is in goes back to the model or leaves
            // with the conversation; the tool ran with the arguments as
            // the model wrote them.
            let text = self.secrets.mask(&text);
            let mut parts = Vec::new();
            if !text.is_empty() {
                parts.push(Part::Text { text });
            }
            for (request, _) in &results {
                let mut arguments = request.arguments.clone();
                self.secrets.mask_arguments(&mut arguments);
                parts.push(Part::ToolCall {
                    call: request.call.clone(),
                    tool: request.tool.clone(),
                    arguments,
                });
            }
            self.conversation.push(Message {
                role: Role::Assistant,
                parts,
            });
            for (request, outcome) in results {
                self.conversation.push(Message {
                    role: Role::Tool,
                    parts: vec![Part::ToolResult {
                        call: request.call.clone(),
                        output: outcome.output.clone(),
                        error: outcome.error.clone(),
                    }],
                });
            }
        }
        self.totals.turns += 1;
        Ok(if had_calls {
            TurnOutcome::Another
        } else {
            TurnOutcome::Done
        })
    }

    /// Step 6, for one call, one at a time: the permission check, the
    /// hooks, the run, and the result. Hands back the call and the outcome
    /// the model is given, whatever the permission said.
    async fn one_call(
        &mut self,
        request: CallRequest,
    ) -> Result<Option<(CallRequest, ToolOutcome)>, AdapterError> {
        // Permission check. The policy says allow, ask or deny; with no
        // policy, or when no rule matched, the built-in default applies.
        let read_only = self.adapters.tools.read_only(&request.tool);
        let decision = match &self.adapters.policy {
            Some(policy) => policy.decide(&request, read_only).await,
            None => None,
        };
        let decision = decision.unwrap_or_else(|| built_in_default(read_only));
        // The cancel may have been set while the permission was being
        // decided: the call does not run, and nothing of it follows.
        if self.cancel.is_cancelled() {
            return Ok(None);
        }
        match decision {
            Decision::Allow { allowed_by } => {
                match self.checked_run(&request, allowed_by).await? {
                    // A cancel cut the hooks: nothing of this call follows.
                    Some(outcome) => Ok(Some((request, outcome))),
                    None => Ok(None),
                }
            }
            Decision::Ask { rule } => {
                // An ask emits `permission.asked`, hands the question to
                // `Ask`, and emits `permission.answered`. With no asker,
                // or when the asker itself fails, an ask is a deny (P14):
                // the question is recorded, the answer never comes, and
                // the call does not run.
                self.emit(Kind::PermissionAsked(PermissionAsked {
                    call: request.call.clone(),
                    tool: request.tool.clone(),
                    arguments: request.arguments.clone(),
                    rule,
                }))
                .await?;
                let question = AskQuestion {
                    request: request.clone(),
                    rule,
                };
                let answer = match &self.adapters.ask {
                    Some(asker) => asker.ask(&question).await.ok(),
                    None => None,
                };
                match answer {
                    Some(answer) => {
                        self.emit(Kind::PermissionAnswered(PermissionAnswered {
                            call: request.call.clone(),
                            answer,
                        }))
                        .await?;
                        match answer {
                            Answer::Allow => {
                                match self.checked_run(&request, AllowedBy::Ask).await? {
                                    // A cancel cut the hooks: nothing of
                                    // this call follows.
                                    Some(outcome) => Ok(Some((request, outcome))),
                                    None => Ok(None),
                                }
                            }
                            Answer::Deny => {
                                let outcome = self
                                    .deny(
                                        &request,
                                        DeniedBy::Ask,
                                        "the person denied the call".to_owned(),
                                    )
                                    .await?;
                                Ok(Some((request, outcome)))
                            }
                        }
                    }
                    None => {
                        let outcome = self
                            .deny(
                                &request,
                                DeniedBy::Ask,
                                "nobody is there to answer".to_owned(),
                            )
                            .await?;
                        Ok(Some((request, outcome)))
                    }
                }
            }
            Decision::Deny { reason } => {
                let outcome = self.deny(&request, DeniedBy::Policy, reason).await?;
                Ok(Some((request, outcome)))
            }
        }
    }

    /// The hooks of one moment, and one `hook.ran` event per hook that
    /// ran. The order of several hooks at one moment is the adapter's; the
    /// core only acts on what comes back.
    async fn hooks(
        &mut self,
        moment: Moment,
        call: Option<&CallRequest>,
    ) -> Result<Vec<HookOutcome>, AdapterError> {
        let Some(hooks) = &self.adapters.hooks else {
            return Ok(Vec::new());
        };
        let outcomes = hooks.run(moment, call, self.cancel.clone()).await;
        let event = moment.event_text();
        for outcome in &outcomes {
            self.emit(Kind::HookRan(HookRan {
                hook: outcome.hook.clone(),
                event: event.to_owned(),
                blocked: outcome.blocked,
                error: outcome.error.clone(),
                duration_ms: outcome.duration_ms,
            }))
            .await?;
        }
        Ok(outcomes)
    }

    /// The call was allowed: the hooks are asked at before_tool (they
    /// arrive with the hooks task), the tool runs inside its time limit,
    /// and `tool.result` says what came of it.
    async fn run_allowed(
        &mut self,
        request: &CallRequest,
        allowed_by: AllowedBy,
    ) -> Result<ToolOutcome, AdapterError> {
        let mut outcome = self.adapters.tools.run(request, self.cancel.clone()).await;
        outcome.output = self.secrets.mask(&outcome.output);
        outcome.error = outcome.error.map(|text| self.secrets.mask(&text));
        self.totals.calls += 1;
        self.emit(Kind::ToolResult(ToolResult {
            call: request.call.clone(),
            tool: request.tool.clone(),
            output: outcome.output.clone(),
            error: outcome.error.clone(),
            duration_ms: outcome.duration_ms,
            truncated: outcome.truncated,
            allowed_by,
        }))
        .await?;
        self.hooks(Moment::AfterTool, Some(request)).await?;
        Ok(outcome)
    }

    /// The call passed the permission check: the hooks are asked at
    /// before_tool and are handed the run's cancel flag with the call,
    /// and a block ends the matter before the tool runs: the first
    /// blocking hook's own reason becomes what the model gets, an empty or
    /// blank one counting as none. A cancel seen when the hooks come back
    /// ends the call before anything of the tool follows, and the caller
    /// is handed none. Hooks are never asked about a call the policy
    /// denied.
    async fn checked_run(
        &mut self,
        request: &CallRequest,
        allowed_by: AllowedBy,
    ) -> Result<Option<ToolOutcome>, AdapterError> {
        let outcomes = self.hooks(Moment::BeforeTool, Some(request)).await?;
        if self.cancel.is_cancelled() {
            return Ok(None);
        }
        if let Some(blocked) = outcomes.iter().find(|outcome| outcome.blocked) {
            let reason = blocked
                .error
                .clone()
                .filter(|text| !text.trim().is_empty())
                .unwrap_or_else(|| "a hook blocked the call".to_owned());
            return Ok(Some(self.deny(request, DeniedBy::Hook, reason).await?));
        }
        Ok(Some(self.run_allowed(request, allowed_by).await?))
    }

    /// The call was not run: `tool.denied`, and the model gets a result
    /// that says it was denied and why. The reason is masked before it
    /// becomes the outcome, so nothing a secret is in reaches the model;
    /// the event is masked by `emit()` like every other. The run goes on.
    async fn deny(
        &mut self,
        request: &CallRequest,
        by: DeniedBy,
        reason: String,
    ) -> Result<ToolOutcome, AdapterError> {
        self.totals.denied += 1;
        let reason = self.secrets.mask(&reason);
        self.emit(Kind::ToolDenied(ToolDenied {
            call: request.call.clone(),
            tool: request.tool.clone(),
            by,
            reason: reason.clone(),
        }))
        .await?;
        Ok(ToolOutcome {
            output: reason,
            error: None,
            duration_ms: 0,
            truncated: false,
        })
    }

    /// The usage event of a turn, and the totals it adds.
    async fn emit_usage(&mut self, usage: Option<TurnUsage>) -> Result<(), AdapterError> {
        if let Some(usage) = usage {
            self.totals.input += usage.input;
            self.totals.output += usage.output;
            self.totals.cost_micros = add_costs(self.totals.cost_micros, usage.cost_micros);
            self.emit(Kind::Usage(Usage {
                input: usage.input,
                output: usage.output,
                total: usage.total,
                cost_micros: usage.cost_micros,
            }))
            .await?;
        }
        Ok(())
    }

    /// Step 8: the run is over, whatever ended it. The hooks are asked at
    /// run_finished before the last event.
    async fn end(&mut self, status: RunStatus, reason: Option<String>) -> Result<(), AdapterError> {
        // The flag goes up before the ask, so that a failure here, or on
        // the last event below, is known to `fail_with`, which then asks
        // the hooks no second time.
        self.asked_run_finished = true;
        self.hooks(Moment::RunFinished, None).await?;
        self.status = status;
        let totals = self.totals.clone();
        self.emit(Kind::RunCompleted(RunCompleted {
            status,
            reason,
            turns: totals.turns,
            calls: totals.calls,
            denied: totals.denied,
            input: totals.input,
            output: totals.output,
            cost_micros: totals.cost_micros,
        }))
        .await
    }

    /// Something could not be saved, or the model stopped answering: the
    /// run stops there. The last two events, the error and the end, are
    /// handed to the store and then to every sink, each on its own: one
    /// that cannot take one of them stops none of the others, so a store
    /// that keeps failing still tells every sink why the run ended, and a
    /// sink that failed once is handed the pair after it. The store is
    /// handed them only when it already holds an event of the run: a run
    /// the store took nothing of gets nothing stored, so a stored run
    /// always starts with `run.started`. Both numbers are taken even when
    /// the store could not take the event, so the pair counts on without
    /// a gap. A run that has started asks its `run_finished` hooks before
    /// the pair, the way `end()` does, and only once: what `end()` has
    /// asked on the way out is not asked again here.
    async fn fail_with(&mut self, error: AdapterError) {
        self.status = RunStatus::Failed;
        let store_holds_the_run = self.seq > 0;
        // A run that has started asks its `run_finished` hooks before the
        // pair, the way a run that ends any other way does — unless
        // `end()` asked them already on the way out, which the flag
        // remembers. The choice here: nothing the hooks do on the way may
        // shadow the run's own failure, so this answer is dropped,
        // whatever it is — a `hook.ran` the store or a sink refused
        // included — and the error and the end below are still handed to
        // the store and every sink.
        if store_holds_the_run && !self.asked_run_finished {
            let _ = self.hooks(Moment::RunFinished, None).await;
            // Any ask leaves the flag up, so the rule holds in the
            // function itself.
            self.asked_run_finished = true;
        }
        let totals = self.totals.clone();
        let ends = [
            Kind::Error(ErrorEvent {
                message: error.to_string(),
                fatal: true,
            }),
            Kind::RunCompleted(RunCompleted {
                status: RunStatus::Failed,
                reason: None,
                turns: totals.turns,
                calls: totals.calls,
                denied: totals.denied,
                input: totals.input,
                output: totals.output,
                cost_micros: totals.cost_micros,
            }),
        ];
        for kind in ends {
            let event = self.event(kind);
            // The failure's text is taken from the event after the mask
            // has run on it, so the field the run hands back and the
            // event the sinks hold can never differ.
            if let Kind::Error(failed) = event.kind() {
                self.failure = Some(failed.message.clone());
            }
            if store_holds_the_run {
                let _ = self.adapters.store.save(&event).await;
            }
            self.seq = event.seq();
            for sink in &self.adapters.sinks {
                let _ = sink.sink(&event).await;
            }
        }
    }

    /// Emits one event: the store first, then every sink, and the next
    /// step waits until all of them have taken it. So a saved run is
    /// always a complete run up to its last step.
    async fn emit(&mut self, kind: Kind) -> Result<(), AdapterError> {
        let event = self.event(kind);
        self.adapters.store.save(&event).await?;
        // The store has the event, so the number is taken: a step that
        // could not be saved leaves no gap in the run's numbering, and a
        // sink that failed after the save leaves no duplicate.
        self.seq = event.seq();
        for sink in &self.adapters.sinks {
            sink.sink(&event).await?;
        }
        Ok(())
    }

    /// Builds one event of this run: the kind masked, the next number,
    /// and the moment the clock holds now.
    fn event(&self, kind: Kind) -> Event {
        let kind = self.secrets.mask_kind(kind);
        let seq = self.seq + 1;
        let at = self.clock.now_ms();
        Event::new(self.run_id.as_str(), seq, at, kind)
    }

    /// The conversation the model is asked with: the system text in front
    /// as one system message with one text part, when there is one, then
    /// the conversation as it is stored. The system text is not part of
    /// the stored conversation: it is asked of the instructions again on
    /// every run, masked once at the start, and put in front here on
    /// every turn, before the `Context` sees the conversation.
    fn model_conversation(&self) -> Vec<Message> {
        let mut asked = Vec::with_capacity(self.conversation.len() + 1);
        if let Some(text) = &self.system_text {
            asked.push(Message {
                role: Role::System,
                parts: vec![Part::Text { text: text.clone() }],
            });
        }
        asked.extend(self.conversation.clone());
        asked
    }
}

/// The built-in default of P12: a read-only tool is allowed, every other
/// tool asks. It applies when there is no policy, and when no rule
/// matched.
fn built_in_default(read_only: bool) -> Decision {
    if read_only {
        Decision::Allow {
            allowed_by: AllowedBy::Default,
        }
    } else {
        Decision::Ask {
            rule: Rule::Default,
        }
    }
}

/// Sums two costs, where either may be unknown: the sum is known when at
/// least one side is.
fn add_costs(one: Option<u64>, other: Option<u64>) -> Option<u64> {
    match (one, other) {
        (None, None) => None,
        (known, unknown) => Some(known.unwrap_or_default() + unknown.unwrap_or_default()),
    }
}

#[cfg(test)]
mod tests;
