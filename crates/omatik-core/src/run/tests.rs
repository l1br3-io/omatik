//! The cases of the run loop, each against its golden file. The tests are
//! named `case_<number>_<name>`, as the chunk numbers them.

use crate::adapter::{
    AdapterError, CallRequest, Cancel, Decision, EventSink, HookOutcome, Instructions, Moment,
    Policy, ToolOutcome, ToolSpec, TurnItem,
};
use crate::conversation::{Message, Part, Role as MessageRole};
use crate::event::{AllowedBy, DeniedBy, Event, Kind, Role as PromptRole, Rule, RunStatus};
use crate::fakes::{
    FakeAsk, FakeClock, FakeHooks, FakeInstructions, FakePolicy, FakeStore, FakeTools, Journal,
    RecordingSink, ScriptedProvider, ScriptedTurn, block_on,
};
use crate::run::{Adapters, RunId, RunInput, run};
use crate::secrets::Secrets;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;

/// The run id every case uses, the example run's own.
const RUN_ID: &str = "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b";

/// The pieces of one plain turn: three pieces of text, then the token
/// figures.
fn plain_turn() -> ScriptedTurn {
    ScriptedTurn::Items(vec![
        TurnItem::Text {
            text: "All ".to_owned(),
        },
        TurnItem::Text {
            text: "five ".to_owned(),
        },
        TurnItem::Text {
            text: "tests pass now.".to_owned(),
        },
        TurnItem::Usage {
            input: 812,
            output: 96,
            total: 908,
            cost_micros: None,
        },
    ])
}

fn shell_spec() -> ToolSpec {
    ToolSpec {
        name: "shell".to_owned(),
        description: "Run a shell command.".to_owned(),
        schema: serde_json::json!({ "type": "object" }),
        read_only: false,
    }
}

fn read_file_spec() -> ToolSpec {
    ToolSpec {
        name: "read_file".to_owned(),
        description: "Read a file.".to_owned(),
        schema: serde_json::json!({ "type": "object" }),
        read_only: true,
    }
}

fn a_tool_call(call: &str, tool: &str, command: &str) -> TurnItem {
    TurnItem::ToolCall(CallRequest {
        call: call.to_owned(),
        tool: tool.to_owned(),
        arguments: [("command".to_owned(), serde_json::json!(command))]
            .into_iter()
            .collect(),
    })
}

/// A run request with the given turns, tools and policy: the plain-answer
/// setup passes no tools and no policy.
#[allow(clippy::too_many_arguments)]
fn request_with(
    turns: Vec<ScriptedTurn>,
    store: &FakeStore,
    sinks: Vec<Box<dyn EventSink>>,
    system_text: Option<&str>,
    tools: FakeTools,
    policy: Option<Box<dyn Policy>>,
    ask: Option<Box<dyn crate::adapter::Ask>>,
) -> RunInput {
    RunInput {
        adapters: Adapters {
            provider: Box::new(ScriptedProvider::new(turns)),
            tools: Box::new(tools),
            store: Box::new(store.clone()),
            sinks,
            policy,
            ask,
            hooks: None,
            instructions: system_text
                .map(|text| Box::new(FakeInstructions::text(text)) as Box<dyn Instructions>),
            context: None,
        },
        secrets: Secrets::new(Vec::<String>::new()),
        conversation: Vec::new(),
        resumed: None,
        prompt: "Fix the failing test".to_owned(),
        run: RunId::from_text(RUN_ID).expect("32 hex characters"),
        cwd: "/home/me/app".to_owned(),
        model: "qwen3:8b".to_owned(),
        turn_limit: 50,
        clock: Box::new(FakeClock::at(1_765_300_000_000)),
        cancel: Cancel::new(),
    }
}

/// A run request for the plain-answer setup: the scripted turn, the store,
/// the optional system text, and any sinks beside the store.
fn plain_request(
    turn: ScriptedTurn,
    store: &FakeStore,
    sinks: Vec<Box<dyn EventSink>>,
    system_text: Option<&str>,
) -> RunInput {
    request_with(
        vec![turn],
        store,
        sinks,
        system_text,
        FakeTools::new(vec![]),
        None,
        None,
    )
}

/// The store holds the golden file's events, line for line.
fn assert_events_match(store: &FakeStore, golden: &str) {
    assert_lines_match(&store.events(), golden);
}

/// The events hold the golden file's lines, in order.
fn assert_lines_match(events: &[Event], golden: &str) {
    let written: Vec<String> = events
        .iter()
        .map(|event| event.to_line().expect("a stored event writes back"))
        .collect();
    for (ordinal, (expected_line, written_line)) in golden.lines().zip(written.iter()).enumerate() {
        assert_eq!(written_line, expected_line, "line {}", ordinal + 1);
    }
    assert_eq!(
        written.len(),
        golden.lines().count(),
        "the run wrote a different number of events"
    );
}

/// Case 1, a plain answer: the events equal the golden file, line for
/// line.
#[test]
fn case_1_plain_answer() {
    let store = FakeStore::new();
    let request = plain_request(plain_turn(), &store, Vec::new(), Some("You fix tests."));
    block_on(run(request));

    assert_events_match(&store, include_str!("golden/plain.jsonl"));
}

/// With two sinks, both hold every event in the same order, and the store
/// has it first.
#[test]
fn two_sinks_hold_every_event_in_the_same_order_and_the_store_has_it_first() {
    let journal = Journal::new();
    let store = FakeStore::new().with_journal(journal.clone());
    let first = RecordingSink::new("a").with_journal(journal.clone());
    let second = RecordingSink::new("b").with_journal(journal.clone());
    let sinks: Vec<Box<dyn EventSink>> = vec![Box::new(first.clone()), Box::new(second.clone())];

    let request = plain_request(plain_turn(), &store, sinks, Some("You fix tests."));
    block_on(run(request));

    let mut expected = Vec::new();
    for seq in 1..=9u64 {
        for who in ["store", "a", "b"] {
            expected.push(format!("{who} {seq}"));
        }
    }
    assert_eq!(journal.entries(), expected, "the order of arrivals");
    assert_eq!(first.events(), store.events(), "sink a holds the same");
    assert_eq!(second.events(), store.events(), "sink b holds the same");
}

/// The run hands back `completed`, its totals, and the conversation it
/// ended with.
#[test]
fn a_run_hands_back_completed_its_totals_and_the_conversation() {
    let store = FakeStore::new();
    let request = plain_request(plain_turn(), &store, Vec::new(), Some("You fix tests."));
    let output = block_on(run(request));

    assert_eq!(output.status, RunStatus::Completed);
    assert!(output.failure.is_none(), "a completed run fails nothing");
    assert_eq!(output.totals.turns, 1);
    assert_eq!(output.totals.calls, 0);
    assert_eq!(output.totals.denied, 0);
    assert_eq!(output.totals.input, 812);
    assert_eq!(output.totals.output, 96);
    assert_eq!(output.totals.cost_micros, None);
    assert_eq!(
        output.conversation,
        vec![
            Message {
                role: MessageRole::User,
                parts: vec![Part::Text {
                    text: "Fix the failing test".to_owned(),
                }],
            },
            Message {
                role: MessageRole::Assistant,
                parts: vec![Part::Text {
                    text: "All five tests pass now.".to_owned(),
                }],
            },
        ]
    );
}

/// The same run with no `Instructions` adapter emits no system `prompt`.
#[test]
fn a_run_with_no_instructions_emits_no_system_prompt() {
    let store = FakeStore::new();
    let request = plain_request(plain_turn(), &store, Vec::new(), None);
    block_on(run(request));

    let events = store.events();
    for event in &events {
        if let Kind::Prompt(prompt) = event.kind() {
            assert_eq!(
                prompt.role,
                PromptRole::User,
                "the only prompt is the user's"
            );
        }
    }
    let second = events.get(1).expect("the run wrote a second event");
    assert!(matches!(second.kind(), Kind::Prompt(_)));
}

/// Case 2, one call allowed by a rule: the events equal the golden file,
/// and the tool ran once.
#[test]
fn case_2_tool_call_allowed_by_a_rule() {
    let store = FakeStore::new();
    let tools = FakeTools::new(vec![shell_spec()]).with_outcome(ToolOutcome {
        output: "test result: ok. 5 passed".to_owned(),
        error: None,
        duration_ms: 2190,
        truncated: false,
    });
    let policy = FakePolicy::new().with_rule(
        "shell",
        Decision::Allow {
            allowed_by: AllowedBy::Rule,
        },
    );
    let request = request_with(
        vec![
            ScriptedTurn::Items(vec![
                a_tool_call("call_1", "shell", "cargo test"),
                TurnItem::Usage {
                    input: 812,
                    output: 10,
                    total: 822,
                    cost_micros: None,
                },
            ]),
            ScriptedTurn::Items(vec![
                TurnItem::Text {
                    text: "Done.".to_owned(),
                },
                TurnItem::Usage {
                    input: 492,
                    output: 8,
                    total: 500,
                    cost_micros: None,
                },
            ]),
        ],
        &store,
        Vec::new(),
        None,
        tools.clone(),
        Some(Box::new(policy)),
        None,
    );
    let output = block_on(run(request));

    assert_events_match(&store, include_str!("golden/allowed.jsonl"));
    let ran = tools.ran();
    assert_eq!(ran.len(), 1, "the tool ran once");
    assert_eq!(ran.first().expect("one call ran").call, "call_1");
    assert_eq!(output.totals.calls, 1);
}

/// Case 6, two calls in one turn: they run one after the other, in the
/// order the model gave them.
#[test]
fn case_6_two_calls_in_one_turn_in_order() {
    let store = FakeStore::new();
    let tools = FakeTools::new(vec![shell_spec()]);
    let policy = FakePolicy::new().with_rule(
        "shell",
        Decision::Allow {
            allowed_by: AllowedBy::Rule,
        },
    );
    let request = request_with(
        vec![
            ScriptedTurn::Items(vec![
                a_tool_call("call_1", "shell", "ls"),
                a_tool_call("call_2", "shell", "cargo test"),
                TurnItem::Usage {
                    input: 712,
                    output: 12,
                    total: 724,
                    cost_micros: None,
                },
            ]),
            ScriptedTurn::Items(vec![
                TurnItem::Text {
                    text: "Both done.".to_owned(),
                },
                TurnItem::Usage {
                    input: 610,
                    output: 9,
                    total: 619,
                    cost_micros: None,
                },
            ]),
        ],
        &store,
        Vec::new(),
        None,
        tools.clone(),
        Some(Box::new(policy)),
        None,
    );
    block_on(run(request));

    assert_events_match(&store, include_str!("golden/two-calls.jsonl"));
    let ran = tools.ran();
    let ran_calls: Vec<&str> = ran.iter().map(|call| call.call.as_str()).collect();
    assert_eq!(ran_calls, ["call_1", "call_2"], "one after the other");
}

