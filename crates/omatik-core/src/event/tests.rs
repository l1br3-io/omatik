//! The tests of the event module. They read the lines they check from the
//! written text, never from the types.

use super::*;

fn first_line() -> &'static str {
    EXAMPLE_RUN.lines().next().unwrap()
}

fn line(number: usize) -> &'static str {
    EXAMPLE_RUN
        .lines()
        .nth(number.checked_sub(1).expect("line numbers start at 1"))
        .unwrap()
}

fn run_id() -> String {
    "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b".to_owned()
}

/// The field names of the line the event writes, in the order written.
fn written_keys(event: &Event) -> Vec<String> {
    let parsed: serde_json::Value = serde_json::from_str(&event.to_line().unwrap()).unwrap();
    parsed.as_object().unwrap().keys().cloned().collect()
}

fn run_started() -> Event {
    Event::new(
        run_id(),
        1,
        1_765_300_000_123,
        Kind::RunStarted(RunStarted {
            cwd: "/home/me/app".to_owned(),
            model: "qwen3:8b".to_owned(),
            resumed: None,
        }),
    )
}

fn arguments(command: &str) -> serde_json::Map<String, Value> {
    [("command".to_owned(), Value::from(command))]
        .into_iter()
        .collect()
}

#[test]
fn writes_the_first_line_of_the_example_byte_for_byte() {
    assert_eq!(run_started().to_line().unwrap(), first_line());
}

#[test]
fn run_started_writes_exactly_the_fields_of_the_table() {
    assert_eq!(
        written_keys(&run_started()),
        ["v", "run", "seq", "at", "kind", "cwd", "model", "resumed"]
    );
}

#[test]
fn a_written_line_reads_back_to_the_same_bytes() {
    let event = Event::read(first_line()).unwrap();
    assert_eq!(event.to_line().unwrap(), first_line());
}

/// The common fields come first in what `to_line` writes, for a kind
/// without `call` and for one with it. The order is checked on the line
/// the code writes, not on the golden text it must match anyway.
#[test]
fn the_common_fields_come_first_in_order() {
    let parsed: serde_json::Value =
        serde_json::from_str(&run_started().to_line().unwrap()).unwrap();
    let keys: Vec<&str> = parsed
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let first_five: Vec<&str> = keys.iter().take(5).copied().collect();
    assert_eq!(first_five, ["v", "run", "seq", "at", "kind"]);

    let with_call = Event::new(
        run_id(),
        4,
        1_765_300_000_901,
        Kind::ToolCall(ToolCall {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            arguments: arguments("cargo test"),
        }),
    );
    let parsed: serde_json::Value = serde_json::from_str(&with_call.to_line().unwrap()).unwrap();
    let keys: Vec<&str> = parsed
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let first_six: Vec<&str> = keys.iter().take(6).copied().collect();
    assert_eq!(first_six, ["v", "run", "seq", "at", "kind", "call"]);
}

#[test]
fn the_example_run_constant_is_the_golden_file() {
    assert_eq!(EXAMPLE_RUN, include_str!("golden/example.jsonl"));
    assert_eq!(EXAMPLE_RUN.lines().count(), 10);
    assert!(EXAMPLE_RUN.starts_with("{\"v\":1"));
}

#[test]
fn prompt_writes_exactly_the_fields_of_the_table() {
    let event = Event::new(
        run_id(),
        2,
        1_765_300_000_124,
        Kind::Prompt(Prompt {
            role: Role::User,
            text: "Fix the failing test".to_owned(),
        }),
    );
    assert_eq!(
        written_keys(&event),
        ["v", "run", "seq", "at", "kind", "role", "text"]
    );
}

#[test]
fn message_delta_writes_exactly_the_fields_of_the_table() {
    let event = Event::new(
        run_id(),
        3,
        1_765_300_000_900,
        Kind::MessageDelta(MessageDelta {
            text: "All ".to_owned(),
        }),
    );
    assert_eq!(
        written_keys(&event),
        ["v", "run", "seq", "at", "kind", "text"]
    );
}

#[test]
fn message_completed_writes_exactly_the_fields_of_the_table() {
    let event = Event::new(
        run_id(),
        3,
        1_765_300_000_900,
        Kind::MessageCompleted(MessageCompleted {
            text: String::new(),
        }),
    );
    assert_eq!(
        written_keys(&event),
        ["v", "run", "seq", "at", "kind", "text"]
    );
}

#[test]
fn prompt_writes_line_2_of_the_example_byte_for_byte() {
    let event = Event::new(
        run_id(),
        2,
        1_765_300_000_124,
        Kind::Prompt(Prompt {
            role: Role::User,
            text: "Fix the failing test".to_owned(),
        }),
    );
    assert_eq!(event.to_line().unwrap(), line(2));
}

#[test]
fn message_completed_writes_line_3_of_the_example_byte_for_byte() {
    let event = Event::new(
        run_id(),
        3,
        1_765_300_000_900,
        Kind::MessageCompleted(MessageCompleted {
            text: String::new(),
        }),
    );
    assert_eq!(event.to_line().unwrap(), line(3));
}

#[test]
fn message_completed_writes_line_9_of_the_example_byte_for_byte() {
    let event = Event::new(
        run_id(),
        9,
        1_765_300_007_100,
        Kind::MessageCompleted(MessageCompleted {
            text: "All five tests pass now.".to_owned(),
        }),
    );
    assert_eq!(event.to_line().unwrap(), line(9));
}

#[test]
fn each_new_kind_is_equal_after_a_round_trip() {
    let prompt = Event::new(
        run_id(),
        2,
        1_765_300_000_124,
        Kind::Prompt(Prompt {
            role: Role::System,
            text: "You fix tests.".to_owned(),
        }),
    );
    assert_eq!(Event::read(&prompt.to_line().unwrap()).unwrap(), prompt);

    let delta = Event::new(
        run_id(),
        3,
        1_765_300_000_900,
        Kind::MessageDelta(MessageDelta {
            text: "All ".to_owned(),
        }),
    );
    assert_eq!(Event::read(&delta.to_line().unwrap()).unwrap(), delta);

    let completed = Event::new(
        run_id(),
        9,
        1_765_300_007_100,
        Kind::MessageCompleted(MessageCompleted {
            text: "All five tests pass now.".to_owned(),
        }),
    );
    assert_eq!(
        Event::read(&completed.to_line().unwrap()).unwrap(),
        completed
    );
}

#[test]
fn a_role_other_than_system_or_user_is_a_reading_error() {
    let run = run_id();
    let line = format!(
        "{{\"v\":1,\"run\":\"{run}\",\"seq\":1,\"at\":5,\"kind\":\"prompt\",\"role\":\"assistant\",\"text\":\"hi\"}}"
    );
    assert!(matches!(Event::read(&line), Err(EventError::Json(_))));
}

