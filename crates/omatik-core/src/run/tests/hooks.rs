//! The tests of hooks: the run's four moments, what a block hands the
//! model, and the cancels the hooks see.

use super::{
    a_tool_call, ask_setup, assert_events_match, plain_turn, read_file_spec, request_with,
    shell_spec,
};
use crate::adapter::{
    AdapterError, Cancel, Decision, EventSink, HookOutcome, Moment, Policy, TurnItem,
};
use crate::conversation::Part;
use crate::event::{AllowedBy, DeniedBy, HookRan, Kind, RunStatus};
use crate::fakes::{
    FakeAsk, FakeHooks, FakePolicy, FakeStore, FakeTools, RecordingSink, ScriptedProvider,
    ScriptedTurn, block_on,
};
use crate::run::{RunInput, run};
use crate::secrets::Secrets;

/// The `hook.ran` of `run-finished`.
fn the_run_finished_hook_ran(kind: &Kind) -> bool {
    matches!(kind, Kind::HookRan(ran) if ran.event == "run-finished")
}

/// The `hook.ran` of `run-started`.
fn the_run_started_hook_ran(kind: &Kind) -> bool {
    matches!(kind, Kind::HookRan(ran) if ran.event == "run-started")
}

/// The `hook.ran` events of `before-tool`, as the store holds them.
fn the_before_tool_hooks_ran(store: &FakeStore) -> Vec<HookRan> {
    store
        .events()
        .iter()
        .filter_map(|event| match event.kind() {
            Kind::HookRan(ran) if ran.event == "before-tool" => Some(ran.clone()),
            _ => None,
        })
        .collect()
}