/// Case 18, a tool source that would not start: an `error` event with
/// `fatal: false`, and the run goes on.
#[test]
fn case_18_a_tool_problem_is_reported_and_the_run_goes_on() {
    let store = FakeStore::new();
    let tools = FakeTools::new(vec![shell_spec()])
        .with_problems(vec!["the notes server would not start".to_owned()]);
    let request = request_with(
        vec![ScriptedTurn::Items(vec![
            TurnItem::Text {
                text: "Noted.".to_owned(),
            },
            TurnItem::Usage {
                input: 300,
                output: 5,
                total: 305,
                cost_micros: None,
            },
        ])],
        &store,
        Vec::new(),
        None,
        tools,
        None,
        None,
    );
    let output = block_on(run(request));

    assert_events_match(&store, include_str!("golden/tool-problem.jsonl"));
    assert_eq!(output.status, RunStatus::Completed);
}

/// A read-only tool with no rule at all runs with `allowed_by: "default"`:
/// the built-in default applies when there is no policy adapter.
#[test]
fn a_read_only_tool_with_no_rule_runs_with_allowed_by_default() {
    let store = FakeStore::new();
    let tools = FakeTools::new(vec![read_file_spec()]).with_read_only(&["read_file"]);
    let request = request_with(
        vec![
            ScriptedTurn::Items(vec![
                a_tool_call("call_1", "read_file", "notes.txt"),
                TurnItem::Usage {
                    input: 100,
                    output: 4,
                    total: 104,
                    cost_micros: None,
                },
            ]),
            ScriptedTurn::Items(vec![
                TurnItem::Text {
                    text: "ok.".to_owned(),
                },
                TurnItem::Usage {
                    input: 50,
                    output: 2,
                    total: 52,
                    cost_micros: None,
                },
            ]),
        ],
        &store,
        Vec::new(),
        None,
        tools,
        None,
        None,
    );
    let output = block_on(run(request));

    let allowed = store.events().iter().find_map(|event| match event.kind() {
        Kind::ToolResult(result) => Some(result.allowed_by),
        _ => None,
    });
    assert_eq!(allowed, Some(AllowedBy::Default));
    assert_eq!(output.totals.calls, 1);
    assert_eq!(output.totals.denied, 0);
    // The turn was added to the conversation: the call, and what came of
    // it.
    assert_eq!(
        output.conversation,
        vec![
            Message {
                role: MessageRole::User,
                parts: vec![Part::Text {
                    text: "Fix the failing test".to_owned(),
                }],
            },
            Message {
                role: MessageRole::Assistant,
                parts: vec![Part::ToolCall {
                    call: "call_1".to_owned(),
                    tool: "read_file".to_owned(),
                    arguments: [("command".to_owned(), serde_json::json!("notes.txt"))]
                        .into_iter()
                        .collect(),
                }],
            },
            Message {
                role: MessageRole::Tool,
                parts: vec![Part::ToolResult {
                    call: "call_1".to_owned(),
                    output: "ok".to_owned(),
                    error: None,
                }],
            },
            Message {
                role: MessageRole::Assistant,
                parts: vec![Part::Text {
                    text: "ok.".to_owned(),
                }],
            },
        ]
    );
}

/// A policy that allows with the origin `ask` runs the call with
/// `allowed_by: "ask"`, and no question is written.
#[test]
fn a_policy_allow_with_the_origin_ask_runs_with_no_question() {
    let store = FakeStore::new();
    let tools = FakeTools::new(vec![shell_spec()]);
    let policy = FakePolicy::new().with_rule(
        "shell",
        Decision::Allow {
            allowed_by: AllowedBy::Ask,
        },
    );
    let request = request_with(
        vec![
            ScriptedTurn::Items(vec![
                a_tool_call("call_1", "shell", "ls"),
                TurnItem::Usage {
                    input: 100,
                    output: 4,
                    total: 104,
                    cost_micros: None,
                },
            ]),
            ScriptedTurn::Items(vec![
                TurnItem::Text {
                    text: "ok.".to_owned(),
                },
                TurnItem::Usage {
                    input: 50,
                    output: 2,
                    total: 52,
                    cost_micros: None,
                },
            ]),
        ],
        &store,
        Vec::new(),
        None,
        tools,
        Some(Box::new(policy)),
        None,
    );
    let output = block_on(run(request));

    for event in store.events() {
        assert!(
            !matches!(event.kind(), Kind::PermissionAsked(_)),
            "no question was written: {}",
            event.to_line().expect("a stored event writes back")
        );
    }
    let allowed = store.events().iter().find_map(|event| match event.kind() {
        Kind::ToolResult(result) => Some(result.allowed_by),
        _ => None,
    });
    assert_eq!(allowed, Some(AllowedBy::Ask));
    assert_eq!(output.totals.calls, 1);
}

/// A scripted call turn, then a plain answer, for the ask cases.
fn ask_setup(store: &FakeStore, ask: Option<Box<dyn crate::adapter::Ask>>) -> RunInput {
    request_with(
        vec![
            ScriptedTurn::Items(vec![
                a_tool_call("call_1", "shell", "cargo test"),
                TurnItem::Usage {
                    input: 812,
                    output: 10,
                    total: 822,
                    cost_micros: None,
                },
            ]),
            ScriptedTurn::Items(vec![
                TurnItem::Text {
                    text: "Done.".to_owned(),
                },
                TurnItem::Usage {
                    input: 492,
                    output: 8,
                    total: 500,
                    cost_micros: None,
                },
            ]),
        ],
        store,
        Vec::new(),
        None,
        FakeTools::new(vec![shell_spec()]).with_outcome(ToolOutcome {
            output: "test result: ok. 5 passed".to_owned(),
            error: None,
            duration_ms: 2190,
            truncated: false,
        }),
        Some(Box::new(FakePolicy::new().with_rule(
            "shell",
            Decision::Ask {
                rule: Rule::Number(3),
            },
        ))),
        ask,
    )
}

/// Case 3, asked and allowed: the events equal the golden file, and the
/// asker was handed the question with its rule.
#[test]
fn case_3_asked_and_allowed() {
    let store = FakeStore::new();
    let asker = FakeAsk::allowing();
    let asker_handle = asker.clone();
    let request = ask_setup(&store, Some(Box::new(asker)));
    block_on(run(request));

    assert_events_match(&store, include_str!("golden/asked-allowed.jsonl"));
    let asked = asker_handle.asked();
    assert_eq!(asked.len(), 1);
    let question = asked.first().expect("one question");
    assert_eq!(question.request.call, "call_1");
    assert_eq!(question.rule, Rule::Number(3));
}

/// Case 4, asked and denied: the run goes on, and the next turn's
/// conversation holds the denial where the result of the call would be.
#[test]
fn case_4_asked_and_denied_the_run_goes_on() {
    let store = FakeStore::new();
    let request = ask_setup(&store, Some(Box::new(FakeAsk::denying())));
    let output = block_on(run(request));

    assert_events_match(&store, include_str!("golden/asked-denied.jsonl"));
    assert_eq!(output.totals.denied, 1);
    assert_eq!(output.totals.calls, 0);
    let denial = output.conversation.get(2).expect("the tool message");
    assert_eq!(
        denial,
        &Message {
            role: MessageRole::Tool,
            parts: vec![Part::ToolResult {
                call: "call_1".to_owned(),
                output: "the person denied the call".to_owned(),
                error: None,
            }],
        },
        "the denial stands where the result of the call would be"
    );
}

/// Case 5, no `Ask` adapter: an ask is a deny, and the run goes on.
#[test]
fn case_5_no_ask_adapter_so_denied() {
    let store = FakeStore::new();
    let request = request_with(
        vec![
            ScriptedTurn::Items(vec![
                a_tool_call("call_1", "shell", "ls"),
                TurnItem::Usage {
                    input: 700,
                    output: 9,
                    total: 709,
                    cost_micros: None,
                },
            ]),
            ScriptedTurn::Items(vec![
                TurnItem::Text {
                    text: "Fine.".to_owned(),
                },
                TurnItem::Usage {
                    input: 480,
                    output: 7,
                    total: 487,
                    cost_micros: None,
                },
            ]),
        ],
        &store,
        Vec::new(),
        None,
        FakeTools::new(vec![shell_spec()]),
        None,
        None,
    );
    let output = block_on(run(request));

    assert_events_match(&store, include_str!("golden/no-ask.jsonl"));
    assert_eq!(output.totals.denied, 1);
}

/// An `Ask` that fails gives the same events as no `Ask` at all.
#[test]
fn an_ask_that_fails_gives_the_same_events_as_no_ask() {
    let with_asker = FakeStore::new();
    let failing = ask_setup(
        &with_asker,
        Some(Box::new(FakeAsk::failing("the terminal is closed"))),
    );
    block_on(run(failing));

    let without_asker = FakeStore::new();
    let absent = ask_setup(&without_asker, None);
    block_on(run(absent));

    let asked_lines: Vec<String> = with_asker
        .events()
        .iter()
        .map(|event| event.to_line().expect("a stored event writes back"))
        .collect();
    let absent_lines: Vec<String> = without_asker
        .events()
        .iter()
        .map(|event| event.to_line().expect("a stored event writes back"))
        .collect();
    assert_eq!(asked_lines, absent_lines);
}

/// A call turn and a plain answer, for the hook cases.
fn hook_setup(
    store: &FakeStore,
    hooks: FakeHooks,
    tools: FakeTools,
    policy: Option<Box<dyn Policy>>,
    answer: &str,
) -> RunInput {
    let mut request = request_with(
        vec![
            ScriptedTurn::Items(vec![
                a_tool_call("call_1", "shell", "cargo test"),
                TurnItem::Usage {
                    input: 812,
                    output: 10,
                    total: 822,
                    cost_micros: None,
                },
            ]),
            ScriptedTurn::Items(vec![
                TurnItem::Text {
                    text: answer.to_owned(),
                },
                TurnItem::Usage {
                    input: 492,
                    output: 8,
                    total: 500,
                    cost_micros: None,
                },
            ]),
        ],
        store,
        Vec::new(),
        None,
        tools,
        policy,
        None,
    );
    request.adapters.hooks = Some(Box::new(hooks));
    request
}

/// The setup of the block cases: a hook that blocks at `before_tool`
/// with the given reason, a policy that allows, a call turn, and an
/// answer turn. The handle on the provider lets a test read what the
/// model was asked with on the turn after the call.
fn blocked_hook_setup(store: &FakeStore, reason: Option<&str>) -> (RunInput, ScriptedProvider) {
    let hooks = FakeHooks::new().with_outcomes(
        Moment::BeforeTool,
        vec![HookOutcome {
            hook: "scripts/gate.sh".to_owned(),
            blocked: true,
            error: reason.map(str::to_owned),
            duration_ms: 120,
        }],
    );
    let policy = FakePolicy::new().with_rule(
        "shell",
        Decision::Allow {
            allowed_by: AllowedBy::Rule,
        },
    );
    let provider = ScriptedProvider::new(vec![
        ScriptedTurn::Items(vec![
            a_tool_call("call_1", "shell", "cargo test"),
            TurnItem::Usage {
                input: 812,
                output: 10,
                total: 822,
                cost_micros: None,
            },
        ]),
        ScriptedTurn::Items(vec![
            TurnItem::Text {
                text: "Skipping it.".to_owned(),
            },
            TurnItem::Usage {
                input: 492,
                output: 8,
                total: 500,
                cost_micros: None,
            },
        ]),
    ]);
    let mut request = request_with(
        Vec::new(),
        store,
        Vec::new(),
        None,
        FakeTools::new(vec![shell_spec()]),
        Some(Box::new(policy)),
        None,
    );
    request.adapters.provider = Box::new(provider.clone());
    request.adapters.hooks = Some(Box::new(hooks));
    (request, provider)
}