#[test]
fn tool_call_writes_exactly_the_fields_of_the_table() {
    let event = Event::new(
        run_id(),
        4,
        1_765_300_000_901,
        Kind::ToolCall(ToolCall {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            arguments: arguments("cargo test"),
        }),
    );
    assert_eq!(
        written_keys(&event),
        ["v", "run", "seq", "at", "kind", "call", "tool", "arguments"]
    );
}

#[test]
fn permission_asked_writes_exactly_the_fields_of_the_table() {
    let event = Event::new(
        run_id(),
        5,
        1_765_300_000_901,
        Kind::PermissionAsked(PermissionAsked {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            arguments: arguments("cargo test"),
            rule: Rule::Default,
        }),
    );
    assert_eq!(
        written_keys(&event),
        [
            "v",
            "run",
            "seq",
            "at",
            "kind",
            "call",
            "tool",
            "arguments",
            "rule"
        ]
    );
}

#[test]
fn permission_answered_writes_exactly_the_fields_of_the_table() {
    let event = Event::new(
        run_id(),
        6,
        1_765_300_003_210,
        Kind::PermissionAnswered(PermissionAnswered {
            call: "call_1".to_owned(),
            answer: Answer::Allow,
        }),
    );
    assert_eq!(
        written_keys(&event),
        ["v", "run", "seq", "at", "kind", "call", "answer"]
    );
}

#[test]
fn tool_result_writes_exactly_the_fields_of_the_table() {
    let event = Event::new(
        run_id(),
        7,
        1_765_300_005_400,
        Kind::ToolResult(ToolResult {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            output: "test result: ok. 5 passed".to_owned(),
            error: None,
            duration_ms: 2190,
            truncated: false,
            allowed_by: AllowedBy::Ask,
        }),
    );
    assert_eq!(
        written_keys(&event),
        [
            "v",
            "run",
            "seq",
            "at",
            "kind",
            "call",
            "tool",
            "output",
            "error",
            "duration_ms",
            "truncated",
            "allowed_by"
        ]
    );
}

#[test]
fn tool_denied_writes_exactly_the_fields_of_the_table() {
    let event = Event::new(
        run_id(),
        7,
        1_765_300_005_400,
        Kind::ToolDenied(ToolDenied {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            by: DeniedBy::Hook,
            reason: "the hook said no".to_owned(),
        }),
    );
    assert_eq!(
        written_keys(&event),
        [
            "v", "run", "seq", "at", "kind", "call", "tool", "by", "reason"
        ]
    );
}

#[test]
fn tool_call_writes_line_4_of_the_example_byte_for_byte() {
    let event = Event::new(
        run_id(),
        4,
        1_765_300_000_901,
        Kind::ToolCall(ToolCall {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            arguments: arguments("cargo test"),
        }),
    );
    assert_eq!(event.to_line().unwrap(), line(4));
}

#[test]
fn permission_asked_writes_line_5_of_the_example_byte_for_byte() {
    let event = Event::new(
        run_id(),
        5,
        1_765_300_000_901,
        Kind::PermissionAsked(PermissionAsked {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            arguments: arguments("cargo test"),
            rule: Rule::Default,
        }),
    );
    assert_eq!(event.to_line().unwrap(), line(5));
}

#[test]
fn permission_answered_writes_line_6_of_the_example_byte_for_byte() {
    let event = Event::new(
        run_id(),
        6,
        1_765_300_003_210,
        Kind::PermissionAnswered(PermissionAnswered {
            call: "call_1".to_owned(),
            answer: Answer::Allow,
        }),
    );
    assert_eq!(event.to_line().unwrap(), line(6));
}

#[test]
fn tool_result_writes_line_7_of_the_example_byte_for_byte() {
    let event = Event::new(
        run_id(),
        7,
        1_765_300_005_400,
        Kind::ToolResult(ToolResult {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            output: "test result: ok. 5 passed".to_owned(),
            error: None,
            duration_ms: 2190,
            truncated: false,
            allowed_by: AllowedBy::Ask,
        }),
    );
    assert_eq!(event.to_line().unwrap(), line(7));
}

#[test]
fn each_tool_kind_is_equal_after_a_round_trip() {
    let tool_call = Event::new(
        run_id(),
        4,
        1_765_300_000_901,
        Kind::ToolCall(ToolCall {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            arguments: arguments("cargo test"),
        }),
    );
    assert_eq!(
        Event::read(&tool_call.to_line().unwrap()).unwrap(),
        tool_call
    );

    let asked = Event::new(
        run_id(),
        5,
        1_765_300_000_901,
        Kind::PermissionAsked(PermissionAsked {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            arguments: arguments("cargo test"),
            rule: Rule::Number(3),
        }),
    );
    assert_eq!(Event::read(&asked.to_line().unwrap()).unwrap(), asked);

    let answered = Event::new(
        run_id(),
        6,
        1_765_300_003_210,
        Kind::PermissionAnswered(PermissionAnswered {
            call: "call_1".to_owned(),
            answer: Answer::Deny,
        }),
    );
    assert_eq!(Event::read(&answered.to_line().unwrap()).unwrap(), answered);

    let result = Event::new(
        run_id(),
        7,
        1_765_300_005_400,
        Kind::ToolResult(ToolResult {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            output: "test result: ok. 5 passed".to_owned(),
            error: Some("one test failed".to_owned()),
            duration_ms: 2190,
            truncated: true,
            allowed_by: AllowedBy::Rule,
        }),
    );
    assert_eq!(Event::read(&result.to_line().unwrap()).unwrap(), result);

    let denied = Event::new(
        run_id(),
        8,
        1_765_300_005_400,
        Kind::ToolDenied(ToolDenied {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            by: DeniedBy::Policy,
            reason: "rule 3 denies shell".to_owned(),
        }),
    );
    assert_eq!(Event::read(&denied.to_line().unwrap()).unwrap(), denied);
}

#[test]
fn rule_reads_as_a_number_or_as_the_word_default() {
    let numbered = Event::new(
        run_id(),
        5,
        1_765_300_000_901,
        Kind::PermissionAsked(PermissionAsked {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            arguments: arguments("cargo test"),
            rule: Rule::Number(3),
        }),
    );
    match Event::read(&numbered.to_line().unwrap()).unwrap().kind() {
        Kind::PermissionAsked(fields) => assert_eq!(fields.rule, Rule::Number(3)),
        other => panic!("wrong kind: {other:?}"),
    }

    let defaulted = Event::new(
        run_id(),
        5,
        1_765_300_000_901,
        Kind::PermissionAsked(PermissionAsked {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            arguments: arguments("cargo test"),
            rule: Rule::Default,
        }),
    );
    match Event::read(&defaulted.to_line().unwrap()).unwrap().kind() {
        Kind::PermissionAsked(fields) => assert_eq!(fields.rule, Rule::Default),
        other => panic!("wrong kind: {other:?}"),
    }
}