/// The `run.completed`, whatever its status.
fn the_run_completed(kind: &Kind) -> bool {
    matches!(kind, Kind::RunCompleted(_))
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

/// The setup of the block cases with these outcomes at `before_tool`: a
/// policy that allows, a call turn, and an answer turn. The handle on
/// the provider lets a test read what the model was asked with on the
/// turn after the call.
fn block_setup_with(store: &FakeStore, outcomes: Vec<HookOutcome>) -> (RunInput, ScriptedProvider) {
    let hooks = FakeHooks::new().with_outcomes(Moment::BeforeTool, outcomes);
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

/// The setup of the block cases: a hook that blocks at `before_tool`
/// with the given reason, a policy that allows, a call turn, and an
/// answer turn. The handle on the provider lets a test read what the
/// model was asked with on the turn after the call.
fn blocked_hook_setup(store: &FakeStore, reason: Option<&str>) -> (RunInput, ScriptedProvider) {
    block_setup_with(
        store,
        vec![HookOutcome {
            hook: "scripts/gate.sh".to_owned(),
            blocked: true,
            error: reason.map(str::to_owned),
            duration_ms: 120,
        }],
    )
}

/// The `call_1` tool result the model was handed, found by the call's
/// id in the provider's last ask.
fn the_tool_result_the_model_got(provider: &ScriptedProvider) -> Part {
    let asked = provider.asked_with();
    let last = asked.last().expect("the last ask");
    last.iter()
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

    assert_events_match(&store, include_str!("../golden/hook-blocks.jsonl"));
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

/// Of several hooks that block at `before_tool`, the first one's reason
/// is what the model gets, and every hook that ran is in the events.
#[test]
fn the_first_blocking_hook_s_reason_is_what_the_model_gets() {
    let store = FakeStore::new();
    let (request, provider) = block_setup_with(
        &store,
        vec![
            HookOutcome {
                hook: "hooks/first.sh".to_owned(),
                blocked: true,
                error: Some("the first hook refused".to_owned()),
                duration_ms: 1,
            },
            HookOutcome {
                hook: "hooks/second.sh".to_owned(),
                blocked: true,
                error: Some("the second hook refused".to_owned()),
                duration_ms: 2,
            },
        ],
    );
    let output = block_on(run(request));

    assert_eq!(output.totals.denied, 1);
    assert_eq!(
        the_tool_result_the_model_got(&provider),
        Part::ToolResult {
            call: "call_1".to_owned(),
            output: "the first hook refused".to_owned(),
            error: None,
        },
        "the first blocked hook's reason is the result the model gets"
    );
    let ran_hooks: Vec<String> = store
        .events()
        .iter()
        .filter_map(|event| match event.kind() {
            Kind::HookRan(ran) => Some(ran.hook.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(ran_hooks, ["hooks/first.sh", "hooks/second.sh"]);
}

/// A hook that does not block but says something is not the reason: the
/// blocking hook's text is what the model gets.
#[test]
fn a_blocking_hook_s_text_beats_an_earlier_hook_s_error() {
    let store = FakeStore::new();
    let (request, provider) = block_setup_with(
        &store,
        vec![
            HookOutcome {
                hook: "hooks/noisy.sh".to_owned(),
                blocked: false,
                error: Some("the noisy hook complained".to_owned()),
                duration_ms: 1,
            },
            HookOutcome {
                hook: "hooks/gate.sh".to_owned(),
                blocked: true,
                error: Some("the gate refused".to_owned()),
                duration_ms: 2,
            },
        ],
    );
    let output = block_on(run(request));

    assert_eq!(output.totals.denied, 1);
    assert_eq!(
        the_tool_result_the_model_got(&provider),
        Part::ToolResult {
            call: "call_1".to_owned(),
            output: "the gate refused".to_owned(),
            error: None,
        },
        "the blocking hook's reason is the result the model gets"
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
    assert_events_match(&store, include_str!("../golden/hook-not-asked.jsonl"));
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

    assert_events_match(&store, include_str!("../golden/hooks-four-moments.jsonl"));
}

/// The setup of the failed-run cases: a policy that allows the call, a
/// call turn, then a turn whose ask fails, so the run fails on its
/// second turn. Sinks beside the store are the caller's.
fn failed_second_turn_setup(
    store: &FakeStore,
    hooks: FakeHooks,
    sinks: Vec<Box<dyn EventSink>>,
) -> RunInput {
    let policy = FakePolicy::new().with_rule(
        "shell",
        Decision::Allow {
            allowed_by: AllowedBy::Rule,
        },
    );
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
            ScriptedTurn::Fails(AdapterError::new("the endpoint did not answer")),
        ],
        store,
        sinks,
        None,
        FakeTools::new(vec![shell_spec()]),
        Some(Box::new(policy)),
        None,
    );
    request.adapters.hooks = Some(Box::new(hooks));
    request
}

/// A failed run asks its `run_finished` hooks before the two last
/// events: after the first turn's events come `hook.ran` for the
/// `run_finished` hook, the fatal `error`, and `run.completed` with
/// `failed`. The golden pins what the kinds skip: the totals, `reason:
/// null`, and the hook's fields.
#[test]
fn a_failed_run_asks_its_run_finished_hooks_before_the_two_last_events() {
    let store = FakeStore::new();
    let hooks = FakeHooks::new().with_outcomes(
        Moment::RunFinished,
        vec![HookOutcome {
            hook: "hooks/end.sh".to_owned(),
            blocked: false,
            error: None,
            duration_ms: 2,
        }],
    );
    let request = failed_second_turn_setup(&store, hooks, Vec::new());
    let output = block_on(run(request));

    assert_events_match(&store, include_str!("../golden/hooks-failed.jsonl"));
    assert_eq!(output.status, RunStatus::Failed);
    assert_eq!(
        output.failure.as_deref(),
        Some("the endpoint did not answer"),
        "the failure is the text of the error event"
    );
}

/// A failed run whose hooks set the cancel flag at `run_finished`: the
/// hooks are asked, and none starts, while the failure is still
/// reported.
#[test]
fn a_cancel_at_run_finished_starts_no_hook_on_a_failed_run() {
    let store = FakeStore::new();
    let hooks = FakeHooks::new().with_cancel_at(Moment::RunFinished);
    let hooks_handle = hooks.clone();
    let request = failed_second_turn_setup(&store, hooks, Vec::new());
    let output = block_on(run(request));

    let asked_moments: Vec<Moment> = hooks_handle
        .asked()
        .into_iter()
        .map(|(moment, _)| moment)
        .collect();
    assert_eq!(
        asked_moments,
        [
            Moment::RunStarted,
            Moment::BeforeTool,
            Moment::AfterTool,
            Moment::RunFinished
        ],
        "the hooks are asked at run_finished too"
    );
    let saw_hook = store
        .events()
        .iter()
        .any(|event| matches!(event.kind(), Kind::HookRan(_)));
    assert!(!saw_hook, "the flag is set: none starts");
    assert_eq!(output.status, RunStatus::Failed);
    match store.events().last().expect("the run wrote events").kind() {
        Kind::RunCompleted(completed) => assert_eq!(completed.status, RunStatus::Failed),
        other => panic!("the last event is {other:?}"),
    }
}

/// A sink that cannot take the `hook.ran` of a failed run's
/// `run_finished` hooks does not stop the failure from being reported:
/// the error and the end still reach the store and the other sink, and
/// the failure handed back stays the run's own.
#[test]
fn a_sink_that_cannot_take_the_hook_ran_stops_not_the_failure() {
    let store = FakeStore::new();
    let hooks = FakeHooks::new().with_outcomes(
        Moment::RunFinished,
        vec![HookOutcome {
            hook: "hooks/end.sh".to_owned(),
            blocked: false,
            error: None,
            duration_ms: 2,
        }],
    );
    let bad = RecordingSink::new("bad")
        .refusing_first_of("the hook.ran of run-finished", the_run_finished_hook_ran);
    let good = RecordingSink::new("good");
    let request = failed_second_turn_setup(
        &store,
        hooks,
        vec![Box::new(bad.clone()), Box::new(good.clone())],
    );
    let output = block_on(run(request));

    assert_eq!(output.status, RunStatus::Failed);
    assert_eq!(
        output.failure.as_deref(),
        Some("the endpoint did not answer"),
        "the run's own failure is spoken, not the sink's"
    );
    assert_eq!(
        bad.events().len(),
        8,
        "the bad sink holds every event but the hook.ran"
    );
    let held = bad.events();
    let kinds_after: Vec<&Kind> = held
        .iter()
        .rev()
        .take(2)
        .map(|event| event.kind())
        .collect();
    assert!(
        matches!(
            kinds_after.as_slice(),
            [Kind::RunCompleted(_), Kind::Error(_)]
        ),
        "the sink that failed once is handed the error and the end after it: {kinds_after:?}"
    );
    let sunk = good.events();
    assert_eq!(sunk.len(), 8, "the good sink holds the error and the end");
    let kinds: Vec<&Kind> = sunk.iter().map(|event| event.kind()).collect();
    assert!(
        matches!(
            kinds.as_slice(),
            [.., Kind::Error(_), Kind::RunCompleted(_)]
        ),
        "the error and the end, last: {kinds:?}"
    );
    assert_eq!(store.events().len(), 9, "the store holds every event");
}

/// A run that completes with one `run_finished` hook, and the given
/// sink beside the store.
fn a_completing_run_whose_sink_refuses(
    store: &FakeStore,
    sink: RecordingSink,
) -> (RunInput, FakeHooks) {
    let hooks = FakeHooks::new().with_outcomes(
        Moment::RunFinished,
        vec![HookOutcome {
            hook: "hooks/end.sh".to_owned(),
            blocked: false,
            error: None,
            duration_ms: 2,
        }],
    );
    let handle = hooks.clone();
    let sinks: Vec<Box<dyn EventSink>> = vec![Box::new(sink)];
    let mut request = hook_setup(
        store,
        hooks,
        FakeTools::new(vec![shell_spec()]),
        Some(Box::new(FakePolicy::new().with_rule(
            "shell",
            Decision::Allow {
                allowed_by: AllowedBy::Rule,
            },
        ))),
        "Done.",
    );
    request.adapters.sinks = sinks;
    (request, handle)
}

/// A run that completes, whose sink cannot take the `hook.ran` of
/// `run_finished`: the hooks are asked at `run_finished` once, the
/// store holds one such `hook.ran`, and the failure handed back is
/// there and is not the model's text.
#[test]
fn a_run_asks_its_run_finished_hooks_once_when_the_sink_refuses_the_hook_ran() {
    let store = FakeStore::new();
    let (request, hooks_handle) = a_completing_run_whose_sink_refuses(
        &store,
        RecordingSink::new("bad")
            .refusing_first_of("the hook.ran of run-finished", the_run_finished_hook_ran),
    );
    let output = block_on(run(request));

    let asked_moments: Vec<Moment> = hooks_handle
        .asked()
        .into_iter()
        .map(|(moment, _)| moment)
        .collect();
    assert_eq!(
        asked_moments,
        [
            Moment::RunStarted,
            Moment::BeforeTool,
            Moment::AfterTool,
            Moment::RunFinished
        ],
        "the hooks of run_finished are asked once"
    );
    let run_finished_hooks = store
        .events()
        .iter()
        .filter(|event| matches!(event.kind(), Kind::HookRan(ran) if ran.event == "run-finished"))
        .count();
    assert_eq!(
        run_finished_hooks, 1,
        "one hook.ran of run_finished, stored once"
    );
    let failure = output.failure.as_deref().expect("the failure is spoken");
    assert!(
        !failure.contains("Done."),
        "the failure is not the model's text: {failure}"
    );
}

/// The same run with the sink refusing `run.completed` instead: the
/// hooks are asked at `run_finished` once all the same.
#[test]
fn a_run_asks_its_run_finished_hooks_once_when_the_sink_refuses_the_end() {
    let store = FakeStore::new();
    let (request, hooks_handle) = a_completing_run_whose_sink_refuses(
        &store,
        RecordingSink::new("bad").refusing_first_of("the run.completed", the_run_completed),
    );
    block_on(run(request));

    let asked_moments: Vec<Moment> = hooks_handle
        .asked()
        .into_iter()
        .map(|(moment, _)| moment)
        .collect();
    assert_eq!(
        asked_moments,
        [
            Moment::RunStarted,
            Moment::BeforeTool,
            Moment::AfterTool,
            Moment::RunFinished
        ],
        "the hooks of run_finished are asked once"
    );
}

/// The provider fails mid-turn: with nothing scripted at
/// `run_finished`, the hooks are asked at both run moments and no
/// `hook.ran` is written.
#[test]
fn a_failed_provider_run_without_a_scripted_hook_writes_no_run_finished_hook_ran() {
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
    assert_eq!(asked_moments, [Moment::RunStarted, Moment::RunFinished]);
    let saw_hook = store
        .events()
        .iter()
        .any(|event| matches!(event.kind(), Kind::HookRan(_)));
    assert!(!saw_hook, "no hook.ran without a scripted hook");
}

/// The store keeps failing: the hooks are asked at both run moments
/// anyway — the store took `run.started`, so the run has started — and
/// with nothing scripted, no `hook.ran` is written.
#[test]
fn a_failed_store_run_without_a_scripted_hook_writes_no_run_finished_hook_ran() {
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
    assert_eq!(asked_moments, [Moment::RunStarted, Moment::RunFinished]);
    assert_eq!(
        store.events().len(),
        1,
        "the run stopped at the second save"
    );
}

/// The store refuses the `hook.ran` of `run_finished` — its seventh
/// save on this run: the hooks' answer is dropped, the pair is stored
/// in order, the two numbers follow on without a gap, and the failure
/// is the run's own.
#[test]
fn a_store_that_refuses_the_run_finished_hook_ran_leaves_the_pair_whole() {
    let store = FakeStore::new().failing_on(7);
    let hooks = FakeHooks::new().with_outcomes(
        Moment::RunFinished,
        vec![HookOutcome {
            hook: "hooks/end.sh".to_owned(),
            blocked: false,
            error: None,
            duration_ms: 2,
        }],
    );
    let request = failed_second_turn_setup(&store, hooks, Vec::new());
    let output = block_on(run(request));

    assert_eq!(output.status, RunStatus::Failed);
    assert_eq!(
        output.failure.as_deref(),
        Some("the endpoint did not answer"),
        "the failure is the run's own, not the store's"
    );
    let stored = store.events();
    let kinds: Vec<&Kind> = stored.iter().map(|event| event.kind()).collect();
    assert!(
        matches!(
            kinds.as_slice(),
            [.., Kind::Error(_), Kind::RunCompleted(_)]
        ),
        "the pair, in order, last: {kinds:?}"
    );
    let seqs: Vec<u64> = stored.iter().map(|event| event.seq()).collect();
    assert_eq!(seqs, [1, 2, 3, 4, 5, 6, 7, 8], "no gap in the numbering");
}

/// A run whose store refuses its first save never starts: the hooks of
/// `run_finished` are asked none.
#[test]
fn a_run_that_never_started_asks_no_run_finished_hooks() {
    let store = FakeStore::new().failing_on(1);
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
    assert!(
        asked_moments.is_empty(),
        "a run that never started asks no hooks: {asked_moments:?}"
    );
}

/// A hook that answers "block" at `run_finished` of a failed run: the
/// `hook.ran` says blocked, the pair is written, nothing is denied, and
/// the failure is the run's own.
#[test]
fn a_block_at_run_finished_of_a_failed_run_changes_nothing() {
    let store = FakeStore::new();
    let hooks = FakeHooks::new().with_outcomes(
        Moment::RunFinished,
        vec![HookOutcome {
            hook: "hooks/end.sh".to_owned(),
            blocked: true,
            error: Some("the hook refused".to_owned()),
            duration_ms: 2,
        }],
    );
    let request = failed_second_turn_setup(&store, hooks, Vec::new());
    let output = block_on(run(request));

    let stored = store.events();
    let saw_blocked = stored.iter().any(|event| {
        matches!(
            event.kind(),
            Kind::HookRan(ran)
                if ran.event == "run-finished" && ran.blocked && ran.hook == "hooks/end.sh"
        )
    });
    assert!(saw_blocked, "the hook.ran says blocked");
    let kinds: Vec<&Kind> = stored.iter().map(|event| event.kind()).collect();
    assert!(
        matches!(
            kinds.as_slice(),
            [.., Kind::Error(_), Kind::RunCompleted(_)]
        ),
        "the pair is written, last: {kinds:?}"
    );
    let denied = stored
        .iter()
        .any(|event| matches!(event.kind(), Kind::ToolDenied(_)));
    assert!(!denied, "nothing is denied");
    assert_eq!(output.totals.denied, 0, "nothing is denied");
    assert_eq!(
        output.failure.as_deref(),
        Some("the endpoint did not answer"),
        "the failure is the run's own"
    );
}

/// A failure inside `start()`, while the hooks of `run_started` are
/// asked (the sink refuses their `hook.ran`): `run_finished` is asked
/// once on the way out.
#[test]
fn a_failure_while_the_run_started_hooks_are_asked_asks_run_finished_once() {
    let store = FakeStore::new();
    let hooks = FakeHooks::new().with_outcomes(
        Moment::RunStarted,
        vec![HookOutcome {
            hook: "hooks/start.sh".to_owned(),
            blocked: false,
            error: None,
            duration_ms: 3,
        }],
    );
    let hooks_handle = hooks.clone();
    let bad = RecordingSink::new("bad")
        .refusing_first_of("the hook.ran of run-started", the_run_started_hook_ran);
    let sinks: Vec<Box<dyn EventSink>> = vec![Box::new(bad)];
    let mut request = request_with(
        vec![plain_turn()],
        &store,
        sinks,
        None,
        FakeTools::new(vec![]),
        None,
        None,
    );
    request.adapters.hooks = Some(Box::new(hooks));
    let output = block_on(run(request));

    let asked_moments: Vec<Moment> = hooks_handle
        .asked()
        .into_iter()
        .map(|(moment, _)| moment)
        .collect();
    assert_eq!(
        asked_moments,
        [Moment::RunStarted, Moment::RunFinished],
        "run_finished is asked once"
    );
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

/// A hook that sets the cancel flag at `run_started` ends the run before
/// the model is asked anything.
#[test]
fn a_hook_that_cancels_at_run_started_asks_the_model_nothing() {
    let store = FakeStore::new();
    let hooks = FakeHooks::new().with_cancel_at(Moment::RunStarted);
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
    request.adapters.provider = Box::new(provider);
    request.adapters.hooks = Some(Box::new(hooks));
    let output = block_on(run(request));

    assert_eq!(output.status, RunStatus::Stopped);
    assert!(
        provider_handle.asked_with().is_empty(),
        "the model is asked nothing"
    );
}

/// A hook that sets the cancel flag at `before_tool` and does not block
/// stops the call before the tool runs: no `tool.result`, and the run
/// ends stopped. The flag is looked at when the hooks come back, so the
/// `hook.ran` of the hook that set it is in the store first.
#[test]
fn a_cancel_at_before_tool_stops_the_call_before_the_tool_runs() {
    let store = FakeStore::new();
    let tools = FakeTools::new(vec![shell_spec()]);
    let hooks = FakeHooks::new()
        .with_cancel_at(Moment::BeforeTool)
        .with_outcomes(
            Moment::BeforeTool,
            vec![HookOutcome {
                hook: "hooks/gate.sh".to_owned(),
                blocked: false,
                error: None,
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
        "Done.",
    );
    let output = block_on(run(request));

    assert_eq!(output.status, RunStatus::Stopped);
    assert!(tools.ran().is_empty(), "the tool never runs");
    assert_eq!(
        the_before_tool_hooks_ran(&store),
        vec![HookRan {
            hook: "hooks/gate.sh".to_owned(),
            event: "before-tool".to_owned(),
            blocked: false,
            error: None,
            duration_ms: 120,
        }],
        "the hook.ran of the hook that set the flag is in the store"
    );
    let saw_result = store
        .events()
        .iter()
        .any(|event| matches!(event.kind(), Kind::ToolResult(_)));
    assert!(!saw_result, "no tool.result follows a cut call");
}

/// The same cancel with a block: the flag is looked at first, so there
/// is no `tool.denied` either, and nothing of the tool follows. The block
/// itself is in `hook.ran`, and goes no further.
#[test]
fn a_cancel_at_before_tool_beats_a_block() {
    let store = FakeStore::new();
    let tools = FakeTools::new(vec![shell_spec()]);
    let hooks = FakeHooks::new()
        .with_cancel_at(Moment::BeforeTool)
        .with_outcomes(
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
        "Done.",
    );
    let output = block_on(run(request));

    assert_eq!(output.status, RunStatus::Stopped);
    assert!(tools.ran().is_empty(), "the tool never runs");
    assert_eq!(
        the_before_tool_hooks_ran(&store),
        vec![HookRan {
            hook: "scripts/gate.sh".to_owned(),
            event: "before-tool".to_owned(),
            blocked: true,
            error: Some("the hook refused".to_owned()),
            duration_ms: 120,
        }],
        "the block is in hook.ran, and the store holds nothing else of it"
    );
    let saw_denied = store
        .events()
        .iter()
        .any(|event| matches!(event.kind(), Kind::ToolDenied(_)));
    let saw_result = store
        .events()
        .iter()
        .any(|event| matches!(event.kind(), Kind::ToolResult(_)));
    assert!(!saw_denied, "the flag is looked at before any block");
    assert!(!saw_result, "no tool.result follows a cut call");
}

/// A cancel flag that is up before the hooks of `before_tool` would be
/// asked: a rule allows the call, and the policy sets the flag while it
/// decides. The call ends there. The hooks are asked nothing at
/// `before_tool`, though a hook is scripted there; no `hook.ran` of
/// `before-tool` is in the store; the call is neither denied nor run;
/// and the run ends stopped.
#[test]
fn a_cancel_flag_up_before_the_before_tool_hooks_asks_the_hooks_nothing() {
    let store = FakeStore::new();
    let tools = FakeTools::new(vec![shell_spec()]);
    let hooks = FakeHooks::new().with_outcomes(
        Moment::BeforeTool,
        vec![HookOutcome {
            hook: "hooks/gate.sh".to_owned(),
            blocked: false,
            error: None,
            duration_ms: 120,
        }],
    );
    let hooks_handle = hooks.clone();
    let cancel = Cancel::new();
    let policy = FakePolicy::new()
        .with_rule(
            "shell",
            Decision::Allow {
                allowed_by: AllowedBy::Rule,
            },
        )
        .with_cancel_on_decide(cancel.clone());
    let mut request = hook_setup(
        &store,
        hooks,
        tools.clone(),
        Some(Box::new(policy)),
        "Done.",
    );
    request.cancel = cancel;
    let output = block_on(run(request));

    assert_eq!(output.status, RunStatus::Stopped);
    assert!(tools.ran().is_empty(), "the tool never runs");
    let asked_moments: Vec<Moment> = hooks_handle
        .asked()
        .into_iter()
        .map(|(moment, _)| moment)
        .collect();
    assert_eq!(
        asked_moments,
        [Moment::RunStarted, Moment::RunFinished],
        "the hooks are asked nothing at before_tool"
    );
    assert!(
        the_before_tool_hooks_ran(&store).is_empty(),
        "no hook.ran of before-tool is in the store"
    );
    let saw_denied = store
        .events()
        .iter()
        .any(|event| matches!(event.kind(), Kind::ToolDenied(_)));
    let saw_result = store
        .events()
        .iter()
        .any(|event| matches!(event.kind(), Kind::ToolResult(_)));
    assert!(!saw_denied, "the call is not denied");
    assert!(!saw_result, "the call does not run");
}