/// The `call_1` tool result the model was handed, found by the call's
/// id in the provider's last ask.
fn the_tool_result_the_model_got(provider: &ScriptedProvider) -> Part {
    let asked = provider.asked_with();
    let second = asked.last().expect("the second ask");
    second
        .iter()
        .flat_map(|message| message.parts.iter())
        .find(|part| matches!(part, Part::ToolResult { call, .. } if call == "call_1"))
        .expect("the tool result for call_1")
        .clone()
}

/// Case 10, a hook blocks a call: the events equal the golden file, and
/// the tool never runs.
#[test]
fn case_10_a_hook_blocks_a_call() {
    let store = FakeStore::new();
    let tools = FakeTools::new(vec![shell_spec()]);
    let hooks = FakeHooks::new().with_outcomes(
        Moment::BeforeTool,
        vec![HookOutcome {
            hook: "scripts/gate.sh".to_owned(),
            blocked: true,
            error: Some("the hook refused".to_owned()),
            duration_ms: 120,
        }],
    );
    let policy = FakePolicy::new().with_rule(
        "shell",
        Decision::Allow {
            allowed_by: AllowedBy::Rule,
        },
    );
    let request = hook_setup(
        &store,
        hooks,
        tools.clone(),
        Some(Box::new(policy)),
        "Skipping it.",
    );
    let output = block_on(run(request));

    assert_events_match(&store, include_str!("golden/hook-blocks.jsonl"));
    assert!(tools.ran().is_empty(), "the tool never runs");
    assert_eq!(output.totals.calls, 0);
    assert_eq!(output.totals.denied, 1);
}

/// A hook's block hands the model the hook's own reason as the result of
/// the call on the turn after it.
#[test]
fn a_hooks_block_hands_the_model_the_hooks_reason() {
    let store = FakeStore::new();
    let (request, provider) = blocked_hook_setup(&store, Some("the hook refused"));
    let output = block_on(run(request));

    assert_eq!(output.totals.denied, 1);
    assert_eq!(
        the_tool_result_the_model_got(&provider),
        Part::ToolResult {
            call: "call_1".to_owned(),
            output: "the hook refused".to_owned(),
            error: None,
        },
        "the hook's own reason is the result of the call the model gets"
    );
}

/// A hook that blocks and says nothing hands the model the fixed text.
#[test]
fn a_hook_that_blocks_without_a_reason_hands_the_fixed_text() {
    let store = FakeStore::new();
    let (request, provider) = blocked_hook_setup(&store, None);
    let output = block_on(run(request));

    assert_eq!(output.totals.denied, 1);
    assert_eq!(
        the_tool_result_the_model_got(&provider),
        Part::ToolResult {
            call: "call_1".to_owned(),
            output: "a hook blocked the call".to_owned(),
            error: None,
        },
        "with no reason from the hook, the fixed text is the result"
    );
}

/// A hook that blocks with an empty or blank reason counts as saying
/// nothing, and the model gets the fixed text.
#[test]
fn an_empty_or_blank_hook_reason_counts_as_none() {
    for reason in ["", "   "] {
        let store = FakeStore::new();
        let (request, provider) = blocked_hook_setup(&store, Some(reason));
        let output = block_on(run(request));

        assert_eq!(output.totals.denied, 1);
        assert_eq!(
            the_tool_result_the_model_got(&provider),
            Part::ToolResult {
                call: "call_1".to_owned(),
                output: "a hook blocked the call".to_owned(),
                error: None,
            },
            "an empty or blank reason is none, and the fixed text is the result"
        );
    }
}

/// A secret in a hook's reason is masked in the result the model gets.
#[test]
fn a_secret_in_a_hooks_reason_is_masked_for_the_model() {
    let store = FakeStore::new();
    let (mut request, provider) =
        blocked_hook_setup(&store, Some("the gate leaked supersecretkey42"));
    request.secrets = Secrets::new(["supersecretkey42"]);
    let output = block_on(run(request));

    assert_eq!(output.totals.denied, 1);
    assert_eq!(
        the_tool_result_the_model_got(&provider),
        Part::ToolResult {
            call: "call_1".to_owned(),
            output: "the gate leaked ***".to_owned(),
            error: None,
        },
        "the hook's reason is masked on the way to the model"
    );
}

/// Case 11: with a deny from the policy, the hooks were asked at the two
/// run moments, never at `before_tool`.
#[test]
fn case_11_hooks_are_not_asked_about_a_policy_deny() {
    let store = FakeStore::new();
    let hooks = FakeHooks::new();
    let hooks_handle = hooks.clone();
    let policy = FakePolicy::new().with_rule(
        "shell",
        Decision::Deny {
            reason: "rule 3 denies shell".to_owned(),
        },
    );
    let request = hook_setup(
        &store,
        hooks,
        FakeTools::new(vec![shell_spec()]),
        Some(Box::new(policy)),
        "Understood.",
    );
    block_on(run(request));

    let asked_moments: Vec<Moment> = hooks_handle
        .asked()
        .into_iter()
        .map(|(moment, _)| moment)
        .collect();
    assert_eq!(asked_moments, [Moment::RunStarted, Moment::RunFinished]);
    let denied = store.events().iter().find_map(|event| match event.kind() {
        Kind::ToolDenied(denial) => Some(denial.by),
        _ => None,
    });
    assert_eq!(denied, Some(DeniedBy::Policy));
    assert_events_match(&store, include_str!("golden/hook-not-asked.jsonl"));
}

/// A run with hooks and no block has a `hook.ran` at each of the four
/// moments, at the places the spec names.
#[test]
fn hooks_at_the_four_moments() {
    let store = FakeStore::new();
    let hooks = FakeHooks::new()
        .with_outcomes(
            Moment::RunStarted,
            vec![HookOutcome {
                hook: "hooks/start.sh".to_owned(),
                blocked: false,
                error: None,
                duration_ms: 3,
            }],
        )
        .with_outcomes(
            Moment::BeforeTool,
            vec![HookOutcome {
                hook: "hooks/gate.sh".to_owned(),
                blocked: false,
                error: None,
                duration_ms: 120,
            }],
        )
        .with_outcomes(
            Moment::AfterTool,
            vec![HookOutcome {
                hook: "hooks/after.sh".to_owned(),
                blocked: false,
                error: None,
                duration_ms: 4,
            }],
        )
        .with_outcomes(
            Moment::RunFinished,
            vec![HookOutcome {
                hook: "hooks/end.sh".to_owned(),
                blocked: false,
                error: None,
                duration_ms: 2,
            }],
        );
    let policy = FakePolicy::new().with_rule(
        "shell",
        Decision::Allow {
            allowed_by: AllowedBy::Rule,
        },
    );
    let request = hook_setup(
        &store,
        hooks,
        FakeTools::new(vec![shell_spec()]),
        Some(Box::new(policy)),
        "Done.",
    );
    block_on(run(request));

    assert_events_match(&store, include_str!("golden/hooks-four-moments.jsonl"));
}

/// A policy that holds its decision until the test lets it go, so the test
/// can set the cancel flag while the permission is being decided.
struct HeldPolicy {
    go: Arc<AtomicBool>,
}

impl Policy for HeldPolicy {
    fn decide(
        &self,
        _request: &CallRequest,
        _read_only: bool,
    ) -> crate::adapter::BoxFut<'static, Option<Decision>> {
        let go = Arc::clone(&self.go);
        Box::pin(std::future::poll_fn(move |_| {
            if go.load(Ordering::SeqCst) {
                Poll::Ready(Some(Decision::Allow {
                    allowed_by: AllowedBy::Rule,
                }))
            } else {
                Poll::Pending
            }
        }))
    }
}

/// Case 7, the turn limit: with the limit at two turns, the run stops
/// after the second turn with `limit`, and `run.completed` is last.
#[test]
fn case_7_the_turn_limit() {
    let store = FakeStore::new();
    let mut request = request_with(
        vec![
            ScriptedTurn::Items(vec![
                a_tool_call("call_1", "shell", "ls"),
                TurnItem::Usage {
                    input: 600,
                    output: 8,
                    total: 608,
                    cost_micros: None,
                },
            ]),
            ScriptedTurn::Items(vec![
                a_tool_call("call_2", "shell", "cargo test"),
                TurnItem::Usage {
                    input: 640,
                    output: 9,
                    total: 649,
                    cost_micros: None,
                },
            ]),
        ],
        &store,
        Vec::new(),
        None,
        FakeTools::new(vec![shell_spec()]),
        Some(Box::new(FakePolicy::new().with_rule(
            "shell",
            Decision::Allow {
                allowed_by: AllowedBy::Rule,
            },
        ))),
        None,
    );
    request.turn_limit = 2;
    let output = block_on(run(request));

    assert_events_match(&store, include_str!("golden/limit.jsonl"));
    assert_eq!(output.status, RunStatus::Limit);
    assert_eq!(output.totals.turns, 2);
}

/// Case 12, a cancel set before the first turn: the run stops after the
/// start, with `run.completed` last.
#[test]
fn case_12_cancelled_before_the_first_turn() {
    let store = FakeStore::new();
    let request = plain_request(plain_turn(), &store, Vec::new(), None);
    request.cancel.cancel();
    let output = block_on(run(request));

    assert_events_match(&store, include_str!("golden/stopped.jsonl"));
    assert_eq!(output.status, RunStatus::Stopped);
}

/// A cancel that lands while the provider is answering, with nothing
/// else failing: the run ends stopped with the events of every
/// cancelled run, no `error` event is in it, and the provider's error
/// is not spoken. The fake provider sets the flag itself when it is
/// asked, so no thread races the run.
#[test]
fn a_cancel_that_lands_while_the_provider_answers_ends_stopped_when_nothing_fails() {
    let store = FakeStore::new();
    let request = plain_request(
        ScriptedTurn::CancelsThen(Vec::new(), AdapterError::new(String::new())),
        &store,
        Vec::new(),
        None,
    );
    let output = block_on(run(request));

    assert_events_match(&store, include_str!("golden/stopped.jsonl"));
    assert_eq!(output.status, RunStatus::Stopped);
    assert_eq!(output.failure, None, "no error is spoken");
}