/// The rule's number counts from 1: 0 is outside the rule's set.
#[test]
fn a_rule_number_of_zero_is_a_reading_error() {
    let run = run_id();
    let line = format!(
        "{{\"v\":1,\"run\":\"{run}\",\"seq\":5,\"at\":7,\"kind\":\"permission.asked\",\"call\":\"call_1\",\"tool\":\"shell\",\"arguments\":{{}},\"rule\":0}}"
    );
    match Event::read(&line) {
        Err(EventError::Json(e)) => assert!(e.to_string().contains("rule"), "{e}"),
        other => panic!("rule 0 read as {other:?}"),
    }
}

/// The text an error shows holds no control character: a role with a
/// newline and an escape byte in it cannot feed fake log lines or terminal
/// escapes to a program that prints the error.
#[test]
fn an_error_text_holds_no_control_character() {
    let run = run_id();
    let line = format!(
        "{{\"v\":1,\"run\":\"{run}\",\"seq\":2,\"at\":5,\"kind\":\"prompt\",\"role\":\"x\\n\\u001b[31m\",\"text\":\"hi\"}}"
    );
    let message = Event::read(&line).unwrap_err().to_string();
    assert!(!message.contains('\n'), "{message:?}");
    assert!(!message.contains('\u{1b}'), "{message:?}");
    assert!(message.contains("\\n"), "{message:?}");
    assert!(message.contains("\\u{1b}"), "{message:?}");
}

/// The text an error shows holds no format character either: U+202E would
/// read the rest of the line reversed on a terminal, and U+200B and U+FEFF
/// are characters a reader does not see. Each comes out as its escape, the
/// way a control character does.
#[test]
fn an_error_text_holds_no_format_character() {
    let line = "{\"v\":1,\"kind\":\"pro\\u202em\\u200bp\\ufefft\"}";
    assert_eq!(
        Event::read(line).unwrap_err().to_string(),
        "event line of kind `pro\\u{202e}m\\u{200b}p\\u{feff}t` has no usable `run`"
    );
}

/// A combining mark, a quote and a backslash are no format character and
/// stay as they are: they are part of honest text, and none of them
/// changes how a line reads.
#[test]
fn a_combining_mark_quotes_and_a_backslash_stay_as_they_are() {
    let line = "{\"v\":1,\"kind\":\"caf\\u0301 \\\"x\\\" \\\\ y\"}";
    assert_eq!(
        Event::read(line).unwrap_err().to_string(),
        "event line of kind `caf\u{301} \"x\" \\ y` has no usable `run`"
    );
}

/// The table of format characters is whole, by what the toolchain says of
/// its own: `unicode_data.rs` names 170 code points in 21 ranges, from
/// U+00AD to the one before U+E0080, and `char::escape_debug` writes each
/// of them as an escape. A range taken out of the table, or one put in,
/// turns this red on the counts, and a character put in that the toolchain
/// prints as it is turns it red on the escape.
#[test]
fn the_table_of_format_characters_is_whole() {
    let characters: Vec<char> = FORMAT_CHARACTERS
        .iter()
        .flat_map(|range| range.clone())
        .collect();
    assert_eq!(FORMAT_CHARACTERS.len(), 21, "ranges");
    assert_eq!(characters.len(), 170, "characters");
    assert_eq!(characters.first(), Some(&'\u{ad}'));
    assert_eq!(characters.last(), Some(&'\u{e007f}'));
    for character in &characters {
        assert_ne!(
            character.escape_debug().collect::<String>(),
            character.to_string(),
            "{character:?} is written as it is"
        );
    }
}

/// A value an error repeats does not set the text's length: 50,000
/// characters come back as at most 240, ending with the `...` of a cut.
#[test]
fn a_long_value_in_an_error_is_cut_at_the_limit() {
    let run = run_id();
    let role = "a".repeat(50_000);
    let line = format!(
        "{{\"v\":1,\"run\":\"{run}\",\"seq\":2,\"at\":5,\"kind\":\"prompt\",\"role\":\"{role}\",\"text\":\"hi\"}}"
    );
    let message = Event::read(&line).unwrap_err().to_string();
    assert!(
        message.chars().count() <= 240,
        "{}",
        message.chars().count()
    );
    assert!(message.ends_with("..."));
}

/// Text with nothing to escape keeps serde's own quoting and the module's
/// own wording, letter for letter.
#[test]
fn an_error_with_nothing_to_escape_is_unchanged() {
    let run = run_id();
    let no_seq = format!(
        "{{\"v\":1,\"run\":\"{run}\",\"at\":5,\"kind\":\"prompt\",\"role\":\"user\",\"text\":\"hi\"}}"
    );
    assert_eq!(
        Event::read(&no_seq).unwrap_err().to_string(),
        "event line of kind `prompt` has no usable `seq`"
    );

    let arguments_line = format!(
        "{{\"v\":1,\"run\":\"{run}\",\"seq\":4,\"at\":5,\"kind\":\"tool.call\",\"call\":\"call_1\",\"tool\":\"shell\",\"arguments\":\"x\"}}"
    );
    let message = Event::read(&arguments_line).unwrap_err().to_string();
    assert!(message.contains("string \"x\""), "{message:?}");
}

#[test]
fn a_word_outside_the_three_of_by_is_a_reading_error() {
    let run = run_id();
    let line = format!(
        "{{\"v\":1,\"run\":\"{run}\",\"seq\":1,\"at\":5,\"kind\":\"tool.denied\",\"call\":\"call_1\",\"tool\":\"shell\",\"by\":\"banana\",\"reason\":\"no\"}}"
    );
    assert!(matches!(Event::read(&line), Err(EventError::Json(_))));
}

#[test]
fn a_word_outside_the_three_of_allowed_by_is_a_reading_error() {
    let run = run_id();
    let line = format!(
        "{{\"v\":1,\"run\":\"{run}\",\"seq\":1,\"at\":5,\"kind\":\"tool.result\",\"call\":\"call_1\",\"tool\":\"shell\",\"output\":\"\",\"error\":null,\"duration_ms\":1,\"truncated\":false,\"allowed_by\":\"banana\"}}"
    );
    assert!(matches!(Event::read(&line), Err(EventError::Json(_))));
}

