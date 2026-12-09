//! The cases of the run loop, each against its golden file. The tests are
//! named `case_<number>_<name>`, as the chunk numbers them.

use crate::adapter::{Cancel, EventSink, Instructions, TurnItem};
use crate::conversation::{Message, Part, Role as MessageRole};
use crate::event::{Kind, Role as PromptRole, RunStatus};
use crate::fakes::{
    FakeClock, FakeInstructions, FakeStore, FakeTools, Journal, RecordingSink, ScriptedProvider,
    ScriptedTurn, block_on,
};
use crate::run::{Adapters, RunId, RunInput, run};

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

/// A run request for the plain-answer setup: the scripted turn, the store,
/// the optional system text, and any sinks beside the store.
fn plain_request(
    turn: ScriptedTurn,
    store: &FakeStore,
    sinks: Vec<Box<dyn EventSink>>,
    system_text: Option<&str>,
) -> RunInput {
    RunInput {
        adapters: Adapters {
            provider: Box::new(ScriptedProvider::new(vec![turn])),
            tools: Box::new(FakeTools::new(vec![])),
            store: Box::new(store.clone()),
            sinks,
            policy: None,
            ask: None,
            hooks: None,
            instructions: system_text
                .map(|text| Box::new(FakeInstructions::text(text)) as Box<dyn Instructions>),
            context: None,
        },
        prompt: "Fix the failing test".to_owned(),
        run: RunId::from_text(RUN_ID).expect("32 hex characters"),
        cwd: "/home/me/app".to_owned(),
        model: "qwen3:8b".to_owned(),
        turn_limit: 50,
        clock: Box::new(FakeClock::at(1_765_300_000_000)),
        cancel: Cancel::new(),
    }
}

/// Case 1, a plain answer: the events equal the golden file, line for
/// line.
#[test]
fn case_1_plain_answer() {
    let store = FakeStore::new();
    let request = plain_request(plain_turn(), &store, Vec::new(), Some("You fix tests."));
    block_on(run(request));

    let expected = include_str!("golden/plain.jsonl");
    let written: Vec<String> = store
        .events()
        .iter()
        .map(|event| event.to_line().expect("a stored event writes back"))
        .collect();
    for (ordinal, (expected_line, written_line)) in expected.lines().zip(written.iter()).enumerate()
    {
        assert_eq!(
            written_line,
            expected_line,
            "line {} of the golden file",
            ordinal.checked_add(1).expect("a few lines")
        );
    }
    assert_eq!(
        written.len(),
        expected.lines().count(),
        "the run wrote a different number of events"
    );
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