/// The same cancel, with a piece of the model's text before the
/// provider's error: the piece is in the events before the end.
#[test]
fn the_piece_before_a_cancelled_turn_s_failure_is_in_the_events() {
    let store = FakeStore::new();
    let request = plain_request(
        ScriptedTurn::CancelsThen(
            vec![TurnItem::Text {
                text: "half an ".to_owned(),
            }],
            AdapterError::new(String::new()),
        ),
        &store,
        Vec::new(),
        None,
    );
    let output = block_on(run(request));

    assert_eq!(output.status, RunStatus::Stopped);
    assert_eq!(output.failure, None, "no error is spoken");
    let events = store.events();
    let last = events.last().expect("the run wrote events");
    match last.kind() {
        Kind::RunCompleted(completed) => assert_eq!(completed.status, RunStatus::Stopped),
        other => panic!("the last event is {other:?}"),
    }
    let kinds: Vec<&Kind> = events.iter().map(|event| event.kind()).collect();
    assert!(
        matches!(
            kinds.as_slice(),
            [_, _, Kind::MessageDelta(_), Kind::RunCompleted(_)]
        ),
        "the piece is in the events before the end: {kinds:?}"
    );
}

/// A run cancelled before its first turn, whose store fails from its
/// first save: the run fails the robust way, with the store's reason
/// spoken in the failure and carried to the sink, and not a silent
/// stop.
#[test]
fn a_cancelled_run_whose_store_fails_from_its_first_save_ends_failed() {
    let store = FakeStore::new().failing_from(1);
    let sink = RecordingSink::new("good");
    let request = plain_request(plain_turn(), &store, vec![Box::new(sink.clone())], None);
    request.cancel.cancel();
    let output = block_on(run(request));

    assert_eq!(output.status, RunStatus::Failed);
    assert_eq!(
        output.failure.as_deref(),
        Some("the store could not write event 1"),
        "the store's reason is spoken: {:?}",
        output.failure
    );
    let events = sink.events();
    let kinds: Vec<&Kind> = events.iter().map(|event| event.kind()).collect();
    assert!(
        matches!(kinds.as_slice(), [Kind::Error(_), Kind::RunCompleted(_)]),
        "the sink holds the error and the failed end: {kinds:?}"
    );
    match events.last().expect("the sink holds the end").kind() {
        Kind::RunCompleted(completed) => assert_eq!(completed.status, RunStatus::Failed),
        other => panic!("the sink's last event is {other:?}"),
    }
}

/// A cancel that lands while the provider is answering, with a sink
/// that fails on the event of the end: the run fails the robust way,
/// and the reason reaches the other sink.
#[test]
fn a_cancelled_run_whose_sink_fails_on_the_end_event_ends_failed() {
    let store = FakeStore::new();
    let bad = RecordingSink::new("bad").failing_on(3);
    let good = RecordingSink::new("good");
    let request = plain_request(
        ScriptedTurn::CancelsThen(Vec::new(), AdapterError::new(String::new())),
        &store,
        vec![Box::new(bad), Box::new(good.clone())],
        None,
    );
    let output = block_on(run(request));

    assert_eq!(output.status, RunStatus::Failed);
    assert_eq!(
        output.failure.as_deref(),
        Some("sink bad could not take event 3"),
        "the sink's reason is spoken: {:?}",
        output.failure
    );
    let events = good.events();
    match events.last().expect("the good sink holds the end").kind() {
        Kind::RunCompleted(completed) => assert_eq!(completed.status, RunStatus::Failed),
        other => panic!("the good sink's last event is {other:?}"),
    }
    let kinds: Vec<&Kind> = events.iter().map(|event| event.kind()).collect();
    assert!(
        matches!(
            kinds.as_slice(),
            [.., Kind::Error(_), Kind::RunCompleted(_)]
        ),
        "the good sink holds the error before the end: {kinds:?}"
    );
    let error = events
        .iter()
        .find(|event| matches!(event.kind(), Kind::Error(_)))
        .expect("the error event");
    match error.kind() {
        Kind::Error(failed) => assert_eq!(
            failed.message,
            output.failure.as_deref().expect("the reason is spoken"),
            "the event says what the failure says"
        ),
        other => panic!("this is the error event: {other:?}"),
    }
}

/// A cancel that lands at the call of the provider itself: the
/// provider answers the ask of the turn with the cancellation, before
/// any piece of the stream, and the run ends stopped with the events
/// of every cancelled run and no error spoken.
#[test]
fn a_cancel_that_lands_at_the_provider_call_ends_stopped() {
    let store = FakeStore::new();
    let request = plain_request(
        ScriptedTurn::CancelsAndRefuses(AdapterError::new(String::new())),
        &store,
        Vec::new(),
        None,
    );
    let output = block_on(run(request));

    assert_events_match(&store, include_str!("golden/stopped.jsonl"));
    assert_eq!(output.status, RunStatus::Stopped);
    assert_eq!(output.failure, None, "no error is spoken");
}

/// A cancel that comes after `tool.call` leaves nothing from that tool in
/// the events: the permission was being decided when the flag was set, and
/// the call does not run.
#[test]
fn a_cancel_after_the_tool_call_leaves_nothing_from_that_tool() {
    let store = FakeStore::new();
    let go = Arc::new(AtomicBool::new(false));
    let cancel = Cancel::new();
    let mut request = request_with(
        vec![ScriptedTurn::Items(vec![
            a_tool_call("call_1", "shell", "ls"),
            TurnItem::Usage {
                input: 600,
                output: 8,
                total: 608,
                cost_micros: None,
            },
        ])],
        &store,
        Vec::new(),
        None,
        FakeTools::new(vec![shell_spec()]),
        Some(Box::new(HeldPolicy {
            go: Arc::clone(&go),
        })),
        None,
    );
    request.cancel = cancel.clone();
    let finished = std::thread::spawn(move || block_on(run(request)));
    // The run is now waiting in the permission: the flag is set, and only
    // then is the decision let through.
    cancel.cancel();
    go.store(true, Ordering::SeqCst);
    let output = finished.join().expect("the run finished");

    for event in store.events() {
        assert!(
            !matches!(
                event.kind(),
                Kind::ToolResult(_) | Kind::PermissionAsked(_) | Kind::HookRan(_)
            ),
            "nothing of the tool follows: {}",
            event.to_line().expect("a stored event writes back")
        );
    }
    let events = store.events();
    let last = events.last().expect("the run wrote events");
    match last.kind() {
        Kind::RunCompleted(completed) => assert_eq!(completed.status, RunStatus::Stopped),
        other => panic!("the last event is {other:?}"),
    }
    assert_eq!(output.status, RunStatus::Stopped);
}

/// The cancel handle can be set while the run waits in the provider: the
/// fake turn waits until the flag is set, and the run ends stopped.
#[test]
fn the_cancel_handle_can_be_set_while_the_run_waits() {
    let store = FakeStore::new();
    let cancel = Cancel::new();
    let mut request = plain_request(
        ScriptedTurn::UntilCancelled(vec![
            TurnItem::Text {
                text: "woke.".to_owned(),
            },
            TurnItem::Usage {
                input: 10,
                output: 2,
                total: 12,
                cost_micros: None,
            },
        ]),
        &store,
        Vec::new(),
        None,
    );
    request.cancel = cancel.clone();
    let finished = std::thread::spawn(move || block_on(run(request)));
    // The run is waiting in the provider: the flag is set from anywhere.
    cancel.cancel();
    let output = finished.join().expect("the run finished");

    assert_eq!(output.status, RunStatus::Stopped);
    let events = store.events();
    let last = events.last().expect("the run wrote events");
    match last.kind() {
        Kind::RunCompleted(completed) => assert_eq!(completed.status, RunStatus::Stopped),
        other => panic!("the last event is {other:?}"),
    }
}

/// The cancel lands while the permission is being decided: the policy
/// holds its decision until the test has set the flag, and the run is
/// past the check after the turn and the check before the call, so the
/// check after the policy answered is the one that stops the call.
/// Nothing of the tool follows, and the run ends stopped.
#[test]
fn the_cancel_lands_while_the_permission_is_being_decided() {
    let store = FakeStore::new();
    let go = Arc::new(AtomicBool::new(false));
    let cancel = Cancel::new();
    let tools = FakeTools::new(vec![shell_spec()]);
    let mut request = request_with(
        vec![ScriptedTurn::Items(vec![
            a_tool_call("call_1", "shell", "ls"),
            TurnItem::Usage {
                input: 600,
                output: 8,
                total: 608,
                cost_micros: None,
            },
        ])],
        &store,
        Vec::new(),
        None,
        tools.clone(),
        Some(Box::new(HeldPolicy {
            go: Arc::clone(&go),
        })),
        None,
    );
    request.cancel = cancel.clone();
    let finished = std::thread::spawn(move || block_on(run(request)));
    // The `tool.call` is stored only after the check after the turn and
    // the check before the call have run, and the policy holds the
    // decision: the run is waiting inside the permission.
    let mut spins = 0usize;
    while !store
        .events()
        .iter()
        .any(|event| matches!(event.kind(), Kind::ToolCall(_)))
    {
        spins += 1;
        assert!(spins < 1_000_000, "the run never reached the permission");
        std::thread::yield_now();
    }
    cancel.cancel();
    go.store(true, Ordering::SeqCst);
    let output = finished.join().expect("the run finished");

    for event in store.events() {
        assert!(
            !matches!(
                event.kind(),
                Kind::ToolResult(_) | Kind::PermissionAsked(_) | Kind::HookRan(_)
            ),
            "nothing of the tool follows: {}",
            event.to_line().expect("a stored event writes back")
        );
    }
    let events = store.events();
    let last = events.last().expect("the run wrote events");
    match last.kind() {
        Kind::RunCompleted(completed) => assert_eq!(completed.status, RunStatus::Stopped),
        other => panic!("the last event is {other:?}"),
    }
    assert_eq!(output.status, RunStatus::Stopped);
    assert!(tools.ran().is_empty(), "the tool never ran");
}

/// Case 8, the provider fails mid-turn: `error` with `fatal: true`, then
/// `run.completed` with `failed`, last.
#[test]
fn case_8_the_provider_fails_mid_turn() {
    let store = FakeStore::new();
    let request = plain_request(
        ScriptedTurn::FailsAfter(
            vec![
                TurnItem::Text {
                    text: "Half ".to_owned(),
                },
                TurnItem::Usage {
                    input: 500,
                    output: 5,
                    total: 505,
                    cost_micros: None,
                },
            ],
            AdapterError::new("the endpoint did not answer"),
        ),
        &store,
        Vec::new(),
        None,
    );
    let output = block_on(run(request));

    assert_events_match(&store, include_str!("golden/provider-failed.jsonl"));
    assert_eq!(output.status, RunStatus::Failed);
    assert_eq!(
        output.failure.as_deref(),
        Some("the endpoint did not answer"),
        "the failure is the text of the error event"
    );
    assert_eq!(output.totals.turns, 0);
}