#[test]
fn usage_writes_exactly_the_fields_of_the_table() {
    let event = Event::new(
        run_id(),
        8,
        1_765_300_005_401,
        Kind::Usage(Usage {
            input: 812,
            output: 96,
            total: 908,
            cost_micros: None,
        }),
    );
    assert_eq!(
        written_keys(&event),
        [
            "v",
            "run",
            "seq",
            "at",
            "kind",
            "input",
            "output",
            "total",
            "cost_micros"
        ]
    );
}

#[test]
fn hook_ran_writes_exactly_the_fields_of_the_table() {
    let event = Event::new(
        run_id(),
        9,
        1_765_300_007_100,
        Kind::HookRan(HookRan {
            hook: "scripts/gate.sh".to_owned(),
            event: "before-tool".to_owned(),
            blocked: false,
            error: None,
            duration_ms: 120,
        }),
    );
    assert_eq!(
        written_keys(&event),
        [
            "v",
            "run",
            "seq",
            "at",
            "kind",
            "hook",
            "event",
            "blocked",
            "error",
            "duration_ms"
        ]
    );
}

#[test]
fn error_writes_exactly_the_fields_of_the_table() {
    let event = Event::new(
        run_id(),
        9,
        1_765_300_007_100,
        Kind::Error(ErrorEvent {
            message: "the endpoint did not answer".to_owned(),
            fatal: true,
        }),
    );
    assert_eq!(
        written_keys(&event),
        ["v", "run", "seq", "at", "kind", "message", "fatal"]
    );
}

#[test]
fn run_completed_writes_exactly_the_fields_of_the_table() {
    let event = Event::new(
        run_id(),
        10,
        1_765_300_007_102,
        Kind::RunCompleted(RunCompleted {
            status: RunStatus::Completed,
            reason: None,
            turns: 2,
            calls: 1,
            denied: 0,
            input: 1304,
            output: 150,
            cost_micros: None,
        }),
    );
    assert_eq!(
        written_keys(&event),
        [
            "v",
            "run",
            "seq",
            "at",
            "kind",
            "status",
            "reason",
            "turns",
            "calls",
            "denied",
            "input",
            "output",
            "cost_micros"
        ]
    );
}

#[test]
fn usage_writes_line_8_of_the_example_byte_for_byte() {
    let event = Event::new(
        run_id(),
        8,
        1_765_300_005_401,
        Kind::Usage(Usage {
            input: 812,
            output: 96,
            total: 908,
            cost_micros: None,
        }),
    );
    assert_eq!(event.to_line().unwrap(), line(8));
}

#[test]
fn run_completed_writes_line_10_of_the_example_byte_for_byte() {
    let event = Event::new(
        run_id(),
        10,
        1_765_300_007_102,
        Kind::RunCompleted(RunCompleted {
            status: RunStatus::Completed,
            reason: None,
            turns: 2,
            calls: 1,
            denied: 0,
            input: 1304,
            output: 150,
            cost_micros: None,
        }),
    );
    assert_eq!(event.to_line().unwrap(), line(10));
}

/// One event of each kind, beside the kind's name as the line spells it.
fn one_of_each_kind() -> Vec<(&'static str, Event)> {
    vec![
        ("run.started", run_started()),
        (
            "prompt",
            Event::new(
                run_id(),
                2,
                1_765_300_000_124,
                Kind::Prompt(Prompt {
                    role: Role::User,
                    text: "Fix the failing test".to_owned(),
                }),
            ),
        ),
        (
            "message.delta",
            Event::new(
                run_id(),
                3,
                1_765_300_000_900,
                Kind::MessageDelta(MessageDelta {
                    text: "All ".to_owned(),
                }),
            ),
        ),
        (
            "message.completed",
            Event::new(
                run_id(),
                3,
                1_765_300_000_900,
                Kind::MessageCompleted(MessageCompleted {
                    text: "All five tests pass now.".to_owned(),
                }),
            ),
        ),
        (
            "tool.call",
            Event::new(
                run_id(),
                4,
                1_765_300_000_901,
                Kind::ToolCall(ToolCall {
                    call: "call_1".to_owned(),
                    tool: "shell".to_owned(),
                    arguments: arguments("cargo test"),
                }),
            ),
        ),
        (
            "permission.asked",
            Event::new(
                run_id(),
                5,
                1_765_300_000_901,
                Kind::PermissionAsked(PermissionAsked {
                    call: "call_1".to_owned(),
                    tool: "shell".to_owned(),
                    arguments: arguments("cargo test"),
                    rule: Rule::Default,
                }),
            ),
        ),
        (
            "permission.answered",
            Event::new(
                run_id(),
                6,
                1_765_300_003_210,
                Kind::PermissionAnswered(PermissionAnswered {
                    call: "call_1".to_owned(),
                    answer: Answer::Allow,
                }),
            ),
        ),
        (
            "tool.result",
            Event::new(
                run_id(),
                7,
                1_765_300_005_400,
                Kind::ToolResult(ToolResult {
                    call: "call_1".to_owned(),
                    tool: "shell".to_owned(),
                    output: "test result: ok. 5 passed".to_owned(),
                    error: None,
                    duration_ms: 2190,
                    truncated: false,
                    allowed_by: AllowedBy::Ask,
                }),
            ),
        ),
        (
            "tool.denied",
            Event::new(
                run_id(),
                7,
                1_765_300_005_400,
                Kind::ToolDenied(ToolDenied {
                    call: "call_1".to_owned(),
                    tool: "shell".to_owned(),
                    by: DeniedBy::Policy,
                    reason: "rule 3 denies shell".to_owned(),
                }),
            ),
        ),
        (
            "usage",
            Event::new(
                run_id(),
                8,
                1_765_300_005_401,
                Kind::Usage(Usage {
                    input: 812,
                    output: 96,
                    total: 908,
                    cost_micros: Some(1234),
                }),
            ),
        ),
        (
            "hook.ran",
            Event::new(
                run_id(),
                9,
                1_765_300_007_100,
                Kind::HookRan(HookRan {
                    hook: "scripts/gate.sh".to_owned(),
                    event: "before-tool".to_owned(),
                    blocked: true,
                    error: Some("the hook refused".to_owned()),
                    duration_ms: 120,
                }),
            ),
        ),
        (
            "error",
            Event::new(
                run_id(),
                9,
                1_765_300_007_100,
                Kind::Error(ErrorEvent {
                    message: "the endpoint did not answer".to_owned(),
                    fatal: false,
                }),
            ),
        ),
        (
            "run.completed",
            Event::new(
                run_id(),
                10,
                1_765_300_007_102,
                Kind::RunCompleted(RunCompleted {
                    status: RunStatus::Stopped,
                    reason: Some("stopped by the user".to_owned()),
                    turns: 2,
                    calls: 1,
                    denied: 1,
                    input: 1304,
                    output: 150,
                    cost_micros: Some(1234),
                }),
            ),
        ),
    ]
}