/// Case 9, the store fails on the third event: the run stops there, no
/// tool runs after it, and `run.completed` is last.
#[test]
fn case_9_the_store_fails_on_the_third_event() {
    let store = FakeStore::new().failing_on(3);
    let tools = FakeTools::new(vec![shell_spec()]);
    let policy = FakePolicy::new().with_rule(
        "shell",
        Decision::Allow {
            allowed_by: AllowedBy::Rule,
        },
    );
    let request = request_with(
        vec![
            ScriptedTurn::Items(vec![
                a_tool_call("call_1", "shell", "ls"),
                TurnItem::Usage {
                    input: 600,
                    output: 8,
                    total: 608,
                    cost_micros: None,
                },
            ]),
            ScriptedTurn::Items(vec![
                TurnItem::Text {
                    text: "Done.".to_owned(),
                },
                TurnItem::Usage {
                    input: 492,
                    output: 8,
                    total: 500,
                    cost_micros: None,
                },
            ]),
        ],
        &store,
        Vec::new(),
        None,
        tools.clone(),
        Some(Box::new(policy)),
        None,
    );
    let output = block_on(run(request));

    assert_events_match(&store, include_str!("golden/store-failed.jsonl"));
    assert_eq!(output.status, RunStatus::Failed);
    assert_eq!(
        output.failure.as_deref(),
        Some("the store could not write event 3"),
        "the failure is the text of the error event"
    );
    assert!(tools.ran().is_empty(), "no tool runs after the failed step");
}

/// The last two events of a failed run reach a sink even when the store
/// keeps failing: the store holds the first two lines of the golden, the
/// sink holds all four, and no tool ran.
#[test]
fn a_store_that_keeps_failing_leaves_the_reason_in_the_sinks() {
    let store = FakeStore::new().failing_from(3);
    let sink = RecordingSink::new("stdout");
    let sinks: Vec<Box<dyn EventSink>> = vec![Box::new(sink.clone())];
    let tools = FakeTools::new(vec![shell_spec()]);
    let policy = FakePolicy::new().with_rule(
        "shell",
        Decision::Allow {
            allowed_by: AllowedBy::Rule,
        },
    );
    let request = request_with(
        vec![ScriptedTurn::Items(vec![
            a_tool_call("call_1", "shell", "ls"),
            TurnItem::Usage {
                input: 600,
                output: 8,
                total: 608,
                cost_micros: None,
            },
        ])],
        &store,
        sinks,
        None,
        tools.clone(),
        Some(Box::new(policy)),
        None,
    );
    let output = block_on(run(request));

    let golden = include_str!("golden/store-failed.jsonl");
    let stored = store.events();
    assert_eq!(stored.len(), 2, "the store holds the first two events");
    assert_lines_match(
        &stored,
        &golden.lines().take(2).collect::<Vec<_>>().join("\n"),
    );
    assert_lines_match(&sink.events(), golden);
    let error_text = sink
        .events()
        .iter()
        .find_map(|event| match event.kind() {
            Kind::Error(error) => Some(error.message.clone()),
            _ => None,
        })
        .expect("the sink holds the error event");
    assert_eq!(
        output.failure.as_deref(),
        Some(error_text.as_str()),
        "the failure is the text of the error event the sink holds"
    );
    assert!(tools.ran().is_empty(), "no tool runs after the failed step");
}

/// The last two events of a failed run are stored by no store that took
/// nothing of the run, and reach the sink with the numbers they count:
/// the `error` with seq 1 and the `run.completed` with seq 2.
#[test]
fn a_store_that_fails_on_its_first_save_stores_nothing() {
    let store = FakeStore::new().failing_on(1);
    let sink = RecordingSink::new("stdout");
    let sinks: Vec<Box<dyn EventSink>> = vec![Box::new(sink.clone())];
    let request = plain_request(
        ScriptedTurn::Fails(AdapterError::new("the endpoint did not answer")),
        &store,
        sinks,
        None,
    );
    block_on(run(request));

    assert!(
        store.events().is_empty(),
        "the store took nothing of the run"
    );
    let sunk = sink.events();
    assert_eq!(sunk.len(), 2, "the sink holds the pair");
    match sunk.first().expect("the first event").kind() {
        Kind::Error(error) => assert!(error.fatal),
        other => panic!("the first event is {other:?}"),
    }
    match sunk.last().expect("the last event").kind() {
        Kind::RunCompleted(completed) => assert_eq!(completed.status, RunStatus::Failed),
        other => panic!("the last event is {other:?}"),
    }
    let seqs: Vec<u64> = sunk.iter().map(|event| event.seq()).collect();
    assert_eq!(seqs, [1, 2], "the pair counts on from the start");
}

/// With two sinks and the first failing from its second event on, the
/// second sink still holds the run's reason and its end: the `error`
/// where the golden holds it, with the same number, and the
/// `run.completed` line for line. The prompt of the golden's second line
/// never reaches it, because the first sink failed on it, and the error
/// names the sink that could not take its event where the golden names
/// the store's write.
#[test]
fn a_failing_sink_leaves_the_reason_in_the_other_sinks() {
    let store = FakeStore::new();
    let first = RecordingSink::new("a").failing_from(2);
    let second = RecordingSink::new("b");
    let sinks: Vec<Box<dyn EventSink>> = vec![Box::new(first.clone()), Box::new(second.clone())];
    let request = plain_request(plain_turn(), &store, sinks, None);
    block_on(run(request));

    assert_eq!(first.events().len(), 1, "the first sink stopped early");
    let sunk = second.events();
    let seqs: Vec<u64> = sunk.iter().map(|event| event.seq()).collect();
    assert_eq!(seqs, [1, 3, 4], "the reason and the end, in the numbering");
    match sunk.get(1).expect("the second event taken").kind() {
        Kind::Error(_) => {}
        other => panic!("the second event taken is {other:?}"),
    }
    let golden = include_str!("golden/store-failed.jsonl");
    let completed_line = sunk
        .last()
        .expect("the last event taken")
        .to_line()
        .expect("a sunk event writes back");
    assert_eq!(
        completed_line,
        golden.lines().last().expect("the golden's last line"),
        "the end, line for line"
    );
}

/// A sink that fails on its second event, once, is handed the `error`
/// and the `run.completed` after that.
#[test]
fn a_sink_that_fails_once_is_handed_the_two_events_after_it() {
    let store = FakeStore::new();
    let sink = RecordingSink::new("stdout").failing_on(2);
    let sinks: Vec<Box<dyn EventSink>> = vec![Box::new(sink.clone())];
    let request = plain_request(plain_turn(), &store, sinks, None);
    block_on(run(request));

    let sunk = sink.events();
    let seqs: Vec<u64> = sunk.iter().map(|event| event.seq()).collect();
    assert_eq!(seqs, [1, 3, 4], "the failed take left no gap");
    match sunk.get(1).expect("the second event taken").kind() {
        Kind::Error(_) => {}
        other => panic!("the second event taken is {other:?}"),
    }
    match sunk.last().expect("the last event taken").kind() {
        Kind::RunCompleted(_) => {}
        other => panic!("the last event taken is {other:?}"),
    }
}

/// The provider fails mid-turn: no `run_finished` hook runs on a failed
/// run, so the hooks were asked at `run_started` only.
#[test]
fn a_failed_provider_run_runs_no_run_finished_hook() {
    let store = FakeStore::new();
    let hooks = FakeHooks::new();
    let hooks_handle = hooks.clone();
    let mut request = request_with(
        vec![ScriptedTurn::Fails(AdapterError::new(
            "the endpoint did not answer",
        ))],
        &store,
        Vec::new(),
        None,
        FakeTools::new(vec![]),
        None,
        None,
    );
    request.adapters.hooks = Some(Box::new(hooks));
    block_on(run(request));

    let asked_moments: Vec<Moment> = hooks_handle
        .asked()
        .into_iter()
        .map(|(moment, _)| moment)
        .collect();
    assert_eq!(asked_moments, [Moment::RunStarted]);
}

/// The store keeps failing: still no `run_finished` hook on the failed
/// run, and the hooks were asked at `run_started` only.
#[test]
fn a_failed_store_run_runs_no_run_finished_hook() {
    let store = FakeStore::new().failing_from(2);
    let hooks = FakeHooks::new();
    let hooks_handle = hooks.clone();
    let mut request = request_with(
        vec![plain_turn()],
        &store,
        Vec::new(),
        None,
        FakeTools::new(vec![]),
        None,
        None,
    );
    request.adapters.hooks = Some(Box::new(hooks));
    block_on(run(request));

    let asked_moments: Vec<Moment> = hooks_handle
        .asked()
        .into_iter()
        .map(|(moment, _)| moment)
        .collect();
    assert_eq!(asked_moments, [Moment::RunStarted]);
    assert_eq!(
        store.events().len(),
        1,
        "the run stopped at the second save"
    );
}

/// A sink other than the store that fails stops the run the same way: the
/// fatal error, then `run.completed` with `failed`, last.
#[test]
fn a_failing_sink_stops_the_run_the_same_way() {
    let store = FakeStore::new();
    let sink = RecordingSink::new("stdout").failing_on(2);
    let sinks: Vec<Box<dyn EventSink>> = vec![Box::new(sink)];
    let request = plain_request(plain_turn(), &store, sinks, None);
    let output = block_on(run(request));

    let kinds: Vec<&'static str> = store
        .events()
        .iter()
        .map(|event| match event.kind() {
            Kind::RunStarted(_) => "run.started",
            Kind::Prompt(_) => "prompt",
            Kind::MessageDelta(_) => "message.delta",
            Kind::MessageCompleted(_) => "message.completed",
            Kind::ToolCall(_) => "tool.call",
            Kind::PermissionAsked(_) => "permission.asked",
            Kind::PermissionAnswered(_) => "permission.answered",
            Kind::ToolResult(_) => "tool.result",
            Kind::ToolDenied(_) => "tool.denied",
            Kind::Usage(_) => "usage",
            Kind::HookRan(_) => "hook.ran",
            Kind::Error(_) => "error",
            Kind::RunCompleted(_) => "run.completed",
            Kind::Unknown { .. } => "unknown",
        })
        .collect();
    assert_eq!(kinds, ["run.started", "prompt", "error", "run.completed"]);
    let events = store.events();
    match events.last().expect("the run wrote events").kind() {
        Kind::RunCompleted(completed) => assert_eq!(completed.status, RunStatus::Failed),
        other => panic!("the last event is {other:?}"),
    }
    assert_eq!(output.status, RunStatus::Failed);
}

/// Everything that only `emit()` masks is `***` in the store's line: the
/// pieces of the model's text, its completed text, the arguments of its
/// calls, a hook's name and a hook's error, a denial's reason, and the
/// provider's failure text. No line holds the raw secret.
#[test]
fn what_only_emit_masks_is_masked_in_the_stored_line() {
    let store = FakeStore::new();
    let hooks = FakeHooks::new().with_outcomes(
        Moment::BeforeTool,
        vec![HookOutcome {
            hook: "check supersecretkey42".to_owned(),
            blocked: false,
            error: Some("the hook said supersecretkey42".to_owned()),
            duration_ms: 5,
        }],
    );
    let tools = FakeTools::new(vec![shell_spec(), read_file_spec()]);
    let policy = FakePolicy::new()
        .with_rule(
            "shell",
            Decision::Allow {
                allowed_by: AllowedBy::Rule,
            },
        )
        .with_rule(
            "read_file",
            Decision::Deny {
                reason: "the rule says supersecretkey42 is not allowed".to_owned(),
            },
        );
    let mut request = request_with(
        vec![
            ScriptedTurn::Items(vec![
                TurnItem::Text {
                    text: "the log holds supersecretkey42".to_owned(),
                },
                a_tool_call("call_1", "shell", "echo supersecretkey42"),
                a_tool_call("call_2", "read_file", "notes.txt"),
                TurnItem::Usage {
                    input: 700,
                    output: 20,
                    total: 720,
                    cost_micros: None,
                },
            ]),
            ScriptedTurn::Fails(AdapterError::new("the endpoint says supersecretkey42")),
        ],
        &store,
        Vec::new(),
        None,
        tools,
        Some(Box::new(policy)),
        None,
    );
    request.secrets = Secrets::new(["supersecretkey42"]);
    request.adapters.hooks = Some(Box::new(hooks));
    let output = block_on(run(request));

    let mut saw_delta = false;
    let mut saw_completed = false;
    let mut saw_call = false;
    let mut saw_hook = false;
    let mut saw_denied = false;
    let mut saw_error = false;
    for event in store.events() {
        match event.kind() {
            Kind::MessageDelta(delta) => {
                saw_delta = true;
                assert_eq!(delta.text, "the log holds ***");
            }
            Kind::MessageCompleted(completed) => {
                saw_completed = true;
                assert_eq!(completed.text, "the log holds ***");
            }
            Kind::ToolCall(call) if call.call == "call_1" => {
                saw_call = true;
                assert_eq!(
                    call.arguments
                        .get("command")
                        .and_then(serde_json::Value::as_str),
                    Some("echo ***")
                );
            }
            Kind::HookRan(hook) => {
                saw_hook = true;
                assert_eq!(hook.hook, "check ***");
                assert_eq!(hook.error.as_deref(), Some("the hook said ***"));
            }
            Kind::ToolDenied(denied) => {
                saw_denied = true;
                assert_eq!(denied.reason, "the rule says *** is not allowed");
            }
            Kind::Error(error) => {
                saw_error = true;
                assert_eq!(error.message, "the endpoint says ***");
            }
            _ => {}
        }
    }
    assert!(
        saw_delta && saw_completed && saw_call && saw_hook && saw_denied && saw_error,
        "every kind of the run was seen"
    );
    assert_eq!(
        output.failure.as_deref(),
        Some("the endpoint says ***"),
        "the failure is masked like the error event is"
    );
    for event in store.events() {
        let line = event.to_line().expect("a stored event writes back");
        assert!(
            !line.contains("supersecretkey42"),
            "no stored line holds the raw secret: {line}"
        );
    }
}

/// The prompt is `***` in what the provider is asked with and in the
/// conversation the run hands back.
#[test]
fn the_prompt_is_masked_in_the_ask_and_in_the_conversation() {
    let store = FakeStore::new();
    let provider = ScriptedProvider::new(vec![plain_turn()]);
    let provider_handle = provider.clone();
    let mut request = request_with(
        Vec::new(),
        &store,
        Vec::new(),
        None,
        FakeTools::new(vec![]),
        None,
        None,
    );
    request.prompt = "fix the supersecretkey42 thing".to_owned();
    request.secrets = Secrets::new(["supersecretkey42"]);
    request.adapters.provider = Box::new(provider);
    let output = block_on(run(request));

    let asked = provider_handle.asked_with();
    assert_eq!(
        asked
            .first()
            .expect("the first ask")
            .first()
            .expect("the user message"),
        &Message {
            role: MessageRole::User,
            parts: vec![Part::Text {
                text: "fix the *** thing".to_owned(),
            }],
        },
        "the ask holds the masked prompt"
    );
    assert_eq!(
        output.conversation.first().expect("the user message"),
        &Message {
            role: MessageRole::User,
            parts: vec![Part::Text {
                text: "fix the *** thing".to_owned(),
            }],
        },
        "the handed-back conversation holds the masked prompt"
    );
}

/// A tool's error is `***` in the result the provider is asked with on
/// the next turn, and in the conversation the run hands back.
#[test]
fn a_tools_error_is_masked_in_the_next_ask() {
    let store = FakeStore::new();
    let provider = ScriptedProvider::new(vec![
        ScriptedTurn::Items(vec![
            a_tool_call("call_1", "shell", "cargo test"),
            TurnItem::Usage {
                input: 600,
                output: 8,
                total: 608,
                cost_micros: None,
            },
        ]),
        ScriptedTurn::Items(vec![
            TurnItem::Text {
                text: "Seen.".to_owned(),
            },
            TurnItem::Usage {
                input: 300,
                output: 5,
                total: 305,
                cost_micros: None,
            },
        ]),
    ]);
    let provider_handle = provider.clone();
    let mut request = request_with(
        Vec::new(),
        &store,
        Vec::new(),
        None,
        FakeTools::new(vec![shell_spec()]).with_outcome(ToolOutcome {
            output: String::new(),
            error: Some("the command leaked supersecretkey42".to_owned()),
            duration_ms: 10,
            truncated: false,
        }),
        Some(Box::new(FakePolicy::new().with_rule(
            "shell",
            Decision::Allow {
                allowed_by: AllowedBy::Rule,
            },
        ))),
        None,
    );
    request.secrets = Secrets::new(["supersecretkey42"]);
    request.adapters.provider = Box::new(provider);
    let output = block_on(run(request));

    let asked = provider_handle.asked_with();
    let second = asked.last().expect("the second ask");
    let tool_message = second.get(2).expect("the tool message");
    assert_eq!(
        tool_message.parts.first().expect("one part"),
        &Part::ToolResult {
            call: "call_1".to_owned(),
            output: String::new(),
            error: Some("the command leaked ***".to_owned()),
        },
        "the next ask holds the masked error"
    );
    let handed_back = output.conversation.get(2).expect("the tool message");
    assert_eq!(
        handed_back.parts.first().expect("one part"),
        &Part::ToolResult {
            call: "call_1".to_owned(),
            output: String::new(),
            error: Some("the command leaked ***".to_owned()),
        },
    );
}

/// After an ask that allows, the hooks were asked at `before_tool` and
/// `after_tool`, with the call.
#[test]
fn an_ask_that_allows_runs_the_hooks_at_the_two_tool_moments() {
    let store = FakeStore::new();
    let hooks = FakeHooks::new();
    let hooks_handle = hooks.clone();
    let mut request = ask_setup(&store, Some(Box::new(FakeAsk::allowing())));
    request.adapters.hooks = Some(Box::new(hooks));
    block_on(run(request));

    let asked = hooks_handle.asked();
    let moments: Vec<Moment> = asked.iter().map(|(moment, _)| *moment).collect();
    assert_eq!(
        moments,
        [
            Moment::RunStarted,
            Moment::BeforeTool,
            Moment::AfterTool,
            Moment::RunFinished
        ],
        "the two tool moments ran after the ask that allowed"
    );
    for (moment, call) in &asked {
        if *moment == Moment::BeforeTool || *moment == Moment::AfterTool {
            assert_eq!(
                call.as_ref().expect("the call is handed over").call,
                "call_1"
            );
        }
    }
}

/// Case 15, a secret in a tool's output: `***` in the event and in what
/// the model gets.
#[test]
fn case_15_a_secret_in_a_tools_output_is_masked() {
    let store = FakeStore::new();
    let mut request = request_with(
        vec![
            ScriptedTurn::Items(vec![
                a_tool_call("call_1", "shell", "echo the-key"),
                TurnItem::Usage {
                    input: 812,
                    output: 10,
                    total: 822,
                    cost_micros: None,
                },
            ]),
            ScriptedTurn::Items(vec![
                TurnItem::Text {
                    text: "Done.".to_owned(),
                },
                TurnItem::Usage {
                    input: 492,
                    output: 8,
                    total: 500,
                    cost_micros: None,
                },
            ]),
        ],
        &store,
        Vec::new(),
        None,
        FakeTools::new(vec![shell_spec()]).with_outcome(ToolOutcome {
            output: "the key is supersecretkey42 and it works".to_owned(),
            error: None,
            duration_ms: 2190,
            truncated: false,
        }),
        Some(Box::new(FakePolicy::new().with_rule(
            "shell",
            Decision::Allow {
                allowed_by: AllowedBy::Rule,
            },
        ))),
        None,
    );
    request.secrets = Secrets::new(["supersecretkey42"]);
    let output = block_on(run(request));

    assert_events_match(&store, include_str!("golden/secret.jsonl"));
    // What the model gets carries the same replacement.
    let tool_message = output.conversation.get(2).expect("the tool message");
    assert_eq!(
        tool_message.parts.first().expect("one part"),
        &Part::ToolResult {
            call: "call_1".to_owned(),
            output: "the key is *** and it works".to_owned(),
            error: None,
        }
    );
}

/// A context that keeps only the last message of the conversation, for the
/// shorter case.
struct LastMessageOnly;

impl crate::adapter::Context for LastMessageOnly {
    fn prepare(&self, conversation: &[Message]) -> crate::adapter::BoxFut<'static, Vec<Message>> {
        Box::pin(std::future::ready(
            conversation.last().cloned().into_iter().collect(),
        ))
    }
}

/// Case 13: with a `Context` that hands back a shorter conversation, the
/// provider receives the shorter one on the second turn; the events are
/// the run's own, and the stored conversation is whole.
#[test]
fn case_13_a_shorter_conversation_is_what_the_model_gets() {
    let store = FakeStore::new();
    let provider = ScriptedProvider::new(vec![
        ScriptedTurn::Items(vec![
            a_tool_call("call_1", "shell", "ls"),
            TurnItem::Usage {
                input: 400,
                output: 6,
                total: 406,
                cost_micros: None,
            },
        ]),
        ScriptedTurn::Items(vec![
            TurnItem::Text {
                text: "Shortened.".to_owned(),
            },
            TurnItem::Usage {
                input: 320,
                output: 7,
                total: 327,
                cost_micros: None,
            },
        ]),
    ]);
    let provider_handle = provider.clone();
    let mut request = request_with(
        Vec::new(),
        &store,
        Vec::new(),
        None,
        FakeTools::new(vec![shell_spec()]),
        Some(Box::new(FakePolicy::new().with_rule(
            "shell",
            Decision::Allow {
                allowed_by: AllowedBy::Rule,
            },
        ))),
        None,
    );
    request.adapters.provider = Box::new(provider);
    request.adapters.context = Some(Box::new(LastMessageOnly));
    let output = block_on(run(request));

    assert_events_match(&store, include_str!("golden/shorter.jsonl"));
    let asked = provider_handle.asked_with();
    assert_eq!(asked.len(), 2, "the model was asked twice");
    assert_eq!(
        asked.last().expect("the second ask"),
        &[Message {
            role: MessageRole::Tool,
            parts: vec![Part::ToolResult {
                call: "call_1".to_owned(),
                output: "ok".to_owned(),
                error: None,
            }],
        }],
        "the second turn got the shorter conversation"
    );
    // The stored conversation is unchanged: the whole turn is in it.
    assert_eq!(output.conversation.len(), 4);
}