#[test]
fn all_thirteen_kinds_write_their_name_and_read_back() {
    for (name, event) in one_of_each_kind() {
        let written = event.to_line().unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&written).unwrap();
        let written_kind = parsed
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .unwrap();
        assert_eq!(written_kind, name);
        assert_eq!(Event::read(&written).unwrap(), event);
    }
}

/// The five kinds that carry `call` give its id through
/// [`Event::call`]; the other eight and an unknown kind give none.
#[test]
fn call_gives_the_id_of_the_five_kinds_that_carry_one() {
    for (name, event) in one_of_each_kind() {
        let read_back = Event::read(&event.to_line().unwrap()).unwrap();
        let expected = if CALL_KINDS.contains(&name) {
            Some("call_1")
        } else {
            None
        };
        assert_eq!(read_back.call(), expected, "{name} reports the wrong call");
    }

    let unknown = Event::read(NEWER_KIND_LINE).unwrap();
    assert_eq!(unknown.call(), None);
}

/// The text of the error a line that must not read gives. It panics when
/// the line reads after all.
fn read_error(line: &str) -> String {
    match Event::read(line) {
        Err(e) => e.to_string(),
        Ok(event) => panic!("the line read as {event:?}"),
    }
}

/// A line that is not one JSON object is not an event line, whatever it
/// holds instead.
#[test]
fn a_line_that_is_not_an_object_is_a_reading_error() {
    assert!(
        read_error("5").contains("not one JSON object"),
        "{}",
        read_error("5")
    );
    assert!(
        read_error("[1]").contains("not one JSON object"),
        "{}",
        read_error("[1]")
    );
    assert!(read_error("").contains("EOF"), "{}", read_error(""));
}

/// At `v` 1 a reader must be able to name the kind: none, or one that is
/// not even a string, is an error.
#[test]
fn a_line_without_a_usable_kind_is_a_reading_error() {
    let run = run_id();
    let no_kind = format!("{{\"v\":1,\"run\":\"{run}\",\"seq\":1,\"at\":5}}");
    assert!(
        read_error(&no_kind).contains("no kind"),
        "{}",
        read_error(&no_kind)
    );
    let kind_not_a_string = format!("{{\"v\":1,\"run\":\"{run}\",\"seq\":1,\"at\":5,\"kind\":5}}");
    assert!(
        read_error(&kind_not_a_string).contains("no kind"),
        "{}",
        read_error(&kind_not_a_string)
    );
}

/// A known kind always carries the common fields: `run`.
#[test]
fn a_known_kind_without_run_is_a_reading_error() {
    let line = "{\"v\":1,\"seq\":2,\"at\":5,\"kind\":\"prompt\",\"role\":\"user\",\"text\":\"hi\"}";
    let message = read_error(line);
    assert!(message.contains("prompt"), "{message}");
    assert!(message.contains("`run`"), "{message}");
}

/// A known kind always carries the common fields: `seq`.
#[test]
fn a_known_kind_without_seq_is_a_reading_error() {
    let run = run_id();
    let line = format!(
        "{{\"v\":1,\"run\":\"{run}\",\"at\":5,\"kind\":\"prompt\",\"role\":\"user\",\"text\":\"hi\"}}"
    );
    let message = read_error(&line);
    assert!(message.contains("prompt"), "{message}");
    assert!(message.contains("`seq`"), "{message}");
}

/// A known kind always carries the common fields: `at`.
#[test]
fn a_known_kind_without_at_is_a_reading_error() {
    let run = run_id();
    let line = format!(
        "{{\"v\":1,\"run\":\"{run}\",\"seq\":2,\"kind\":\"prompt\",\"role\":\"user\",\"text\":\"hi\"}}"
    );
    let message = read_error(&line);
    assert!(message.contains("prompt"), "{message}");
    assert!(message.contains("`at`"), "{message}");
}

/// A common field of the wrong shape is an error that names it: a number
/// for `run`, a string for `seq`, a boolean for `at`.
#[test]
fn a_common_field_of_the_wrong_type_is_a_reading_error() {
    let run = run_id();
    let cases = [
        (
            "{\"v\":1,\"run\":5,\"seq\":2,\"at\":5,\"kind\":\"prompt\",\"role\":\"user\",\"text\":\"hi\"}"
                .to_owned(),
            "`run`",
        ),
        (
            format!(
                "{{\"v\":1,\"run\":\"{run}\",\"seq\":\"2\",\"at\":5,\"kind\":\"prompt\",\"role\":\"user\",\"text\":\"hi\"}}"
            ),
            "`seq`",
        ),
        (
            format!(
                "{{\"v\":1,\"run\":\"{run}\",\"seq\":2,\"at\":true,\"kind\":\"prompt\",\"role\":\"user\",\"text\":\"hi\"}}"
            ),
            "`at`",
        ),
    ];
    for (line, field) in cases {
        let message = read_error(&line);
        assert!(message.contains("no usable"), "{message}");
        assert!(message.contains(field), "{message}");
    }
}

/// A common field below zero is outside what it can hold.
#[test]
fn a_negative_common_field_is_a_reading_error() {
    let run = run_id();
    let cases = [
        (
            "{\"v\":1,\"run\":-1,\"seq\":2,\"at\":5,\"kind\":\"prompt\",\"role\":\"user\",\"text\":\"hi\"}"
                .to_owned(),
            "`run`",
        ),
        (
            format!(
                "{{\"v\":1,\"run\":\"{run}\",\"seq\":-1,\"at\":5,\"kind\":\"prompt\",\"role\":\"user\",\"text\":\"hi\"}}"
            ),
            "`seq`",
        ),
        (
            format!(
                "{{\"v\":1,\"run\":\"{run}\",\"seq\":2,\"at\":-1,\"kind\":\"prompt\",\"role\":\"user\",\"text\":\"hi\"}}"
            ),
            "`at`",
        ),
    ];
    for (line, field) in cases {
        let message = read_error(&line);
        assert!(message.contains("no usable"), "{message}");
        assert!(message.contains(field), "{message}");
    }
}

/// A common field with a fraction is not a whole number.
#[test]
fn a_fractional_common_field_is_a_reading_error() {
    let run = run_id();
    let cases = [
        (
            "{\"v\":1,\"run\":1.5,\"seq\":2,\"at\":5,\"kind\":\"prompt\",\"role\":\"user\",\"text\":\"hi\"}"
                .to_owned(),
            "`run`",
        ),
        (
            format!(
                "{{\"v\":1,\"run\":\"{run}\",\"seq\":1.5,\"at\":5,\"kind\":\"prompt\",\"role\":\"user\",\"text\":\"hi\"}}"
            ),
            "`seq`",
        ),
        (
            format!(
                "{{\"v\":1,\"run\":\"{run}\",\"seq\":2,\"at\":1.5,\"kind\":\"prompt\",\"role\":\"user\",\"text\":\"hi\"}}"
            ),
            "`at`",
        ),
    ];
    for (line, field) in cases {
        let message = read_error(&line);
        assert!(message.contains("no usable"), "{message}");
        assert!(message.contains(field), "{message}");
    }
}