/// The system text is in front of every ask: the first ask is system and
/// user, and after a tool call the second ask is system, user, assistant,
/// tool. It is not part of the stored conversation.
#[test]
fn the_system_text_is_in_front_of_every_ask() {
    let store = FakeStore::new();
    let provider = ScriptedProvider::new(vec![
        ScriptedTurn::Items(vec![
            a_tool_call("call_1", "shell", "ls"),
            TurnItem::Usage {
                input: 400,
                output: 6,
                total: 406,
                cost_micros: None,
            },
        ]),
        ScriptedTurn::Items(vec![
            TurnItem::Text {
                text: "Done.".to_owned(),
            },
            TurnItem::Usage {
                input: 320,
                output: 7,
                total: 327,
                cost_micros: None,
            },
        ]),
    ]);
    let provider_handle = provider.clone();
    let mut request = request_with(
        Vec::new(),
        &store,
        Vec::new(),
        Some("You fix tests."),
        FakeTools::new(vec![shell_spec()]),
        Some(Box::new(FakePolicy::new().with_rule(
            "shell",
            Decision::Allow {
                allowed_by: AllowedBy::Rule,
            },
        ))),
        None,
    );
    request.adapters.provider = Box::new(provider);
    let output = block_on(run(request));

    let asked = provider_handle.asked_with();
    assert_eq!(asked.len(), 2, "the model was asked twice");
    assert_eq!(
        asked.first().expect("the first ask"),
        &vec![
            Message {
                role: MessageRole::System,
                parts: vec![Part::Text {
                    text: "You fix tests.".to_owned(),
                }],
            },
            Message {
                role: MessageRole::User,
                parts: vec![Part::Text {
                    text: "Fix the failing test".to_owned(),
                }],
            },
        ],
        "the first ask is system, user"
    );
    assert_eq!(
        asked.last().expect("the second ask"),
        &vec![
            Message {
                role: MessageRole::System,
                parts: vec![Part::Text {
                    text: "You fix tests.".to_owned(),
                }],
            },
            Message {
                role: MessageRole::User,
                parts: vec![Part::Text {
                    text: "Fix the failing test".to_owned(),
                }],
            },
            Message {
                role: MessageRole::Assistant,
                parts: vec![Part::ToolCall {
                    call: "call_1".to_owned(),
                    tool: "shell".to_owned(),
                    arguments: [("command".to_owned(), serde_json::json!("ls"))]
                        .into_iter()
                        .collect(),
                }],
            },
            Message {
                role: MessageRole::Tool,
                parts: vec![Part::ToolResult {
                    call: "call_1".to_owned(),
                    output: "ok".to_owned(),
                    error: None,
                }],
            },
        ],
        "the second ask is system, user, assistant, tool"
    );
    // The system text is not part of the stored conversation.
    assert!(
        output
            .conversation
            .iter()
            .all(|message| message.role != MessageRole::System),
        "no system message is stored"
    );
}

/// A context that records what it was handed and keeps only the first
/// message, so a test can see what it received and what the provider got
/// from it. A clone shares the state.
#[derive(Clone, Default)]
struct FirstMessageOnly {
    handed: Arc<std::sync::Mutex<Vec<Vec<Message>>>>,
}

impl FirstMessageOnly {
    /// What the context was handed, in order.
    fn handed(&self) -> Vec<Vec<Message>> {
        self.handed
            .lock()
            .expect("no test holds the context")
            .clone()
    }
}

impl crate::adapter::Context for FirstMessageOnly {
    fn prepare(&self, conversation: &[Message]) -> crate::adapter::BoxFut<'static, Vec<Message>> {
        self.handed
            .lock()
            .expect("no test holds the context")
            .push(conversation.to_vec());
        let kept = conversation.first().cloned().into_iter().collect();
        Box::pin(std::future::ready(kept))
    }
}

/// With a `Context`, the context is handed the conversation with the
/// system message in front, and the provider gets what the context hands
/// back.
#[test]
fn a_context_is_handed_the_system_message_in_front() {
    let store = FakeStore::new();
    let provider = ScriptedProvider::new(vec![plain_turn()]);
    let provider_handle = provider.clone();
    let context = FirstMessageOnly::default();
    let mut request = request_with(
        Vec::new(),
        &store,
        Vec::new(),
        Some("You fix tests."),
        FakeTools::new(vec![]),
        None,
        None,
    );
    request.adapters.provider = Box::new(provider);
    request.adapters.context = Some(Box::new(context.clone()));
    block_on(run(request));

    let handed = context.handed();
    assert_eq!(
        handed.first().expect("the context was handed the ask"),
        &vec![
            Message {
                role: MessageRole::System,
                parts: vec![Part::Text {
                    text: "You fix tests.".to_owned(),
                }],
            },
            Message {
                role: MessageRole::User,
                parts: vec![Part::Text {
                    text: "Fix the failing test".to_owned(),
                }],
            },
        ],
        "the context got the system message in front"
    );
    // The provider gets what the context handed back, and nothing more.
    assert_eq!(
        provider_handle.asked_with().first().expect("the first ask"),
        &vec![Message {
            role: MessageRole::System,
            parts: vec![Part::Text {
                text: "You fix tests.".to_owned(),
            }],
        }],
    );
}

/// A secret in the system text is `***` in the ask.
#[test]
fn a_secret_in_the_system_text_is_masked_in_the_ask() {
    let store = FakeStore::new();
    let provider = ScriptedProvider::new(vec![plain_turn()]);
    let provider_handle = provider.clone();
    let mut request = request_with(
        Vec::new(),
        &store,
        Vec::new(),
        Some("the key is supersecretkey42"),
        FakeTools::new(vec![]),
        None,
        None,
    );
    request.secrets = Secrets::new(["supersecretkey42"]);
    request.adapters.provider = Box::new(provider);
    block_on(run(request));

    let asked = provider_handle.asked_with();
    assert_eq!(
        asked
            .first()
            .expect("the first ask")
            .first()
            .expect("the system message"),
        &Message {
            role: MessageRole::System,
            parts: vec![Part::Text {
                text: "the key is ***".to_owned(),
            }],
        },
    );
}

/// With no `Context` adapter the provider receives the conversation as it
/// is stored.
#[test]
fn with_no_context_the_provider_receives_the_stored_conversation() {
    let store = FakeStore::new();
    let provider = ScriptedProvider::new(vec![
        ScriptedTurn::Items(vec![
            a_tool_call("call_1", "shell", "ls"),
            TurnItem::Usage {
                input: 400,
                output: 6,
                total: 406,
                cost_micros: None,
            },
        ]),
        ScriptedTurn::Items(vec![
            TurnItem::Text {
                text: "Whole.".to_owned(),
            },
            TurnItem::Usage {
                input: 320,
                output: 7,
                total: 327,
                cost_micros: None,
            },
        ]),
    ]);
    let provider_handle = provider.clone();
    let mut request = request_with(
        Vec::new(),
        &store,
        Vec::new(),
        None,
        FakeTools::new(vec![shell_spec()]),
        Some(Box::new(FakePolicy::new().with_rule(
            "shell",
            Decision::Allow {
                allowed_by: AllowedBy::Rule,
            },
        ))),
        None,
    );
    request.adapters.provider = Box::new(provider);
    block_on(run(request));

    let asked = provider_handle.asked_with();
    let second = asked.last().expect("the second ask");
    assert_eq!(second.len(), 3, "the stored conversation, whole");
    assert_eq!(
        second.first().expect("the user message").role,
        MessageRole::User
    );
}