/// A common field above what `u64` holds is outside what it can count.
#[test]
fn a_common_field_above_u64_is_a_reading_error() {
    let run = run_id();
    let too_big = "18446744073709551616";
    let cases = [
        (
            format!(
                "{{\"v\":1,\"run\":{too_big},\"seq\":2,\"at\":5,\"kind\":\"prompt\",\"role\":\"user\",\"text\":\"hi\"}}"
            ),
            "`run`",
        ),
        (
            format!(
                "{{\"v\":1,\"run\":\"{run}\",\"seq\":{too_big},\"at\":5,\"kind\":\"prompt\",\"role\":\"user\",\"text\":\"hi\"}}"
            ),
            "`seq`",
        ),
        (
            format!(
                "{{\"v\":1,\"run\":\"{run}\",\"seq\":2,\"at\":{too_big},\"kind\":\"prompt\",\"role\":\"user\",\"text\":\"hi\"}}"
            ),
            "`at`",
        ),
    ];
    for (line, field) in cases {
        let message = read_error(&line);
        assert!(message.contains("no usable"), "{message}");
        assert!(message.contains(field), "{message}");
    }
}

/// `arguments` is an object or nothing at all: a number, or an array, is
/// an error that names the problem.
#[test]
fn arguments_that_is_not_an_object_is_a_reading_error() {
    let run = run_id();
    let cases = [
        format!(
            "{{\"v\":1,\"run\":\"{run}\",\"seq\":4,\"at\":5,\"kind\":\"tool.call\",\"call\":\"call_1\",\"tool\":\"shell\",\"arguments\":5}}"
        ),
        format!(
            "{{\"v\":1,\"run\":\"{run}\",\"seq\":4,\"at\":5,\"kind\":\"tool.call\",\"call\":\"call_1\",\"tool\":\"shell\",\"arguments\":[]}}"
        ),
    ];
    for line in cases {
        assert!(
            read_error(&line).contains("invalid type"),
            "{}",
            read_error(&line)
        );
    }
}

/// A kind that carries `call` cannot be read without it: all five.
#[test]
fn a_call_kind_without_call_is_a_reading_error() {
    let run = run_id();
    let with_call = [
        format!(
            "{{\"v\":1,\"run\":\"{run}\",\"seq\":4,\"at\":5,\"kind\":\"tool.call\",\"call\":\"call_1\",\"tool\":\"shell\",\"arguments\":{{}}}}"
        ),
        format!(
            "{{\"v\":1,\"run\":\"{run}\",\"seq\":5,\"at\":5,\"kind\":\"permission.asked\",\"call\":\"call_1\",\"tool\":\"shell\",\"arguments\":{{}},\"rule\":\"default\"}}"
        ),
        format!(
            "{{\"v\":1,\"run\":\"{run}\",\"seq\":6,\"at\":5,\"kind\":\"permission.answered\",\"call\":\"call_1\",\"answer\":\"allow\"}}"
        ),
        format!(
            "{{\"v\":1,\"run\":\"{run}\",\"seq\":7,\"at\":5,\"kind\":\"tool.result\",\"call\":\"call_1\",\"tool\":\"shell\",\"output\":\"\",\"error\":null,\"duration_ms\":1,\"truncated\":false,\"allowed_by\":\"ask\"}}"
        ),
        format!(
            "{{\"v\":1,\"run\":\"{run}\",\"seq\":7,\"at\":5,\"kind\":\"tool.denied\",\"call\":\"call_1\",\"tool\":\"shell\",\"by\":\"policy\",\"reason\":\"no\"}}"
        ),
    ];
    for line in with_call {
        let without = line.replace("\"call\":\"call_1\",", "");
        let message = read_error(&without);
        assert!(message.contains("missing field `call`"), "{message}");
    }
}

/// A rule number that does not fit `u32` is outside the rule's set.
#[test]
fn a_rule_above_u32_is_a_reading_error() {
    let run = run_id();
    let line = format!(
        "{{\"v\":1,\"run\":\"{run}\",\"seq\":5,\"at\":7,\"kind\":\"permission.asked\",\"call\":\"call_1\",\"tool\":\"shell\",\"arguments\":{{}},\"rule\":4294967296}}"
    );
    assert!(
        read_error(&line).contains("rule number"),
        "{}",
        read_error(&line)
    );
}

/// A rule is a number or the word `default`: `true` is neither.
#[test]
fn a_rule_of_true_is_a_reading_error() {
    let run = run_id();
    let line = format!(
        "{{\"v\":1,\"run\":\"{run}\",\"seq\":5,\"at\":7,\"kind\":\"permission.asked\",\"call\":\"call_1\",\"tool\":\"shell\",\"arguments\":{{}},\"rule\":true}}"
    );
    assert!(
        read_error(&line).contains("expected a rule number"),
        "{}",
        read_error(&line)
    );
}

/// A rule is a number or the word `default`: `null` is neither.
#[test]
fn a_rule_of_null_is_a_reading_error() {
    let run = run_id();
    let line = format!(
        "{{\"v\":1,\"run\":\"{run}\",\"seq\":5,\"at\":7,\"kind\":\"permission.asked\",\"call\":\"call_1\",\"tool\":\"shell\",\"arguments\":{{}},\"rule\":null}}"
    );
    assert!(
        read_error(&line).contains("expected a rule number"),
        "{}",
        read_error(&line)
    );
}

/// A rule is a number or the word `default`: a fraction is neither.
#[test]
fn a_rule_of_a_fraction_is_a_reading_error() {
    let run = run_id();
    let line = format!(
        "{{\"v\":1,\"run\":\"{run}\",\"seq\":5,\"at\":7,\"kind\":\"permission.asked\",\"call\":\"call_1\",\"tool\":\"shell\",\"arguments\":{{}},\"rule\":1.5}}"
    );
    assert!(
        read_error(&line).contains("expected a rule number"),
        "{}",
        read_error(&line)
    );
}

/// A line of a kind this build does not know, as a newer omatik might write
/// it: its nested object holds its keys out of alphabetical order, to show
/// that the order a line came in is the order it keeps.
const NEWER_KIND_LINE: &str = r#"{"v":1,"run":"3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b","seq":3,"at":7,"kind":"future.thing","data":{"b":1,"a":2},"note":"x"}"#;

/// A line of a kind this build knows, with a field this build does not know,
/// added at the end as the change rule says.
const NEW_FIELD_LINE: &str = r#"{"v":1,"run":"3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b","seq":2,"at":7,"kind":"prompt","role":"user","text":"hi","theme":"dark"}"#;

#[test]
fn a_line_with_an_unknown_kind_round_trips_byte_for_byte() {
    let event = Event::read(NEWER_KIND_LINE).unwrap();
    match event.kind() {
        Kind::Unknown { kind, raw } => {
            assert_eq!(kind, "future.thing");
            let nested = raw
                .get("data")
                .and_then(serde_json::Value::as_object)
                .unwrap();
            let keys: Vec<&str> = nested.keys().map(String::as_str).collect();
            assert_eq!(keys, ["b", "a"]);
        }
        other => panic!("wrong kind: {other:?}"),
    }
    assert_eq!(event.to_line().unwrap(), NEWER_KIND_LINE);
}

#[test]
fn a_known_kind_with_an_unknown_field_round_trips_byte_for_byte() {
    let event = Event::read(NEW_FIELD_LINE).unwrap();
    assert!(matches!(event.kind(), Kind::Prompt(_)));
    assert_eq!(event.to_line().unwrap(), NEW_FIELD_LINE);
    assert_eq!(Event::read(&event.to_line().unwrap()).unwrap(), event);
}

#[test]
fn text_with_a_newline_and_a_quote_writes_as_one_line() {
    let event = Event::new(
        run_id(),
        2,
        7,
        Kind::Prompt(Prompt {
            role: Role::User,
            text: "line one\n\"quoted\"".to_owned(),
        }),
    );
    let written = event.to_line().unwrap();
    assert_eq!(written.lines().count(), 1);
    assert!(written.contains("\\n"));
    assert!(written.contains("\\\""));
    assert_eq!(Event::read(&written).unwrap(), event);
}

/// A newline and a quote inside a string nested in `arguments` write as
/// one line and read back as the same event.
#[test]
fn a_newline_and_a_quote_inside_arguments_write_as_one_line() {
    let mut args = serde_json::Map::new();
    args.insert("command".to_owned(), Value::from("echo \"hi\"\nline two"));
    let event = Event::new(
        run_id(),
        4,
        7,
        Kind::ToolCall(ToolCall {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            arguments: args,
        }),
    );
    let written = event.to_line().unwrap();
    assert_eq!(written.split('\n').count(), 1);
    assert_eq!(Event::read(&written).unwrap(), event);
}

/// A newline and a quote inside an unknown kind's raw text write as one
/// line, byte for byte as the line came.
#[test]
fn a_newline_and_a_quote_inside_an_unknown_kind_writes_as_one_line() {
    let line = r#"{"v":1,"run":"3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b","seq":1,"at":7,"kind":"future.thing","note":"line one\n\"quoted\""}"#;
    let event = Event::read(line).unwrap();
    let written = event.to_line().unwrap();
    assert_eq!(written.split('\n').count(), 1);
    assert_eq!(written, line);
}

#[test]
fn a_line_whose_v_is_not_1_reads_as_an_unknown_kind() {
    let run = run_id();
    let line = format!(
        "{{\"v\":2,\"run\":\"{run}\",\"seq\":1,\"at\":5,\"kind\":\"prompt\",\"role\":\"user\",\"text\":\"hi\"}}"
    );
    let event = Event::read(&line).unwrap();
    match event.kind() {
        Kind::Unknown { kind, raw } => {
            assert_eq!(kind, "prompt");
            assert_eq!(raw.get("v").and_then(serde_json::Value::as_u64), Some(2));
        }
        other => panic!("wrong kind: {other:?}"),
    }
    assert_eq!(event.to_line().unwrap(), line);
}

/// A line whose `v` is not 1 needs no kind at all: it is never interpreted.
#[test]
fn a_line_whose_v_is_not_1_needs_no_kind() {
    let no_kind = r#"{"v":2,"run":"3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b","seq":1,"at":5}"#;
    let event = Event::read(no_kind).unwrap();
    match event.kind() {
        Kind::Unknown { kind, .. } => assert_eq!(kind, ""),
        other => panic!("wrong kind: {other:?}"),
    }
    assert_eq!(event.to_line().unwrap(), no_kind);
}

/// Whatever a line whose `v` is not 1 holds in `kind` is not read: a kind
/// that is not even a string changes nothing.
#[test]
fn a_line_whose_v_is_not_1_takes_no_notice_of_its_kind() {
    let kind_not_a_string =
        r#"{"v":2,"run":"3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b","seq":1,"at":5,"kind":5}"#;
    let event = Event::read(kind_not_a_string).unwrap();
    match event.kind() {
        Kind::Unknown { kind, .. } => assert_eq!(kind, ""),
        other => panic!("wrong kind: {other:?}"),
    }
    assert_eq!(event.to_line().unwrap(), kind_not_a_string);
}

/// An unknown kind at `v` 1 still carries the common fields: without
/// `run` the line is a reading error that names the field.
#[test]
fn an_unknown_kind_without_run_is_a_reading_error() {
    let line = r#"{"v":1,"seq":1,"at":5,"kind":"future.thing","note":"x"}"#;
    match Event::read(line) {
        Err(EventError::MissingField { field, .. }) => assert_eq!(field, "run"),
        other => panic!("expected MissingField, got {other:?}"),
    }
}

/// A line with no `v`, or with a `v` that is not a number, is not this
/// format's `v` 1: it reads as an unknown kind, whole, byte for byte.
#[test]
fn a_line_with_no_v_or_a_non_numeric_v_reads_as_unknown() {
    let no_v = r#"{"run":"3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b","seq":1,"at":5,"kind":"prompt","role":"user","text":"hi"}"#;
    let event = Event::read(no_v).unwrap();
    assert!(matches!(event.kind(), Kind::Unknown { .. }));
    assert_eq!(event.to_line().unwrap(), no_v);

    let v_not_a_number = r#"{"v":"1","run":"3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b","seq":1,"at":5,"kind":"prompt","role":"user","text":"hi"}"#;
    let event = Event::read(v_not_a_number).unwrap();
    assert!(matches!(event.kind(), Kind::Unknown { .. }));
    assert_eq!(event.to_line().unwrap(), v_not_a_number);
}

/// Every `*.jsonl` under the crate's `src/`, sorted. Today that is the
/// example run; the golden files of the run loop join later and are covered
/// without this test changing.
fn stored_runs() -> Vec<std::path::PathBuf> {
    fn collect(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("src/ is readable") {
            let path = entry.expect("the entry is readable").path();
            if path.is_dir() {
                collect(&path, files);
            } else if path.extension().and_then(std::ffi::OsStr::to_str) == Some("jsonl") {
                files.push(path);
            }
        }
    }

    let mut files = Vec::new();
    collect(std::path::Path::new("src"), &mut files);
    files.sort();
    assert!(
        !files.is_empty(),
        "no *.jsonl under src/: the shape check has nothing to check"
    );
    files
}