/// Case 14: an unknown part in the conversation the run starts from is
/// still in the conversation it ends with, byte for byte.
#[test]
fn case_14_an_unknown_part_goes_through_a_run_unchanged() {
    let store = FakeStore::new();
    let raw: serde_json::Value =
        serde_json::from_str(r#"{"kind":"future.image","note":{"b":1,"a":2},"url":"x"}"#)
            .expect("the fixture parses");
    let mut request = plain_request(
        ScriptedTurn::Items(vec![
            TurnItem::Text {
                text: "Seen.".to_owned(),
            },
            TurnItem::Usage {
                input: 220,
                output: 5,
                total: 225,
                cost_micros: None,
            },
        ]),
        &store,
        Vec::new(),
        None,
    );
    request.conversation = vec![
        Message {
            role: MessageRole::User,
            parts: vec![Part::Text {
                text: "earlier question".to_owned(),
            }],
        },
        Message {
            role: MessageRole::Tool,
            parts: vec![Part::Unknown {
                kind: "future.image".to_owned(),
                raw: raw.clone(),
            }],
        },
    ];
    let output = block_on(run(request));

    assert_events_match(&store, include_str!("golden/unknown-part.jsonl"));
    let carried = output.conversation.get(1).expect("the tool message");
    assert_eq!(
        carried,
        &Message {
            role: MessageRole::Tool,
            parts: vec![Part::Unknown {
                kind: "future.image".to_owned(),
                raw: raw.clone(),
            }],
        }
    );
    // Byte for byte: the raw value writes back as the text it came in as.
    assert_eq!(
        serde_json::to_string(&raw).expect("the raw value writes back"),
        r#"{"kind":"future.image","note":{"b":1,"a":2},"url":"x"}"#,
    );
}

/// Case 17: while one sink has not finished taking an event, no later
/// event reaches any sink.
#[test]
fn case_17_no_later_event_while_a_sink_is_not_ready() {
    let journal = Journal::new();
    let store = FakeStore::new().with_journal(journal.clone());
    let quick = RecordingSink::new("a").with_journal(journal.clone());
    let gate = Arc::new(AtomicBool::new(false));
    let slow = RecordingSink::new("b")
        .waiting_for(Arc::clone(&gate))
        .with_journal(journal.clone());
    let sinks: Vec<Box<dyn EventSink>> = vec![Box::new(quick), Box::new(slow)];

    let mut request = plain_request(plain_turn(), &store, sinks, None);
    request.cancel = Cancel::new();
    let finished = std::thread::spawn(move || block_on(run(request)));

    // The first event reached the store and the quick sink; the slow sink
    // is still holding it, and nothing later has moved.
    let mut spins = 0usize;
    while !journal.entries().iter().any(|entry| entry == "a 1") {
        spins += 1;
        assert!(spins < 1_000_000, "the first event never reached sink a");
        std::thread::yield_now();
    }
    assert_eq!(
        journal.entries(),
        ["store 1", "a 1"],
        "no later event while the slow sink holds event 1"
    );

    gate.store(true, Ordering::SeqCst);
    let output = finished.join().expect("the run finished");
    assert_eq!(output.status, RunStatus::Completed);

    let mut expected = Vec::new();
    for seq in 1..=8u64 {
        for who in ["store", "a", "b"] {
            expected.push(format!("{who} {seq}"));
        }
    }
    assert_eq!(journal.entries(), expected, "the order of arrivals");
}

/// The conversation of the allowed-call run, as its events hold it.
fn allowed_run() -> (FakeStore, RunInput, crate::fakes::FakeTools) {
    let store = FakeStore::new();
    let tools = FakeTools::new(vec![shell_spec()]).with_outcome(ToolOutcome {
        output: "test result: ok. 5 passed".to_owned(),
        error: None,
        duration_ms: 2190,
        truncated: false,
    });
    let policy = FakePolicy::new().with_rule(
        "shell",
        Decision::Allow {
            allowed_by: AllowedBy::Rule,
        },
    );
    let request = request_with(
        vec![
            ScriptedTurn::Items(vec![
                a_tool_call("call_1", "shell", "cargo test"),
                TurnItem::Usage {
                    input: 812,
                    output: 10,
                    total: 822,
                    cost_micros: None,
                },
            ]),
            ScriptedTurn::Items(vec![
                TurnItem::Text {
                    text: "Done.".to_owned(),
                },
                TurnItem::Usage {
                    input: 492,
                    output: 8,
                    total: 500,
                    cost_micros: None,
                },
            ]),
        ],
        &store,
        Vec::new(),
        None,
        tools.clone(),
        Some(Box::new(policy)),
        None,
    );
    (store, request, tools)
}

/// A denial's reason is masked before it becomes the outcome: the next
/// ask and the conversation the run hands back hold `***`, not the
/// secret.
#[test]
fn a_denials_reason_is_masked_in_what_the_model_gets() {
    let store = FakeStore::new();
    let provider = ScriptedProvider::new(vec![
        ScriptedTurn::Items(vec![
            a_tool_call("call_1", "read_file", "notes.txt"),
            TurnItem::Usage {
                input: 600,
                output: 8,
                total: 608,
                cost_micros: None,
            },
        ]),
        ScriptedTurn::Items(vec![
            TurnItem::Text {
                text: "Seen.".to_owned(),
            },
            TurnItem::Usage {
                input: 300,
                output: 5,
                total: 305,
                cost_micros: None,
            },
        ]),
    ]);
    let provider_handle = provider.clone();
    let mut request = request_with(
        Vec::new(),
        &store,
        Vec::new(),
        None,
        FakeTools::new(vec![read_file_spec()]),
        Some(Box::new(FakePolicy::new().with_rule(
            "read_file",
            Decision::Deny {
                reason: "the rule says supersecretkey42 stays".to_owned(),
            },
        ))),
        None,
    );
    request.secrets = Secrets::new(["supersecretkey42"]);
    request.adapters.provider = Box::new(provider);
    let output = block_on(run(request));

    let denied = Message {
        role: MessageRole::Tool,
        parts: vec![Part::ToolResult {
            call: "call_1".to_owned(),
            output: "the rule says *** stays".to_owned(),
            error: None,
        }],
    };
    let asked = provider_handle.asked_with();
    assert_eq!(
        asked
            .last()
            .expect("the second ask")
            .get(2)
            .expect("the tool message"),
        &denied,
        "the next ask holds the masked denial"
    );
    assert_eq!(
        output.conversation.get(2).expect("the tool message"),
        &denied,
        "the handed-back conversation holds the masked denial"
    );
}

/// The model's own text is masked before it enters the conversation: the
/// next ask and the conversation the run hands back hold `***`.
#[test]
fn the_models_text_is_masked_in_the_conversation() {
    let store = FakeStore::new();
    let provider = ScriptedProvider::new(vec![
        ScriptedTurn::Items(vec![
            TurnItem::Text {
                text: "the log holds supersecretkey42".to_owned(),
            },
            a_tool_call("call_1", "shell", "ls"),
            TurnItem::Usage {
                input: 600,
                output: 8,
                total: 608,
                cost_micros: None,
            },
        ]),
        ScriptedTurn::Items(vec![
            TurnItem::Text {
                text: "Done.".to_owned(),
            },
            TurnItem::Usage {
                input: 300,
                output: 5,
                total: 305,
                cost_micros: None,
            },
        ]),
    ]);
    let provider_handle = provider.clone();
    let mut request = request_with(
        Vec::new(),
        &store,
        Vec::new(),
        None,
        FakeTools::new(vec![shell_spec()]),
        Some(Box::new(FakePolicy::new().with_rule(
            "shell",
            Decision::Allow {
                allowed_by: AllowedBy::Rule,
            },
        ))),
        None,
    );
    request.secrets = Secrets::new(["supersecretkey42"]);
    request.adapters.provider = Box::new(provider);
    let output = block_on(run(request));

    let turn = Message {
        role: MessageRole::Assistant,
        parts: vec![
            Part::Text {
                text: "the log holds ***".to_owned(),
            },
            Part::ToolCall {
                call: "call_1".to_owned(),
                tool: "shell".to_owned(),
                arguments: [("command".to_owned(), serde_json::json!("ls"))]
                    .into_iter()
                    .collect(),
            },
        ],
    };
    let asked = provider_handle.asked_with();
    assert_eq!(
        asked
            .last()
            .expect("the second ask")
            .get(1)
            .expect("the assistant message"),
        &turn,
        "the next ask holds the masked text"
    );
    assert_eq!(
        output.conversation.get(1).expect("the assistant message"),
        &turn,
        "the handed-back conversation holds the masked text"
    );
}

/// The JSON of a call's arguments is masked on the copy that is stored
/// and handed back: the next ask and the conversation hold `***`, and the
/// tool ran with the arguments as the model wrote them.
#[test]
fn a_calls_arguments_are_masked_in_the_conversation_but_not_for_the_tool() {
    let store = FakeStore::new();
    let provider = ScriptedProvider::new(vec![
        ScriptedTurn::Items(vec![
            a_tool_call("call_1", "shell", "echo supersecretkey42"),
            TurnItem::Usage {
                input: 600,
                output: 8,
                total: 608,
                cost_micros: None,
            },
        ]),
        ScriptedTurn::Items(vec![
            TurnItem::Text {
                text: "Done.".to_owned(),
            },
            TurnItem::Usage {
                input: 300,
                output: 5,
                total: 305,
                cost_micros: None,
            },
        ]),
    ]);
    let provider_handle = provider.clone();
    let tools = FakeTools::new(vec![shell_spec()]);
    let mut request = request_with(
        Vec::new(),
        &store,
        Vec::new(),
        None,
        tools.clone(),
        Some(Box::new(FakePolicy::new().with_rule(
            "shell",
            Decision::Allow {
                allowed_by: AllowedBy::Rule,
            },
        ))),
        None,
    );
    request.secrets = Secrets::new(["supersecretkey42"]);
    request.adapters.provider = Box::new(provider);
    let output = block_on(run(request));

    // The tool ran with the raw arguments.
    let ran_calls = tools.ran();
    let ran = ran_calls.first().expect("one call ran");
    assert_eq!(
        ran.arguments
            .get("command")
            .and_then(serde_json::Value::as_str),
        Some("echo supersecretkey42"),
        "the tool ran with the arguments as the model wrote them"
    );

    let mut arguments = serde_json::Map::new();
    arguments.insert("command".to_owned(), serde_json::json!("echo ***"));
    let turn = Message {
        role: MessageRole::Assistant,
        parts: vec![Part::ToolCall {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            arguments,
        }],
    };
    let asked = provider_handle.asked_with();
    assert_eq!(
        asked
            .last()
            .expect("the second ask")
            .get(1)
            .expect("the assistant message"),
        &turn,
        "the next ask holds the masked arguments"
    );
    assert_eq!(
        output.conversation.get(1).expect("the assistant message"),
        &turn,
        "the handed-back conversation holds the masked arguments"
    );
}

/// Case 16: reading the events of case 2 back gives the conversation that
/// run ended with.
#[test]
fn case_16_reading_the_events_of_case_2_back() {
    let (store, request, _) = allowed_run();
    let output = block_on(run(request));

    let events = store.events();
    let read_back =
        crate::conversation::from_events(&events).expect("the events hold a conversation");
    assert_eq!(read_back, output.conversation);
}

/// Case 19: a resumed run's `run.started` names the earlier run, its first
/// turn is asked with the conversation read back from that run, and the
/// events equal the golden file.
#[test]
fn case_19_a_resumed_run_names_the_run_it_continues() {
    let store = FakeStore::new();
    let provider = ScriptedProvider::new(vec![ScriptedTurn::Items(vec![
        TurnItem::Text {
            text: "Continuing.".to_owned(),
        },
        TurnItem::Usage {
            input: 330,
            output: 6,
            total: 336,
            cost_micros: None,
        },
    ])]);
    let provider_handle = provider.clone();
    let mut request = plain_request(ScriptedTurn::Items(vec![]), &store, Vec::new(), None);
    request.adapters.provider = Box::new(provider);
    // The conversation read back from the earlier run, its events read.
    let earlier: Vec<Event> = include_str!("golden/allowed.jsonl")
        .lines()
        .map(|line| Event::read(line).expect("the line reads"))
        .collect();
    request.conversation =
        crate::conversation::from_events(&earlier).expect("the events hold a conversation");
    request.resumed = Some(RunId::from_text("0e0c9a8b7d6e5f4a3b2c1d0e9f8a7b6c").expect("32 hex"));
    let output = block_on(run(request));

    assert_events_match(&store, include_str!("golden/resumed.jsonl"));
    let asked = provider_handle.asked_with();
    let first = asked.first().expect("the first ask");
    assert_eq!(
        first.last().expect("the run's own prompt"),
        &Message {
            role: MessageRole::User,
            parts: vec![Part::Text {
                text: "Fix the failing test".to_owned(),
            }],
        },
        "the run's own prompt comes last"
    );
    assert_eq!(
        first.len(),
        5,
        "the earlier conversation, then the run's own prompt"
    );
    assert_eq!(output.conversation.len(), 6);
}

/// A denied call reads back as the denial the model was given.
#[test]
fn a_denied_call_reads_back_as_the_denial() {
    let store = FakeStore::new();
    let request = ask_setup(&store, Some(Box::new(FakeAsk::denying())));
    let output = block_on(run(request));

    let events = store.events();
    let read_back =
        crate::conversation::from_events(&events).expect("the events hold a conversation");
    assert_eq!(read_back, output.conversation);
    let denial = read_back.get(2).expect("the tool message");
    assert_eq!(
        denial,
        &Message {
            role: MessageRole::Tool,
            parts: vec![Part::ToolResult {
                call: "call_1".to_owned(),
                output: "the person denied the call".to_owned(),
                error: None,
            }],
        }
    );
}