/// The shape a stored run keeps: every line reads, `v` is 1, one run id
/// throughout, `seq` is 1 to n with no gap, `run.started` first and
/// `run.completed` last.
fn check_stored_run(path: &std::path::Path) -> Result<(), String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let total = text.lines().count();
    let mut run_id: Option<String> = None;
    let mut expected_seq = 1u64;
    for (index, line) in text.lines().enumerate() {
        let ordinal = index
            .checked_add(1)
            .expect("more lines than addressable memory");
        let line_ordinal = format!("line {ordinal}");
        Event::read(line).map_err(|e| format!("{line_ordinal} does not read: {e}"))?;
        let value: serde_json::Value =
            serde_json::from_str(line).map_err(|e| format!("{line_ordinal} is not JSON: {e}"))?;
        if value.get("v").and_then(serde_json::Value::as_u64) != Some(1) {
            return Err(format!("{line_ordinal}: v is not 1"));
        }
        let this_run = value
            .get("run")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| format!("{line_ordinal}: no run"))?
            .to_owned();
        match &run_id {
            None => run_id = Some(this_run),
            Some(one) if *one == this_run => {}
            Some(one) => return Err(format!("{line_ordinal}: run {this_run} is not {one}")),
        }
        let seq = value
            .get("seq")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| format!("{line_ordinal}: no seq"))?;
        if seq != expected_seq {
            return Err(format!("{line_ordinal}: seq {seq} is not {expected_seq}"));
        }
        expected_seq = expected_seq
            .checked_add(1)
            .ok_or_else(|| format!("{line_ordinal}: seq out of range"))?;
        if index == 0 {
            let kind = value.get("kind").and_then(serde_json::Value::as_str);
            if kind != Some("run.started") {
                return Err(format!("{line_ordinal}: the first line is {kind:?}"));
            }
        }
        if ordinal == total {
            let kind = value.get("kind").and_then(serde_json::Value::as_str);
            if kind != Some("run.completed") {
                return Err(format!("{line_ordinal}: the last line is {kind:?}"));
            }
        }
    }
    Ok(())
}

#[test]
fn every_stored_run_keeps_its_shape() {
    for path in stored_runs() {
        if let Err(problem) = check_stored_run(&path) {
            panic!("{}: {problem}", path.display());
        }
    }
}

#[test]
fn the_example_run_read_and_written_again_is_the_same_ten_lines() {
    let rewritten: String = EXAMPLE_RUN
        .lines()
        .map(|line| Event::read(line).unwrap().to_line().unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(rewritten + "\n", EXAMPLE_RUN);
}

/// The events spec's table of kinds, copied by hand: each entry is the
/// kind's name and the fields it holds after the common ones. This test
/// knows nothing of the event code.
const KINDS: &[(&str, &[&str])] = &[
    ("run.started", &["cwd", "model", "resumed"]),
    ("prompt", &["role", "text"]),
    ("message.delta", &["text"]),
    ("message.completed", &["text"]),
    ("tool.call", &["tool", "arguments"]),
    ("permission.asked", &["tool", "arguments", "rule"]),
    ("permission.answered", &["answer"]),
    (
        "tool.result",
        &[
            "tool",
            "output",
            "error",
            "duration_ms",
            "truncated",
            "allowed_by",
        ],
    ),
    ("tool.denied", &["tool", "by", "reason"]),
    ("usage", &["input", "output", "total", "cost_micros"]),
    (
        "hook.ran",
        &["hook", "event", "blocked", "error", "duration_ms"],
    ),
    ("error", &["message", "fatal"]),
    (
        "run.completed",
        &[
            "status",
            "reason",
            "turns",
            "calls",
            "denied",
            "input",
            "output",
            "cost_micros",
        ],
    ),
];

/// The spec's rule for `call`: it comes when the event is about one tool call.
const CALL_KINDS: &[&str] = &[
    "tool.call",
    "permission.asked",
    "permission.answered",
    "tool.result",
    "tool.denied",
];

#[test]
fn the_events_page_names_all_thirteen_kinds() {
    let page = include_str!("../../../../docs/events.md");
    for (name, _) in KINDS {
        assert!(page.contains(name), "the events page has no {name}");
    }
}

/// The page lists every field of every kind, in the kind's own table row:
/// removing one from the page fails this test.
#[test]
fn the_events_page_lists_every_field_of_every_kind() {
    let page = include_str!("../../../../docs/events.md");
    for (name, fields) in KINDS {
        let row = page
            .lines()
            .find(|line| line.starts_with(&format!("| `{name}` |")))
            .unwrap_or_else(|| panic!("the events page has no row for {name}"));
        for field in *fields {
            assert!(
                row.contains(field),
                "the events page's row for {name} has no field {field}"
            );
        }
    }
}

/// The fenced block that shows the example run is the constant, byte for
/// byte: the page cannot drift from what the code writes.
#[test]
fn the_events_page_shows_the_example_run_exactly() {
    let page = include_str!("../../../../docs/events.md");
    let block = page
        .split("```")
        .find(|segment| segment.contains("\"kind\":\"run.started\""))
        .expect("the page shows the example run in a fenced block");
    let block = block
        .strip_prefix('\n')
        .expect("the block starts after its fence");
    assert_eq!(block, EXAMPLE_RUN);
}

#[test]
fn a_reader_built_from_the_spec_alone_parses_the_example_run() {
    for (index, line) in EXAMPLE_RUN.lines().enumerate() {
        let ordinal = index
            .checked_add(1)
            .expect("more lines than addressable memory");
        let value: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("line {ordinal} is not JSON: {e}"));
        let object = value.as_object().expect("one object per line");
        assert_eq!(
            object.get("v").and_then(serde_json::Value::as_u64),
            Some(1),
            "line {ordinal}: v is not 1"
        );
        let kind = object
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_else(|| panic!("line {ordinal} has no kind"));
        let own = KINDS
            .iter()
            .find(|(name, _)| *name == kind)
            .unwrap_or_else(|| panic!("line {ordinal}: the table has no {kind}"))
            .1;
        let mut expected: Vec<&str> = vec!["v", "run", "seq", "at", "kind"];
        if CALL_KINDS.contains(&kind) {
            expected.push("call");
        }
        expected.extend_from_slice(own);
        let keys: Vec<&str> = object.keys().map(String::as_str).collect();
        assert_eq!(
            keys, expected,
            "line {ordinal}: the fields are not the table's"
        );
    }
}
