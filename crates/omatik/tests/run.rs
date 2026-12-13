//! The end-to-end tests of the `omatik` binary: the real binary, the
//! fake model server, and a fresh world of each test's own.
//!
//! The helpers sit in `tests/harness/mod.rs`, where a second test file
//! (`tests/serve.rs`, with `serve`) finds them too.

mod harness;

use harness::{
    FakeModelServer, Piece, RunOutcome, ScriptedResponse, cleared_command, run_binary,
    run_binary_with_environment, sandbox, spawn_binary, start_server, text_stream,
    tool_call_stream,
};
// The two helpers of the mcp shape's tests: used by `mcp_end_to_end`
// alone, so they are imported only where that module exists.
#[cfg(feature = "mcp")]
use harness::{KillOnDrop, a_process_is_alive};
use std::path::Path;

/// Runs the binary in a fresh world, with nothing on standard input and
/// no environment of its own beyond the harness's.
fn run(args: &[&str]) -> RunOutcome {
    let world = sandbox();
    run_binary(args, &[], &world.work, &world.home, b"")
}

/// `omatik --version` prints the crate's version and exits 0.
#[test]
fn version_prints_the_crate_version_and_exits_zero() {
    let outcome = run(&["--version"]);
    assert_eq!(outcome.code, 0, "the version flag exits 0");
    let text = String::from_utf8(outcome.stdout).expect("the version line is text");
    assert_eq!(
        text.trim(),
        format!("omatik {}", env!("CARGO_PKG_VERSION")),
        "the crate's version is printed: {text:?}"
    );
}

/// `omatik --help` exits 0 and shows the commands.
#[test]
fn help_exits_zero_and_shows_the_commands() {
    let outcome = run(&["--help"]);
    assert_eq!(outcome.code, 0, "the help flag exits 0");
    let text = String::from_utf8(outcome.stdout).expect("the help text is text");
    assert!(text.contains("Usage"), "the usage is shown: {text}");
    assert!(text.contains("run"), "the run command is named: {text}");
}

/// `omatik run` with no prompt and an empty standard input exits 2 and
/// prints nothing on standard output.
#[test]
fn run_with_no_prompt_and_empty_standard_input_exits_two_printing_nothing() {
    let outcome = run(&["run"]);
    assert_eq!(outcome.code, 2, "no prompt is a usage error");
    assert!(
        outcome.stdout.is_empty(),
        "nothing is printed on standard output: {:?}",
        outcome.stdout
    );
    assert!(
        !outcome.stderr.is_empty(),
        "the reason is one line on standard error"
    );
}

/// An unknown flag exits 2 and prints nothing on standard output.
#[test]
fn an_unknown_flag_exits_two_printing_nothing_on_standard_output() {
    let outcome = run(&["run", "--nope"]);
    assert_eq!(outcome.code, 2, "an unknown flag is a usage error");
    assert!(
        outcome.stdout.is_empty(),
        "nothing is printed on standard output: {:?}",
        outcome.stdout
    );
}

/// A child the harness starts gets an environment of the test's own,
/// and nothing of the machine's. The one function that builds a cleared
/// command starts `env` here, with no argument, so it prints what it
/// was given. Each line is split at its first `=`, and only the name is
/// kept: the message of the assertion prints names, never a value.
#[test]
fn a_child_gets_the_environment_of_the_test_and_nothing_of_the_machine() {
    let world = sandbox();
    let environment = [
        ("OMATIK_HOME".to_owned(), world.home.display().to_string()),
        ("OMATIK_TEST_EXTRA".to_owned(), String::from("one")),
    ];
    let output = cleared_command("/usr/bin/env", &[], &world.work, &environment)
        .output()
        .expect("`env` runs and ends");
    assert!(
        output.status.success(),
        "`env` ends well: {}",
        output.status
    );
    let stdout = String::from_utf8(output.stdout).expect("`env` prints text");
    let mut names: Vec<&str> = stdout
        .lines()
        .filter_map(|line| line.split_once('=').map(|(name, _)| name))
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        ["OMATIK_HOME", "OMATIK_TEST_EXTRA", "PATH"],
        "the names of the child's environment, and no others: {names:?}"
    );
}

/// The address the fake server answers at, as `--base-url` carries it.
fn server_url(server: &FakeModelServer) -> String {
    format!("http://{}/v1", server.address())
}

/// A plain answer: exit 0, the model's text on standard output and
/// nothing else, the counts on standard error (case 1).
#[test]
fn a_plain_answer_exits_zero_with_the_text_on_standard_output() {
    let world = sandbox();
    let server = start_server();
    server.script(text_stream("All done."));
    let outcome = run_binary(
        &[
            "run",
            "--model",
            "test-model",
            "--base-url",
            &server_url(&server),
            "Say hello.",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );
    assert_eq!(outcome.code, 0, "the run completed: {:?}", outcome.stderr);
    let stdout = String::from_utf8(outcome.stdout).expect("the answer is text");
    assert_eq!(stdout, "All done.", "the answer, and nothing else");
    let stderr = String::from_utf8(outcome.stderr).expect("the activity is text");
    assert!(
        stderr.ends_with("tokens: in 1304, out 150\n"),
        "the counts are on standard error: {stderr:?}"
    );
}

/// Where the varying values of a run sit in its event lines, the
/// golden file holds a placeholder: the run's id, the moment of each
/// event, and the working directory.
fn placeholders(text: &str, run_id: &str, work: &Path) -> String {
    let mut out = String::new();
    for line in text.lines() {
        let line = line.replace(run_id, "<run>");
        let line = at_placeholder(line);
        let line = line.replace(&work.display().to_string(), "<cwd>");
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// The moment of one event line becomes the placeholder.
fn at_placeholder(line: String) -> String {
    match line.find(",\"at\":") {
        Some(position) => {
            let start = position + ",\"at\":".len();
            let end = line[start..]
                .find(|character: char| !character.is_ascii_digit())
                .map_or(line.len(), |offset| start + offset);
            format!("{}<at>{}", &line[..start], &line[end..])
        }
        None => line,
    }
}

/// JSON mode: standard output equals the session file the store wrote
/// for that run, byte for byte, and the golden file once the run id,
/// the moments and the working directory are placeholders (case 2).
#[test]
fn json_mode_equals_the_session_file_and_the_golden_file() {
    let world = sandbox();
    let server = start_server();
    server.script(text_stream("All done."));
    let outcome = run_binary(
        &[
            "run",
            "--format",
            "json",
            "--model",
            "test-model",
            "--base-url",
            &server_url(&server),
            "Say hello.",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );
    assert_eq!(outcome.code, 0, "the run completed: {:?}", outcome.stderr);
    assert!(
        outcome.stderr.is_empty(),
        "standard error is empty in JSON mode: {:?}",
        outcome.stderr
    );
    let stdout = String::from_utf8(outcome.stdout).expect("the events are text");

    // The session file of that run: the same bytes.
    let first = stdout.lines().next().expect("the run starts");
    let run_id = serde_json::from_str::<serde_json::Value>(first)
        .expect("the first line is one JSON object")
        .get("run")
        .and_then(serde_json::Value::as_str)
        .expect("the first line names the run")
        .to_owned();
    let session =
        std::fs::read_to_string(world.home.join("sessions").join(format!("{run_id}.jsonl")))
            .expect("the session file is there");
    assert_eq!(
        stdout, session,
        "the events and the session are the same bytes"
    );

    // The golden file, once the varying values are placeholders.
    let actual = placeholders(&stdout, &run_id, &world.work);
    let golden = include_str!("golden/plain.jsonl");
    assert_eq!(actual, golden, "the run is the golden run");
}

/// A table of `omatik.toml` for a part this build does not have is
/// ignored, with its one line on standard error: in JSON mode, with
/// the exit code 0 and every line of standard output an event, the
/// line is standard error's whole content; in text mode it comes
/// before the counts. The light build is the one build with the
/// warning to write, so this test runs only by hand, with
/// `--no-default-features`.
#[cfg(not(feature = "mcp"))]
#[test]
fn an_ignored_table_is_one_line_on_standard_error_in_both_modes() {
    let world = sandbox();
    std::fs::write(world.work.join("omatik.toml"), "[mcp]\nanswer = \"x\"\n")
        .expect("the test's omatik.toml is written");
    let warning =
        "omatik: mcp servers are a part this build does not have: the mcp table is ignored\n";

    let server = start_server();
    server.script(text_stream("All done."));
    let outcome = run_binary(
        &[
            "run",
            "--format",
            "json",
            "--model",
            "test-model",
            "--base-url",
            &server_url(&server),
            "Say hello.",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );

    assert_eq!(outcome.code, 0, "the run completed: {:?}", outcome.stderr);
    let stdout = String::from_utf8(outcome.stdout).expect("the events are text");
    for line in stdout.lines() {
        serde_json::from_str::<serde_json::Value>(line).expect("every line is an event");
    }
    let stderr = String::from_utf8(outcome.stderr).expect("the warning is text");
    assert_eq!(
        stderr, warning,
        "the line is standard error's whole content"
    );

    // Text mode: the same line, before the counts.
    let server = start_server();
    server.script(text_stream("All done."));
    let outcome = run_binary(
        &[
            "run",
            "--model",
            "test-model",
            "--base-url",
            &server_url(&server),
            "Say hello.",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );

    assert_eq!(outcome.code, 0, "the run completed: {:?}", outcome.stderr);
    let stderr = String::from_utf8(outcome.stderr).expect("the warning is text");
    assert!(
        stderr.starts_with(warning),
        "the line comes before everything else: {stderr:?}"
    );
    assert!(
        stderr.ends_with("tokens: in 1304, out 150\n"),
        "the counts are last: {stderr:?}"
    );
}

/// In a build that knows the servers, a `[mcp]` table is known and
/// gives no line about itself: in both modes the exit code is 0 and
/// standard error names no mcp table; in JSON mode standard error is
/// empty, and every line of standard output is an event; in text mode
/// the counts are standard error's last line.
#[cfg(feature = "mcp")]
#[test]
fn an_mcp_table_gives_no_line_in_run_in_both_modes() {
    let world = sandbox();
    std::fs::write(world.work.join("omatik.toml"), "[mcp]\nanswer = \"x\"\n")
        .expect("the test's omatik.toml is written");

    let server = start_server();
    server.script(text_stream("All done."));
    let outcome = run_binary(
        &[
            "run",
            "--format",
            "json",
            "--model",
            "test-model",
            "--base-url",
            &server_url(&server),
            "Say hello.",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );

    assert_eq!(outcome.code, 0, "the run completed: {:?}", outcome.stderr);
    assert!(
        outcome.stderr.is_empty(),
        "standard error holds nothing: {:?}",
        String::from_utf8_lossy(&outcome.stderr)
    );
    let stdout = String::from_utf8(outcome.stdout).expect("the events are text");
    for line in stdout.lines() {
        serde_json::from_str::<serde_json::Value>(line).expect("every line is an event");
    }

    // Text mode: no mcp line here either; the counts are the last
    // line of standard error.
    let server = start_server();
    server.script(text_stream("All done."));
    let outcome = run_binary(
        &[
            "run",
            "--model",
            "test-model",
            "--base-url",
            &server_url(&server),
            "Say hello.",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );

    assert_eq!(outcome.code, 0, "the run completed: {:?}", outcome.stderr);
    let stderr = String::from_utf8(outcome.stderr).expect("standard error is text");
    assert!(
        !stderr.contains("mcp"),
        "no line names the mcp table: {stderr:?}"
    );
    assert!(
        stderr.ends_with("tokens: in 1304, out 150\n"),
        "the counts are last: {stderr:?}"
    );
}

/// `--policy` naming a file that is not there is a usage error:
/// exit 2, one line on standard error, and the reason is in it once.
#[test]
fn a_missing_policy_file_is_one_line_with_the_reason_once() {
    let world = sandbox();
    let outcome = run_binary(
        &[
            "run",
            "--policy",
            "no-such-policy.toml",
            "--model",
            "test-model",
            "Say hello.",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );

    assert_eq!(outcome.code, 2);
    assert!(
        outcome.stdout.is_empty(),
        "nothing on standard output: {:?}",
        outcome.stdout
    );
    let stderr = String::from_utf8(outcome.stderr).expect("the reason is text");
    assert_eq!(stderr.lines().count(), 1, "one line: {stderr:?}");
    assert_eq!(
        stderr.matches("No such file or directory").count(),
        1,
        "the reason is in it once: {stderr:?}"
    );
}

/// An `omatik.toml` that does not parse prints the parser's message
/// once: exit 2, nothing on standard output, and `TOML parse error` on
/// standard error once, in one line — the header, which names the line
/// and the column, and the reason.
#[test]
fn a_file_that_does_not_parse_prints_the_parsers_message_once() {
    let world = sandbox();
    std::fs::write(world.work.join("omatik.toml"), "modle = \"x\"\n")
        .expect("the test's omatik.toml is written");
    let outcome = run_binary(
        &["run", "--model", "test-model", "Say hello."],
        &[],
        &world.work,
        &world.home,
        b"",
    );

    assert_eq!(outcome.code, 2);
    assert!(
        outcome.stdout.is_empty(),
        "nothing on standard output: {:?}",
        outcome.stdout
    );
    let stderr = String::from_utf8(outcome.stderr).expect("the reason is text");
    assert_eq!(
        stderr.matches("TOML parse error").count(),
        1,
        "the parser's message is in it once: {stderr:?}"
    );
    assert!(stderr.contains("modle"), "names the key: {stderr}");
}

/// A file whose one line does not parse, and the line holds a key
/// (`api_key` is refused in this file, so a slip on it must not print
/// it): exit 2, nothing on standard output, and a standard error that
/// says where and why, and shows neither the key's name nor the line
/// of the file. The base URL is an address nothing answers at, so the
/// test can never reach a model server, whoever listens on the default
/// address.
#[test]
fn a_key_on_a_line_that_does_not_parse_is_not_printed() {
    let world = sandbox();
    std::fs::write(
        world.work.join("omatik.toml"),
        "api_key = \"fake-key-with-no-end\n",
    )
    .expect("the test's omatik.toml is written");
    let base_url = an_empty_address();
    let outcome = run_binary(
        &[
            "run",
            "--model",
            "test-model",
            "--base-url",
            &base_url,
            "Say hello.",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );
    assert_eq!(
        outcome.code, 2,
        "a file that does not parse is a usage error"
    );
    assert!(
        outcome.stdout.is_empty(),
        "nothing on standard output: {:?}",
        outcome.stdout
    );
    let stderr = String::from_utf8(outcome.stderr).expect("the reason is text");
    assert!(
        stderr.contains("TOML parse error at line 1, column"),
        "the line and the column are named: {stderr}"
    );
    assert!(
        !stderr.contains("api_key") && !stderr.contains("fake-key-with-no-end"),
        "neither the key's name nor its value is shown: {stderr}"
    );
}

/// A file whose wrong-typed value is a string a test made up
/// (`max_turns` wants a whole number): exit 2, nothing on standard
/// output, and a standard error that keeps the kind of the value and
/// drops the value itself, so a token that rode on the line is not
/// printed. The base URL is an address nothing answers at.
#[test]
fn a_wrong_typed_value_is_not_printed() {
    let world = sandbox();
    std::fs::write(
        world.work.join("omatik.toml"),
        "max_turns = \"FAKE-0123456789\"\n",
    )
    .expect("the test's omatik.toml is written");
    let base_url = an_empty_address();
    let outcome = run_binary(
        &[
            "run",
            "--model",
            "test-model",
            "--base-url",
            &base_url,
            "Say hello.",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );
    assert_eq!(outcome.code, 2, "a wrong type is a usage error");
    assert!(
        outcome.stdout.is_empty(),
        "nothing on standard output: {:?}",
        outcome.stdout
    );
    let stderr = String::from_utf8(outcome.stderr).expect("the reason is text");
    assert!(
        stderr.contains("TOML parse error at line 1, column"),
        "the line and the column are named: {stderr}"
    );
    assert!(
        stderr.contains("invalid type"),
        "the reason is named: {stderr}"
    );
    assert!(
        !stderr.contains("FAKE-0123456789") && !stderr.contains("max_turns ="),
        "neither the value nor the file's line is shown: {stderr}"
    );
}

/// A `--resume` text that is not a run id, with `..` in it, is refused
/// before the store opens anything: exit 2, one line on standard
/// error, and it says the text is not a run id, in the store's own
/// words.
#[test]
fn a_resume_text_that_is_not_a_run_id_is_refused_before_the_store() {
    let world = sandbox();
    let outcome = run_binary(
        &[
            "run",
            "--model",
            "test-model",
            "--resume",
            "../../../../etc/passwd",
            "Say hello.",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );

    assert_eq!(outcome.code, 2);
    assert!(
        outcome.stdout.is_empty(),
        "nothing on standard output: {:?}",
        outcome.stdout
    );
    let stderr = String::from_utf8(outcome.stderr).expect("the reason is text");
    assert_eq!(
        stderr, "omatik: this run cannot be resumed: not a run id: ../../../../etc/passwd\n",
        "one line, and the store's own words for the text"
    );
}

/// A `--resume` of a run whose file is there and holds no
/// conversation: exit 2, nothing on standard output, and one line on
/// standard error that names the run and says why, in the store's and
/// the core's own words. The session file is written by hand, in the
/// shape the store's own test of the same error uses: one line, a tool
/// call with no message of the model before it. The base URL is an
/// address nothing answers at, so the test can never reach a model
/// server, whoever listens on the default address.
#[test]
fn a_resume_of_a_run_that_holds_no_conversation_is_one_line() {
    let world = sandbox();
    let run = "9".repeat(32);
    let line = format!(
        "{{\"v\":1,\"run\":\"{run}\",\"seq\":1,\"at\":10,\
         \"kind\":\"tool.call\",\"call\":\"call_1\",\"tool\":\"shell\",\
         \"arguments\":{{\"command\":\"ls\"}}}}\n"
    );
    std::fs::create_dir_all(world.home.join("sessions")).expect("the sessions directory is made");
    std::fs::write(
        world.home.join("sessions").join(format!("{run}.jsonl")),
        line,
    )
    .expect("the session file is written");
    let base_url = an_empty_address();
    let outcome = run_binary(
        &[
            "run",
            "--model",
            "test-model",
            "--base-url",
            &base_url,
            "--resume",
            &run,
            "Say hello.",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );

    assert_eq!(
        outcome.code, 2,
        "a run that cannot be read back is a usage error"
    );
    assert!(
        outcome.stdout.is_empty(),
        "nothing on standard output: {:?}",
        outcome.stdout
    );
    let stderr = String::from_utf8(outcome.stderr).expect("the reason is text");
    assert_eq!(
        stderr,
        format!(
            "omatik: this run cannot be resumed: {run}: the events do not hold a conversation: \
             a tool call came before any message of the model\n"
        ),
        "one line, the store's words for the run and the core's for why"
    );
}

/// `--policy` names a file in another directory, with a rule that
/// allows a call the defaults would ask for: the call runs, the exit
/// code is 0, and the `tool.result` says a rule allowed it. The
/// current directory has no `omatik.toml`, so without the file the
/// call would have been denied.
#[test]
fn a_policy_file_in_another_directory_allows_a_call_the_defaults_ask_for() {
    let world = sandbox();
    let elsewhere = world.root().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("the other directory is made");
    std::fs::write(
        elsewhere.join("allow.toml"),
        "[[rules]]\ntool = \"shell\"\ncommand = \"pwd\"\ndecision = \"allow\"\n",
    )
    .expect("the policy file is written");
    let server = start_server();
    server.script(tool_call_stream("call_1", "shell", r#"{"command":"pwd"}"#));
    server.script(text_stream("There you are."));
    let outcome = run_binary(
        &[
            "run",
            "--format",
            "json",
            "--model",
            "test-model",
            "--base-url",
            &server_url(&server),
            "--policy",
            &elsewhere.join("allow.toml").display().to_string(),
            "Where are we?",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );

    assert_eq!(
        outcome.code, 0,
        "the call was allowed: {:?}",
        outcome.stderr
    );
    let run_events = events(&String::from_utf8(outcome.stdout).expect("the events are text"));
    let result = event_of(&run_events, "tool.result").expect("the call ran");
    assert_eq!(
        result.get("allowed_by").and_then(serde_json::Value::as_str),
        Some("rule"),
        "a rule of the named file allowed it: {result}"
    );
}

/// A relative `--cwd` with `..` in it is joined on the current
/// directory and not normalised: the `run.started` event spells the
/// working directory as it was joined, and the run goes on.
#[test]
fn a_relative_cwd_with_dotdot_is_joined_and_not_normalised() {
    let world = sandbox();
    std::fs::create_dir_all(world.work.join("sub")).expect("the sub directory is made");
    let server = start_server();
    server.script(text_stream("All done."));
    let outcome = run_binary(
        &[
            "run",
            "--format",
            "json",
            "--model",
            "test-model",
            "--base-url",
            &server_url(&server),
            "--cwd",
            "sub/../sub",
            "Say hello.",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );

    assert_eq!(outcome.code, 0, "the run completed: {:?}", outcome.stderr);
    let run_events = events(&String::from_utf8(outcome.stdout).expect("the events are text"));
    let started = run_events.first().expect("the run starts");
    let expected = format!("{}/sub/../sub", world.work.display());
    assert_eq!(
        started.get("cwd").and_then(serde_json::Value::as_str),
        Some(expected.as_str()),
        "spelled as joined, not normalised: {started}"
    );
}

/// With only one of the two prices set, the last line of text mode
/// gives the counts and no cost: the cost is shown when both prices
/// are set, and not when one is missing.
#[test]
fn with_only_one_price_set_the_last_line_shows_no_cost() {
    let world = sandbox();
    std::fs::write(world.work.join("omatik.toml"), "input_price = \"0.15\"\n")
        .expect("the test's omatik.toml is written");
    let server = start_server();
    server.script(text_stream("All done."));
    let outcome = run_binary(
        &[
            "run",
            "--model",
            "test-model",
            "--base-url",
            &server_url(&server),
            "Say hello.",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );

    assert_eq!(outcome.code, 0, "the run completed: {:?}", outcome.stderr);
    let stderr = String::from_utf8(outcome.stderr).expect("the activity is text");
    assert!(
        stderr.ends_with("tokens: in 1304, out 150\n"),
        "the counts, and no cost: {stderr:?}"
    );
}

/// A run of a line of resumed runs brings the runs it continues along:
/// run 1 asks for a call that is denied and answers, run 2 resumes run
/// 1, run 3 resumes run 2. The third run's request holds the whole
/// line, oldest first: the first run's prompt, the tool message of the
/// first call, the second prompt, and the third.
#[test]
fn a_run_of_a_line_of_resumed_runs_holds_the_whole_line() {
    let world = sandbox();
    let server = start_server();
    server.script(tool_call_stream(
        "call_1",
        "shell",
        r#"{"command":"rm -rf build"}"#,
    ));
    server.script(text_stream("The call was denied, so I stopped."));
    server.script(text_stream("Second answer."));
    server.script(text_stream("Third answer."));

    let args = json_run(&server, "Clean the build.");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let first = run_binary(&refs, &[], &world.work, &world.home, b"");
    assert_eq!(first.code, 3, "the call was denied");
    let run_one = run_id_of(&String::from_utf8(first.stdout).expect("the events are text"));

    let second = resumed_run(&server, &world, &run_one, "What next?");
    assert_eq!(
        second.code, 0,
        "the second run completed: {:?}",
        second.stderr
    );
    let run_two = run_id_of(&String::from_utf8(second.stdout).expect("the events are text"));

    let third = resumed_run(&server, &world, &run_two, "And after that?");
    assert_eq!(third.code, 0, "the third run completed: {:?}", third.stderr);

    let requests = server.requests();
    assert_eq!(requests.len(), 4, "two turns, then one request per run");
    let asked = String::from_utf8(requests[3].body.clone()).expect("the body is text");
    assert!(
        asked.contains("Clean the build."),
        "the first run's prompt is in it: {asked}"
    );
    assert!(
        asked.contains("\"tool_call_id\":\"call_1\""),
        "the tool message of the first call is in it: {asked}"
    );
    assert!(asked.contains("What next?"), "the second prompt is in it");
    assert!(
        asked.contains("And after that?"),
        "the third prompt is in it"
    );
}

/// `--continue` twice in a row gives the same third request: the whole
/// line, oldest first.
#[test]
fn continue_twice_holds_the_whole_line() {
    let world = sandbox();
    let server = start_server();
    server.script(tool_call_stream(
        "call_1",
        "shell",
        r#"{"command":"rm -rf build"}"#,
    ));
    server.script(text_stream("The call was denied, so I stopped."));
    server.script(text_stream("Second answer."));
    server.script(text_stream("Third answer."));

    let args = json_run(&server, "Clean the build.");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let first = run_binary(&refs, &[], &world.work, &world.home, b"");
    assert_eq!(first.code, 3, "the call was denied");

    let continued = |world: &harness::Sandbox, prompt: &str| {
        let args = json_run(&server, prompt);
        let mut argv: Vec<&str> = Vec::new();
        for argument in &args {
            argv.push(argument);
            if *argument == "json" {
                argv.push("--continue");
            }
        }
        run_binary(&argv, &[], &world.work, &world.home, b"")
    };
    let second = continued(&world, "What next?");
    assert_eq!(
        second.code, 0,
        "the second run completed: {:?}",
        second.stderr
    );
    let third = continued(&world, "And after that?");
    assert_eq!(third.code, 0, "the third run completed: {:?}", third.stderr);

    let requests = server.requests();
    assert_eq!(requests.len(), 4, "two turns, then one request per run");
    let asked = String::from_utf8(requests[3].body.clone()).expect("the body is text");
    assert!(
        asked.contains("Clean the build.")
            && asked.contains("\"tool_call_id\":\"call_1\"")
            && asked.contains("What next?")
            && asked.contains("And after that?"),
        "the third request holds the whole line, oldest first: {asked}"
    );
}

/// A line of four runs, each resumed from the one before, with the
/// oldest removed. `--resume` of the third ends with exit 0, and its
/// request holds the prompts of the second, the third and the fourth,
/// and nothing of the first: the walk stops where the store has no
/// run, and reads what is after that. Without the walk the request
/// would hold the third's and the fourth's alone, so the test is red
/// without it.
#[test]
fn a_run_of_the_line_that_is_gone_ends_the_walk_there() {
    let world = sandbox();
    let server = start_server();
    server.script(tool_call_stream(
        "call_1",
        "shell",
        r#"{"command":"rm -rf build"}"#,
    ));
    server.script(text_stream("The call was denied, so I stopped."));
    server.script(text_stream("Second answer."));
    server.script(text_stream("Third answer."));
    server.script(text_stream("Fourth answer."));

    let args = json_run(&server, "Clean the build.");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let first = run_binary(&refs, &[], &world.work, &world.home, b"");
    assert_eq!(first.code, 3, "the call was denied");
    let run_one = run_id_of(&String::from_utf8(first.stdout).expect("the events are text"));
    let second = resumed_run(&server, &world, &run_one, "What next?");
    assert_eq!(second.code, 0);
    let run_two = run_id_of(&String::from_utf8(second.stdout).expect("the events are text"));
    let third = resumed_run(&server, &world, &run_two, "And after that?");
    assert_eq!(third.code, 0);
    let run_three = run_id_of(&String::from_utf8(third.stdout).expect("the events are text"));

    std::fs::remove_file(world.home.join("sessions").join(format!("{run_one}.jsonl")))
        .expect("run 1's session file is removed");
    let fourth = resumed_run(&server, &world, &run_three, "And one more?");
    assert_eq!(
        fourth.code, 0,
        "the walk ends at the missing run: {:?}",
        fourth.stderr
    );

    let requests = server.requests();
    let asked = String::from_utf8(requests[4].body.clone()).expect("the body is text");
    assert!(asked.contains("What next?"), "run 2's prompt is in it");
    assert!(asked.contains("And after that?"), "run 3's prompt is in it");
    assert!(asked.contains("And one more?"), "run 4's prompt is in it");
    assert!(
        !asked.contains("Clean the build.") && !asked.contains("tool_call_id"),
        "nothing of run 1 is in it: {asked}"
    );
}

/// A line that someone edited into a loop: run 1's file names run 2 in
/// `resumed` after run 2 began from run 1. Resuming either run ends
/// with exit 0, and each request holds each prompt once.
#[test]
fn a_line_that_loops_stops_before_a_run_is_read_again() {
    let world = sandbox();
    let server = start_server();
    server.script(tool_call_stream(
        "call_1",
        "shell",
        r#"{"command":"rm -rf build"}"#,
    ));
    server.script(text_stream("The call was denied, so I stopped."));
    server.script(text_stream("Second answer."));
    server.script(text_stream("Third answer."));
    server.script(text_stream("Fourth answer."));

    let args = json_run(&server, "Clean the build.");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let first = run_binary(&refs, &[], &world.work, &world.home, b"");
    assert_eq!(first.code, 3, "the call was denied");
    let run_one = run_id_of(&String::from_utf8(first.stdout).expect("the events are text"));
    let second = resumed_run(&server, &world, &run_one, "What next?");
    assert_eq!(second.code, 0);
    let run_two = run_id_of(&String::from_utf8(second.stdout).expect("the events are text"));

    // The loop: run 1's `run.started` names run 2.
    let run_one_file = world.home.join("sessions").join(format!("{run_one}.jsonl"));
    let line = std::fs::read_to_string(&run_one_file).expect("run 1's session file is read");
    let edited = line.replacen("\"resumed\":null", &format!("\"resumed\":\"{run_two}\""), 1);
    std::fs::write(&run_one_file, edited).expect("run 1's session file is written");

    let third = resumed_run(&server, &world, &run_two, "And after that?");
    assert_eq!(
        third.code, 0,
        "resuming run 2 completes: {:?}",
        third.stderr
    );
    let fourth = resumed_run(&server, &world, &run_one, "And one more?");
    assert_eq!(
        fourth.code, 0,
        "resuming run 1 completes: {:?}",
        fourth.stderr
    );

    let requests = server.requests();
    let asked_two = String::from_utf8(requests[3].body.clone()).expect("the body is text");
    assert_eq!(
        asked_two.matches("Clean the build.").count(),
        1,
        "run 1's prompt is in it once: {asked_two}"
    );
    assert_eq!(
        asked_two.matches("What next?").count(),
        1,
        "run 2's prompt is in it once: {asked_two}"
    );
    let asked_one = String::from_utf8(requests[4].body.clone()).expect("the body is text");
    assert_eq!(
        asked_one.matches("Clean the build.").count(),
        1,
        "run 1's prompt is in it once: {asked_one}"
    );
    assert_eq!(
        asked_one.matches("What next?").count(),
        1,
        "run 2's prompt is in it once: {asked_one}"
    );
}

/// Runs one `--resume` of the named run, in JSON mode.
fn resumed_run(
    server: &FakeModelServer,
    world: &harness::Sandbox,
    run_id: &str,
    prompt: &str,
) -> RunOutcome {
    let args = json_run(server, prompt);
    let mut argv: Vec<&str> = Vec::new();
    for argument in &args {
        argv.push(argument);
        if *argument == "json" {
            argv.push("--resume");
            argv.push(run_id);
        }
    }
    run_binary(&argv, &[], &world.work, &world.home, b"")
}

/// The run's id, from the first event of a JSON-mode run.
fn run_id_of(text: &str) -> String {
    let first = text.lines().next().expect("the run wrote events");
    serde_json::from_str::<serde_json::Value>(first)
        .expect("the first line is one JSON object")
        .get("run")
        .and_then(serde_json::Value::as_str)
        .expect("the first line names the run")
        .to_owned()
}

/// The events of a JSON-mode run, as their lines' JSON objects.
fn events(text: &str) -> Vec<serde_json::Value> {
    text.lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("an event line"))
        .collect()
}

/// The first event of a kind, or none.
fn event_of<'a>(events: &'a [serde_json::Value], kind: &str) -> Option<&'a serde_json::Value> {
    events
        .iter()
        .find(|event| event.get("kind").and_then(serde_json::Value::as_str) == Some(kind))
}

/// The flags every run against the fake server carries, JSON mode.
fn json_run(server: &FakeModelServer, prompt: &str) -> Vec<String> {
    vec![
        "run".to_owned(),
        "--format".to_owned(),
        "json".to_owned(),
        "--model".to_owned(),
        "test-model".to_owned(),
        "--base-url".to_owned(),
        server_url(server),
        prompt.to_owned(),
    ]
}

/// Case 3: a call that a rule allows runs, and the exit code is 0. The
/// `tool.result` event shows what the command wrote, so the call ran.
#[test]
fn a_call_a_rule_allows_runs_and_exits_zero() {
    let world = sandbox();
    let server = start_server();
    server.script(tool_call_stream(
        "call_1",
        "shell",
        r#"{"command":"echo through"}"#,
    ));
    server.script(text_stream("All done."));
    std::fs::write(
        world.work.join("omatik.toml"),
        "[[rules]]\ntool = \"shell\"\ncommand = \"echo *\"\ndecision = \"allow\"\n",
    )
    .expect("the test's omatik.toml is written");
    let args = json_run(&server, "Run the echo.");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let outcome = run_binary(&refs, &[], &world.work, &world.home, b"");

    assert_eq!(
        outcome.code, 0,
        "the call was allowed: {:?}",
        outcome.stderr
    );
    let run_events = events(&String::from_utf8(outcome.stdout).expect("the events are text"));
    let result = event_of(&run_events, "tool.result").expect("the call ran");
    let output = result
        .get("output")
        .and_then(serde_json::Value::as_str)
        .expect("an output");
    assert!(
        output.contains("through") && output.contains("exit status: 0"),
        "the command ran: {output:?}"
    );
    assert_eq!(
        result.get("allowed_by").and_then(serde_json::Value::as_str),
        Some("rule"),
        "a rule allowed it: {result}"
    );
}

/// Case 4: a call that needs an answer, with nobody there. Exit 3, and
/// `tool.denied` with `by: "ask"` is in the events; the run goes on
/// with the model's answer and completes.
#[test]
fn a_call_that_needs_an_answer_with_nobody_there_exits_three() {
    let world = sandbox();
    let server = start_server();
    server.script(tool_call_stream(
        "call_1",
        "shell",
        r#"{"command":"rm -rf build"}"#,
    ));
    server.script(text_stream("The call was denied, so I stopped."));
    let args = json_run(&server, "Clean the build.");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let outcome = run_binary(&refs, &[], &world.work, &world.home, b"");

    assert_eq!(outcome.code, 3, "a call was denied");
    let run_events = events(&String::from_utf8(outcome.stdout).expect("the events are text"));
    let denied = event_of(&run_events, "tool.denied").expect("the denial is in the events");
    assert_eq!(
        denied.get("by").and_then(serde_json::Value::as_str),
        Some("ask"),
        "nobody answered: {denied}"
    );
    let completed = event_of(&run_events, "run.completed").expect("the run completed");
    assert_eq!(
        completed.get("status").and_then(serde_json::Value::as_str),
        Some("completed"),
        "the run went on: {completed}"
    );
    assert_eq!(
        completed.get("denied").and_then(serde_json::Value::as_u64),
        Some(1)
    );
}

/// Case 11: the fake model asks for `shell` with one command per name,
/// `printenv OMATIK_API_KEY` and then `printenv OPENAI_API_KEY` - this
/// machine's printenv prints nothing at all when the first name it is
/// given is missing, so one command with two names could never show
/// the second key's value here. With both variables set, and once more
/// with only `OPENAI_API_KEY` set, each command finds nothing: exit
/// status 1, and no value in what it wrote.
#[test]
fn the_key_is_not_in_what_a_command_sees() {
    let world = sandbox();
    let server = start_server();
    let omatik_key = "a-test-omatik-key";
    let openai_key = "a-test-openai-key";
    let omatik_command = r#"{"command":"printenv OMATIK_API_KEY"}"#;
    let openai_command = r#"{"command":"printenv OPENAI_API_KEY"}"#;
    // Two turns of calls, one per name, then the model's answer; the
    // same for the second run.
    for (call_one, call_two, answer) in [
        ("call_1", "call_2", "I could not see the key."),
        ("call_3", "call_4", "I could not see it either."),
    ] {
        server.script(tool_call_stream(call_one, "shell", omatik_command));
        server.script(tool_call_stream(call_two, "shell", openai_command));
        server.script(text_stream(answer));
    }
    // The command runs only when a rule allows it, so the test writes
    // the same rule case 3 does, for this command.
    std::fs::write(
        world.work.join("omatik.toml"),
        "[[rules]]\ntool = \"shell\"\ncommand = \"printenv *\"\ndecision = \"allow\"\n",
    )
    .expect("the test's omatik.toml is written");
    let args = json_run(&server, "What is the key?");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();

    // The results of a run, each asserted on its own.
    let results = |stdout: &str| -> Vec<serde_json::Value> {
        events(stdout)
            .into_iter()
            .filter(|event| {
                event.get("kind").and_then(serde_json::Value::as_str) == Some("tool.result")
            })
            .collect()
    };

    // Both variables set: each command finds its name gone.
    let outcome = run_binary(
        &refs,
        &[
            ("OMATIK_API_KEY".to_owned(), omatik_key.to_owned()),
            ("OPENAI_API_KEY".to_owned(), openai_key.to_owned()),
        ],
        &world.work,
        &world.home,
        b"",
    );
    assert_eq!(outcome.code, 0, "the command ran: {:?}", outcome.stderr);
    let stdout = String::from_utf8(outcome.stdout).expect("the events are text");
    assert!(
        !stdout.contains(omatik_key),
        "no key in the events: {stdout}"
    );
    assert!(
        !stdout.contains(openai_key),
        "no second key in the events: {stdout}"
    );
    let run_results = results(&stdout);
    assert_eq!(run_results.len(), 2, "one result per name: {stdout}");
    for result in &run_results {
        let output = result
            .get("output")
            .and_then(serde_json::Value::as_str)
            .expect("an output");
        assert!(
            output.contains("exit status: 1"),
            "printenv found nothing: {output:?}"
        );
        assert!(
            !output.contains(omatik_key) && !output.contains(openai_key),
            "no key in what the command wrote: {output:?}"
        );
        assert!(
            !output.contains("***"),
            "the mask had nothing to hide: {output:?}"
        );
    }

    // Once more, with only OPENAI_API_KEY set.
    let outcome = run_binary(
        &refs,
        &[("OPENAI_API_KEY".to_owned(), openai_key.to_owned())],
        &world.work,
        &world.home,
        b"",
    );
    assert_eq!(outcome.code, 0, "the command ran: {:?}", outcome.stderr);
    let stdout = String::from_utf8(outcome.stdout).expect("the events are text");
    assert!(
        !stdout.contains(openai_key),
        "no second key in the events: {stdout}"
    );
    let run_results = results(&stdout);
    assert_eq!(run_results.len(), 2, "one result per name: {stdout}");
    for result in &run_results {
        let output = result
            .get("output")
            .and_then(serde_json::Value::as_str)
            .expect("an output");
        assert!(
            output.contains("exit status: 1"),
            "printenv found nothing: {output:?}"
        );
        assert!(
            !output.contains(openai_key),
            "no second key in what the command wrote: {output:?}"
        );
    }
}

/// An address nothing answers at: a port that was taken and let go.
fn an_empty_address() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port is taken");
    let address = listener.local_addr().expect("the address is known");
    drop(listener);
    format!("http://{address}/v1")
}

/// The last event's kind and status, for the ends a run can come to.
fn the_last_status(text: &str) -> String {
    let last = text.lines().last().expect("the run wrote events");
    serde_json::from_str::<serde_json::Value>(last)
        .expect("the last line is one JSON object")
        .get("status")
        .and_then(serde_json::Value::as_str)
        .expect("the last event is a run.completed")
        .to_owned()
}

/// A run that fails still asks its hook at the end: the hook at
/// `run_finished` runs before the fatal `error`, the run's last state
/// is `failed` with exit 1, and the hook's own file holds the words it
/// wrote.
#[test]
fn a_run_that_fails_still_asks_the_hook_at_its_end() {
    let world = sandbox();
    std::fs::write(
        world.work.join("omatik.toml"),
        "[[hooks]]\nevent = \"run_finished\"\ncommand = \"echo finished >> seen.txt\"\n",
    )
    .expect("the file is written");
    let base_url = an_empty_address();
    let outcome = run_binary(
        &[
            "run",
            "--format",
            "json",
            "--model",
            "test-model",
            "--base-url",
            &base_url,
            "Say hello.",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );
    assert_eq!(outcome.code, 1, "the run failed");
    let stdout = String::from_utf8(outcome.stdout).expect("the events are text");
    let all = events(&stdout);
    let hook_ran = event_of(&all, "hook.ran").expect("the hook.ran event");
    assert_eq!(
        hook_ran.get("event"),
        Some(&serde_json::Value::from("run-finished")),
        "the hook ran at the run's end: {hook_ran}"
    );
    // The hook ran before the fatal error, in the order of the lines.
    let kind = |value: &serde_json::Value| {
        value
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .expect("an event line names its kind")
            .to_owned()
    };
    let hook_line = all
        .iter()
        .position(|value| kind(value) == "hook.ran")
        .expect("the hook.ran line");
    let error_line = all
        .iter()
        .position(|value| kind(value) == "error")
        .expect("the fatal error line");
    assert!(
        hook_line < error_line,
        "the hook ran before the error: hook at {hook_line}, error at {error_line}"
    );
    assert_eq!(
        the_last_status(&stdout),
        "failed",
        "the run's last state is failed"
    );
    let seen = std::fs::read_to_string(world.work.join("seen.txt")).expect("the hook wrote");
    assert_eq!(seen, "finished\n", "the hook's own file holds its words");
}

/// Case 5, nothing at the address: exit 1, and the last event says
/// failed. The error event is in the events before the end.
#[test]
fn nothing_at_the_address_exits_one_and_the_last_event_says_failed() {
    let world = sandbox();
    let base_url = an_empty_address();
    let outcome = run_binary(
        &[
            "run",
            "--format",
            "json",
            "--model",
            "test-model",
            "--base-url",
            &base_url,
            "Say hello.",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );

    assert_eq!(outcome.code, 1, "the run failed");
    assert!(
        outcome.stderr.is_empty(),
        "standard error is empty in JSON mode: {:?}",
        outcome.stderr
    );
    let stdout = String::from_utf8(outcome.stdout).expect("the events are text");
    assert_eq!(the_last_status(&stdout), "failed");
    let run_events = events(&stdout);
    let error = event_of(&run_events, "error").expect("an error is in the events");
    assert_eq!(
        error.get("fatal").and_then(serde_json::Value::as_bool),
        Some(true)
    );
}

/// Case 6, no model set: exit 2, nothing on standard output, and one
/// line on standard error that says how to set one.
#[test]
fn no_model_set_exits_two_with_one_line_on_standard_error() {
    let world = sandbox();
    let outcome = run_binary(&["run", "Say hello."], &[], &world.work, &world.home, b"");

    assert_eq!(outcome.code, 2);
    assert!(
        outcome.stdout.is_empty(),
        "nothing on standard output: {:?}",
        outcome.stdout
    );
    let stderr = String::from_utf8(outcome.stderr).expect("the reason is text");
    assert_eq!(
        stderr.lines().count(),
        1,
        "one line on standard error: {stderr:?}"
    );
    assert!(stderr.contains("--model"), "says how to set one: {stderr}");
}

/// Case 7, a broken `omatik.toml`: exit 2, nothing on standard output,
/// and one line on standard error that names the rule.
#[test]
fn a_broken_omatik_toml_exits_two_and_names_the_rule() {
    let world = sandbox();
    std::fs::write(
        world.work.join("omatik.toml"),
        "[[rules]]\ntool = \"shell\"\ndecision = \"maybe\"\n",
    )
    .expect("the test's omatik.toml is written");
    let server = start_server();
    let args = json_run(&server, "Say hello.");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let outcome = run_binary(&refs, &[], &world.work, &world.home, b"");

    assert_eq!(outcome.code, 2);
    assert!(
        outcome.stdout.is_empty(),
        "nothing on standard output: {:?}",
        outcome.stdout
    );
    let stderr = String::from_utf8(outcome.stderr).expect("the reason is text");
    assert_eq!(
        stderr.lines().count(),
        1,
        "one line on standard error: {stderr:?}"
    );
    assert!(stderr.contains("rule 1"), "names the rule: {stderr}");
}

/// A `--cwd` that names no directory stops the run before anything
/// runs: exit 2, and one line on standard error that names the
/// directory (added 2026-12-10, question 44, on the owner's standing
/// word).
#[test]
fn a_cwd_that_names_no_directory_exits_two_and_names_it() {
    let world = sandbox();
    let server = start_server();
    let args = json_run(&server, "Say hello.");
    let mut argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let missing = world.work.join("no-such-dir").display().to_string();
    let position = argv
        .iter()
        .position(|argument| *argument == "--base-url")
        .expect("the base url flag")
        + 2;
    argv.insert(position, "--cwd");
    argv.insert(position + 1, &missing);
    let outcome = run_binary(&argv, &[], &world.work, &world.home, b"");

    assert_eq!(outcome.code, 2);
    assert!(
        outcome.stdout.is_empty(),
        "nothing on standard output: {:?}",
        outcome.stdout
    );
    let stderr = String::from_utf8(outcome.stderr).expect("the reason is text");
    assert_eq!(
        stderr.lines().count(),
        1,
        "one line on standard error: {stderr:?}"
    );
    assert!(stderr.contains(&missing), "names the directory: {stderr}");
}

/// Case 8, `--max-turns 1` with a model that calls a tool: exit 4, and
/// the last event says limit. The call is denied by the default, the
/// turn is whole all the same, and the limit ends the run.
#[test]
fn a_max_turns_of_one_with_a_calling_model_exits_four() {
    let world = sandbox();
    let server = start_server();
    server.script(tool_call_stream(
        "call_1",
        "shell",
        r#"{"command":"echo through"}"#,
    ));
    let args = json_run(&server, "Run the echo.");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut argv: Vec<&str> = Vec::new();
    for argument in &refs {
        argv.push(argument);
        if *argument == "json" {
            argv.push("--max-turns");
            argv.push("1");
        }
    }
    let outcome = run_binary(&argv, &[], &world.work, &world.home, b"");

    assert_eq!(outcome.code, 4, "the run stopped at its limit");
    let stdout = String::from_utf8(outcome.stdout).expect("the events are text");
    assert_eq!(the_last_status(&stdout), "limit");
    // The call is denied by the default: no omatik.toml is in the
    // world, so the built-in default asks, and nobody is there to
    // answer.
    let run_events = events(&stdout);
    let denied = event_of(&run_events, "tool.denied").expect("the call was denied");
    assert_eq!(
        denied.get("by").and_then(serde_json::Value::as_str),
        Some("ask"),
        "the default asked, and nobody answered: {denied}"
    );
    assert_eq!(
        denied.get("reason").and_then(serde_json::Value::as_str),
        Some("nobody is there to answer"),
        "the reason is the default's own: {denied}"
    );
}

/// `max_turns` in `omatik.toml` reaches the run: with `max_turns = 0`
/// in the file and no flag, the run ends at the limit before its first
/// turn, exit 4, and nothing asked the model. With `--max-turns 1` on
/// the same file the flag wins, so the run asks the model once, and
/// what one turn gives ends at the limit all the same.
#[test]
fn max_turns_in_the_file_ends_the_run_at_the_limit_and_the_flag_wins() {
    let world = sandbox();
    std::fs::write(world.work.join("omatik.toml"), "max_turns = 0\n")
        .expect("the test's omatik.toml is written");
    // No server is needed: with the file's 0 the run ends before its
    // first turn, at an address nothing answers anyway.
    let outcome = run_binary(
        &[
            "run",
            "--format",
            "json",
            "--model",
            "test-model",
            "--base-url",
            "http://127.0.0.1:9/v1",
            "Say hello.",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );

    assert_eq!(
        outcome.code, 4,
        "the run ends at the limit: {:?}",
        outcome.stderr
    );
    let stdout = String::from_utf8(outcome.stdout).expect("the events are text");
    assert_eq!(the_last_status(&stdout), "limit");
    let run_events = events(&stdout);
    assert!(
        event_of(&run_events, "error").is_none(),
        "nothing asked the model: {stdout}"
    );

    // The flag wins over the file: the run asks the model once.
    let server = start_server();
    server.script(tool_call_stream(
        "call_1",
        "shell",
        r#"{"command":"echo through"}"#,
    ));
    let outcome = run_binary(
        &[
            "run",
            "--format",
            "json",
            "--model",
            "test-model",
            "--base-url",
            &server_url(&server),
            "--max-turns",
            "1",
            "Say hello.",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );

    assert_eq!(outcome.code, 4, "one turn, then the limit");
    let stdout = String::from_utf8(outcome.stdout).expect("the events are text");
    let run_events = events(&stdout);
    assert!(
        event_of(&run_events, "tool.call").is_some(),
        "the flag won, so the run asked the model: {stdout}"
    );
    assert_eq!(the_last_status(&stdout), "limit");
}

/// `--help` for the run command names the default of `--max-turns` in
/// the flag's own text: 50 by default.
#[test]
fn the_help_of_max_turns_names_the_default_of_fifty() {
    let outcome = run(&["run", "--help"]);
    assert_eq!(outcome.code, 0, "the help exits 0");
    let text = String::from_utf8(outcome.stdout).expect("the help is text");
    let lines: Vec<&str> = text.lines().collect();
    let position = lines
        .iter()
        .position(|line| line.contains("--max-turns"))
        .expect("the flag is in the help");
    // The flag's line, and the text under it, are what `--help` shows
    // for it.
    let under: String = lines
        .iter()
        .skip(position)
        .take(3)
        .copied()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        under.contains("50") && under.contains("by default"),
        "the flag's own text names the default: {under}"
    );
}

/// With only `HOME` set, and no `OMATIK_HOME`, the session is at
/// `<home>/.omatik/sessions/<run id>.jsonl`, and no `sessions`
/// directory is directly under `<home>`. The child's environment is
/// the test's own: `HOME` at a directory of the test's, a literal
/// `PATH`, nothing else.
#[test]
fn with_only_home_set_the_session_is_at_omatik_under_home() {
    let world = sandbox();
    let server = start_server();
    server.script(text_stream("All done."));
    let outcome = run_binary_with_environment(
        &[
            "run",
            "--format",
            "json",
            "--model",
            "test-model",
            "--base-url",
            &server_url(&server),
            "Say hello.",
        ],
        &[("HOME".to_owned(), world.home.display().to_string())],
        &world.work,
        b"",
    );

    assert_eq!(outcome.code, 0, "the run completed: {:?}", outcome.stderr);
    let run_id = run_id_of(&String::from_utf8(outcome.stdout).expect("the events are text"));
    let session = std::fs::read_to_string(
        world
            .home
            .join(".omatik")
            .join("sessions")
            .join(format!("{run_id}.jsonl")),
    )
    .expect("the session file is at <home>/.omatik/sessions");
    assert!(session.contains("\"run.started\""), "the session is there");
    assert!(
        !world.home.join("sessions").exists(),
        "no sessions directory directly under <home>"
    );
}

/// A resumed run sends the model a result for a call the older run had
/// denied: the second request holds a `tool` message for the call, so
/// the history never carries a call without its answer.
#[test]
fn a_resumed_run_sends_a_result_for_a_call_the_older_run_had_denied() {
    let world = sandbox();
    let server = start_server();
    server.script(tool_call_stream(
        "call_1",
        "shell",
        r#"{"command":"rm -rf build"}"#,
    ));
    // The first run takes two turns: the call, then its answer after
    // the denial. The second run's request is the third.
    server.script(text_stream("The call was denied, so I stopped."));
    server.script(text_stream("Continuing."));
    let args = json_run(&server, "Clean the build.");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let first = run_binary(&refs, &[], &world.work, &world.home, b"");
    assert_eq!(first.code, 3, "the call was denied");
    let run_id = run_id_of(&String::from_utf8(first.stdout).expect("the events are text"));

    let args = json_run(&server, "What next?");
    let mut argv: Vec<&str> = Vec::new();
    for argument in &args {
        argv.push(argument);
        if *argument == "json" {
            argv.push("--resume");
            argv.push(&run_id);
        }
    }
    let second = run_binary(&argv, &[], &world.work, &world.home, b"");
    assert_eq!(
        second.code, 0,
        "the second run completed: {:?}",
        second.stderr
    );

    // The second run's request, as the fake server recorded it, holds a
    // tool message for the call the older run denied.
    let requests = server.requests();
    assert_eq!(requests.len(), 3, "two turns, then the resumed run");
    let asked = String::from_utf8(requests[2].body.clone()).expect("the body is text");
    assert!(
        asked.contains("\"role\":\"tool\"") && asked.contains("\"tool_call_id\":\"call_1\""),
        "the resumed run's request holds a tool message for the denied call: {asked}"
    );
}

/// Case 9, resume: a second run with `--resume <run id>` starts from
/// the first run's conversation, its first event names the old run in
/// `resumed`, and what the model is asked carries the older
/// conversation.
#[test]
fn a_second_run_resumes_from_the_first_ones_conversation() {
    let world = sandbox();
    let server = start_server();
    server.script(text_stream("First answer."));
    server.script(text_stream("Second answer."));
    let args = json_run(&server, "Say hello.");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let first = run_binary(&refs, &[], &world.work, &world.home, b"");
    assert_eq!(first.code, 0, "the first run completed");
    let run_id = run_id_of(&String::from_utf8(first.stdout).expect("the events are text"));

    let args = json_run(&server, "What next?");
    let mut argv: Vec<&str> = Vec::new();
    for argument in &args {
        argv.push(argument);
        if *argument == "json" {
            argv.push("--resume");
            argv.push(&run_id);
        }
    }
    let second = run_binary(&argv, &[], &world.work, &world.home, b"");
    assert_eq!(second.code, 0, "the second run completed");

    let second_events = events(&String::from_utf8(second.stdout).expect("the events are text"));
    let started = second_events.first().expect("the run starts");
    assert_eq!(
        started.get("resumed").and_then(serde_json::Value::as_str),
        Some(run_id.as_str()),
        "the first event names the old run: {started}"
    );

    // What the model is asked: the older conversation, then the new
    // prompt. The first request was the first run's own.
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "one request per turn");
    let asked = String::from_utf8(requests[1].body.clone()).expect("the body is text");
    assert!(
        asked.contains("Say hello.") && asked.contains("First answer."),
        "the older conversation is in it: {asked}"
    );
    assert!(asked.contains("What next?"), "the new prompt is in it");
}

/// Case 9, continue: `--continue` picks the latest run started in that
/// directory, and a run that cannot be found is exit 2.
#[test]
fn continue_picks_the_latest_run_and_a_missing_run_exits_two() {
    let world = sandbox();
    let server = start_server();
    server.script(text_stream("First answer."));
    server.script(text_stream("Second answer."));
    server.script(text_stream("Third answer."));
    let args = json_run(&server, "First prompt.");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let first = run_binary(&refs, &[], &world.work, &world.home, b"");
    assert_eq!(first.code, 0);
    let args = json_run(&server, "Second prompt.");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let second = run_binary(&refs, &[], &world.work, &world.home, b"");
    assert_eq!(second.code, 0);
    let latest = run_id_of(&String::from_utf8(second.stdout).expect("the events are text"));

    let args = json_run(&server, "Third prompt.");
    let mut argv: Vec<&str> = Vec::new();
    for argument in &args {
        argv.push(argument);
        if *argument == "json" {
            argv.push("--continue");
        }
    }
    let third = run_binary(&argv, &[], &world.work, &world.home, b"");
    assert_eq!(third.code, 0, "the continued run completed");
    let started = events(&String::from_utf8(third.stdout).expect("the events are text"))
        .first()
        .expect("the run starts")
        .clone();
    assert_eq!(
        started.get("resumed").and_then(serde_json::Value::as_str),
        Some(latest.as_str()),
        "the latest run is the one continued: {started}"
    );

    // A run that cannot be found is a usage error: one that is not a
    // run id, and an empty directory.
    let missing = run_binary(
        &[
            "run",
            "--model",
            "test-model",
            "--base-url",
            &server_url(&server),
            "--resume",
            "not-a-run-id",
            "Say hello.",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );
    assert_eq!(missing.code, 2);
    assert!(missing.stdout.is_empty());
    let empty = run_binary(
        &[
            "run",
            "--format",
            "json",
            "--model",
            "test-model",
            "--base-url",
            &server_url(&server),
            "--continue",
            "Say hello.",
        ],
        &[],
        &world.home,
        &world.home,
        b"",
    );
    assert_eq!(empty.code, 2, "no run started in that directory");
}

/// Case 10: the prompt on standard input, with `-` and with no
/// argument, gives the same answer as the same prompt given as an
/// argument.
#[test]
fn the_prompt_on_standard_input_gives_the_same_answer_as_the_argument() {
    let world = sandbox();
    let server = start_server();
    server.script(text_stream("All done."));
    server.script(text_stream("All done."));
    server.script(text_stream("All done."));
    let base = vec![
        "run".to_owned(),
        "--model".to_owned(),
        "test-model".to_owned(),
        "--base-url".to_owned(),
        server_url(&server),
    ];
    let mut as_argument = base.clone();
    as_argument.push("Say hello.".to_owned());
    let mut with_dash = base.clone();
    with_dash.push("-".to_owned());
    let on_stdin = base;

    let as_argument_refs: Vec<&str> = as_argument.iter().map(String::as_str).collect();
    let with_dash_refs: Vec<&str> = with_dash.iter().map(String::as_str).collect();
    let on_stdin_refs: Vec<&str> = on_stdin.iter().map(String::as_str).collect();

    let as_argument = run_binary(&as_argument_refs, &[], &world.work, &world.home, b"");
    let with_dash = run_binary(
        &with_dash_refs,
        &[],
        &world.work,
        &world.home,
        b"Say hello.",
    );
    let on_stdin = run_binary(&on_stdin_refs, &[], &world.work, &world.home, b"Say hello.");

    for (name, outcome) in [("with -", &with_dash), ("on stdin", &on_stdin)] {
        assert_eq!(outcome.code, 0, "{name}: the run completed");
        assert_eq!(
            String::from_utf8_lossy(&outcome.stdout),
            String::from_utf8_lossy(&as_argument.stdout),
            "{name}: the same answer as the same prompt as an argument"
        );
    }
}

/// Case 12, on Unix only: a first Ctrl-C ends the run at its next step.
/// The test starts the binary against a model server that holds its
/// answer, waits until the server has the request, sends the interrupt
/// signal to the child, and the run ends with exit 130 and `stopped`
/// last, its events whole in the session file.
#[cfg(unix)]
#[test]
fn a_first_ctrl_c_ends_the_run_stopped_with_exit_130() {
    use std::io::Read as _;
    use std::process::Command;
    use std::time::{Duration, Instant};

    let world = sandbox();
    let server = start_server();
    // The model server holds its answer: nothing is written until long
    // after the test has sent the signal, so the run is waiting on the
    // model when it comes.
    server.script(ScriptedResponse {
        before: Duration::from_secs(60),
        abort: false,
        status: 200,
        headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
        body: vec![Piece {
            delay: Duration::ZERO,
            bytes: b"data: {\"choices\":[{\"delta\":{\"content\":\"late\"}}]}\n\n".to_vec(),
        }],
    });
    let args = json_run(&server, "Say hello.");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut child = spawn_binary(&refs, &[], &world.work, &world.home, b"");

    // The signal goes when the server has the request, so the handler
    // is in place.
    let deadline = Instant::now() + Duration::from_secs(30);
    while server.requests().is_empty() {
        assert!(Instant::now() < deadline, "the model never got the request");
        std::thread::sleep(Duration::from_millis(20));
    }
    let signal = Command::new("/bin/kill")
        .args(["-s", "INT", &child.id().to_string()])
        .status()
        .expect("the signal is sent");
    assert!(signal.success(), "the signal was sent to the child");

    // The child ends on its own, bounded: the run ends at its next
    // step.
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        match child.try_wait().expect("the child's status is known") {
            Some(status) => break status,
            None => {
                assert!(
                    Instant::now() < deadline,
                    "the child did not end after the interrupt"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    };
    assert_eq!(status.code(), Some(130), "the run was interrupted");

    let mut stdout = Vec::new();
    child
        .stdout
        .take()
        .expect("standard output is piped")
        .read_to_end(&mut stdout)
        .expect("the events are read");
    let stdout = String::from_utf8(stdout).expect("the events are text");
    assert_eq!(the_last_status(&stdout), "stopped");

    // The session file is complete: the same bytes as the events.
    let run_id = run_id_of(&stdout);
    let session =
        std::fs::read_to_string(world.home.join("sessions").join(format!("{run_id}.jsonl")))
            .expect("the session file is there");
    assert_eq!(
        stdout, session,
        "the events and the session are the same bytes"
    );
}

/// The tools work in the run's working directory, and the default
/// policy file is read from there: `--cwd` points at a directory of
/// the test's own whose `omatik.toml` allows `pwd`, the current
/// directory has no `omatik.toml`, the model asks for `pwd`, and the
/// `tool.result` names the `--cwd` directory in its canonical
/// spelling, allowed by the rule of the `--cwd` directory's own file.
#[test]
fn the_tools_work_in_the_cwd_directory_and_read_its_policy() {
    let world = sandbox();
    let run_dir = world.root().join("run-here");
    std::fs::create_dir_all(&run_dir).expect("the run directory is made");
    // The run directory is a root of its own, like every working
    // directory the harness makes: nothing above it is read.
    std::fs::write(run_dir.join(".git"), "gitdir: elsewhere\n")
        .expect("the run directory's .git is written");
    std::fs::write(
        run_dir.join("omatik.toml"),
        "[[rules]]\ntool = \"shell\"\ncommand = \"pwd\"\ndecision = \"allow\"\n",
    )
    .expect("the run directory's omatik.toml is written");
    let canonical = std::fs::canonicalize(&run_dir).expect("the run directory resolves");
    let server = start_server();
    server.script(tool_call_stream("call_1", "shell", r#"{"command":"pwd"}"#));
    server.script(text_stream("There you are."));
    let outcome = run_binary(
        &[
            "run",
            "--format",
            "json",
            "--model",
            "test-model",
            "--base-url",
            &server_url(&server),
            "--cwd",
            &canonical.display().to_string(),
            "Where are we?",
        ],
        &[],
        &world.work,
        &world.home,
        b"",
    );

    assert_eq!(outcome.code, 0, "the run completed: {:?}", outcome.stderr);
    let run_events = events(&String::from_utf8(outcome.stdout).expect("the events are text"));
    let result = event_of(&run_events, "tool.result").expect("the call ran");
    let output = result
        .get("output")
        .and_then(serde_json::Value::as_str)
        .expect("an output");
    assert!(
        output.contains(&canonical.display().to_string()),
        "the tool worked in the --cwd directory: {output:?}"
    );
    assert_eq!(
        result.get("allowed_by").and_then(serde_json::Value::as_str),
        Some("rule"),
        "the policy file of the --cwd directory allowed it: {result}"
    );
}

/// With an `AGENTS.md` in the working directory, its text is in the
/// `prompt` event of role `system`, under its `# From:` header, behind
/// the base text (in-5). The run's working directory is a root of its
/// own, so nothing above it is read, whatever the checkout the tests
/// sit in holds.
#[test]
fn an_agents_md_in_the_working_directory_is_in_the_system_prompt() {
    let world = sandbox();
    let agents = world.work.join("AGENTS.md");
    std::fs::write(&agents, "the project's own rules\n").expect("the AGENTS.md is written");
    let server = start_server();
    server.script(text_stream("All done."));
    let args = json_run(&server, "Say hello.");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let outcome = run_binary(&refs, &[], &world.work, &world.home, b"");

    assert_eq!(outcome.code, 0, "the run completed: {:?}", outcome.stderr);
    let run_events = events(&String::from_utf8(outcome.stdout).expect("the events are text"));
    let prompt = event_of(&run_events, "prompt").expect("the prompts are emitted");
    assert_eq!(
        prompt.get("role").and_then(serde_json::Value::as_str),
        Some("system"),
        "the first prompt is the system one: {prompt}"
    );
    let text = prompt
        .get("text")
        .and_then(serde_json::Value::as_str)
        .expect("a prompt has text");
    // The whole system prompt: the base text and the one piece, and
    // nothing else, so a word read from above the sandbox shows.
    assert_eq!(
        text,
        format!(
            "{}\n\n# From: {}\nthe project's own rules\n",
            omatik_instructions::BASE_TEXT,
            agents.display()
        ),
        "the base text and the one piece, and nothing else: {text:?}"
    );
}

/// With a skill in the working directory, the skill is listed in the
/// system `prompt`, and the model reads the file itself: the fake
/// model asks for `read_file`, and the `tool.result` holds the skill's
/// text (in-5).
#[test]
fn a_skill_is_listed_in_the_system_prompt_and_read_file_returns_its_text() {
    let world = sandbox();
    let skill_dir = world.work.join(".agents").join("skills").join("greet");
    std::fs::create_dir_all(&skill_dir).expect("the skill's directory is made");
    let skill_file = skill_dir.join("SKILL.md");
    std::fs::write(
        &skill_file,
        "---\nname: greet\ndescription: how to greet.\n---\n\nSay hello kindly.\n",
    )
    .expect("the skill's file is written");

    let server = start_server();
    server.script(tool_call_stream(
        "call_1",
        "read_file",
        &format!(r#"{{"path":"{}"}}"#, skill_file.display()),
    ));
    server.script(text_stream("Done."));
    let args = json_run(&server, "Use the skill.");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let outcome = run_binary(&refs, &[], &world.work, &world.home, b"");

    assert_eq!(outcome.code, 0, "the run completed: {:?}", outcome.stderr);
    let run_events = events(&String::from_utf8(outcome.stdout).expect("the events are text"));
    let prompt = event_of(&run_events, "prompt").expect("the prompts are emitted");
    let text = prompt
        .get("text")
        .and_then(serde_json::Value::as_str)
        .expect("a prompt has text");
    // The whole system prompt: the base text and the one skill line,
    // and nothing else, so a skill read from above the sandbox shows.
    assert_eq!(
        text,
        format!(
            "{}\n\n- greet: how to greet. ({})",
            omatik_instructions::BASE_TEXT,
            skill_file.display()
        ),
        "the base text and the one skill line, and nothing else: {text:?}"
    );
    let result = event_of(&run_events, "tool.result").expect("the call ran");
    let output = result
        .get("output")
        .and_then(serde_json::Value::as_str)
        .expect("an output");
    assert!(
        output.contains("Say hello kindly."),
        "the tool result holds the skill's text: {output:?}"
    );
}

/// A `before_tool` hook that exits 2 blocks a call the policy allowed:
/// the call is a `read_file`, which the default allows. The exit code
/// is 3, the events hold `hook.ran` with `blocked: true` and then
/// `tool.denied` with `by: "hook"`, and the model's next ask holds the
/// hook's own text as the tool result.
#[test]
fn a_before_tool_hook_that_blocks_an_allowed_call_denies_it() {
    let world = sandbox();
    std::fs::write(
        world.work.join("omatik.toml"),
        "[[hooks]]\nevent = \"before_tool\"\ncommand = \"echo no way >&2; exit 2\"\n",
    )
    .expect("the file is written");
    std::fs::write(world.work.join("notes.txt"), "the notes").expect("the notes are written");
    let server = start_server();
    server.script(tool_call_stream(
        "call_1",
        "read_file",
        r#"{"path":"notes.txt"}"#,
    ));
    server.script(text_stream("Skipping it."));
    let args = json_run(&server, "Read the notes.");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let outcome = run_binary(&refs, &[], &world.work, &world.home, b"");
    assert_eq!(outcome.code, 3, "a call was denied: {:?}", outcome.stderr);
    let all = events(&String::from_utf8(outcome.stdout).expect("the events are text"));
    let hook_ran = event_of(&all, "hook.ran").expect("the hook.ran event");
    assert_eq!(
        hook_ran.get("blocked"),
        Some(&serde_json::Value::from(true)),
        "the hook blocked: {hook_ran}"
    );
    assert_eq!(
        hook_ran.get("error"),
        Some(&serde_json::Value::from("no way")),
        "the hook's own text is in the event: {hook_ran}"
    );
    let denied = event_of(&all, "tool.denied").expect("the tool.denied event");
    assert_eq!(
        denied.get("by"),
        Some(&serde_json::Value::from("hook")),
        "a hook denied the call: {denied}"
    );
    assert_eq!(
        denied.get("reason"),
        Some(&serde_json::Value::from("no way")),
        "the reason is the hook's own text: {denied}"
    );
    // The model's next ask holds the hook's own text as the tool
    // result.
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "the call, then the result going back");
    let asked = String::from_utf8(requests[1].body.clone()).expect("the body is text");
    assert!(
        asked.contains("no way"),
        "the hook's text is in what the model is asked: {asked}"
    );
}

/// A hook that exits 1 is reported in `hook.ran`, and the tool runs.
/// The hook says, in fixed words to a file, whether each key variable
/// is set - by `${name+x}`, so a variable set to an empty value is
/// still set - and the run is handed both keys in its environment, and
/// the hook says of both that it is not. No environment value is
/// printed.
#[test]
fn an_exit_one_hook_is_reported_the_tool_runs_and_the_keys_are_not_handed_on() {
    let world = sandbox();
    std::fs::write(
        world.work.join("omatik.toml"),
        r#"[[hooks]]
event = "before_tool"
command = "if [ -z \"${OMATIK_API_KEY+x}\" ]; then echo OMATIK_UNSET >> seen.txt; else echo OMATIK_SET >> seen.txt; fi; if [ -z \"${OPENAI_API_KEY+x}\" ]; then echo OPENAI_UNSET >> seen.txt; else echo OPENAI_SET >> seen.txt; fi; exit 1"
"#,
    )
    .expect("the file is written");
    std::fs::write(world.work.join("notes.txt"), "the notes").expect("the notes are written");
    let server = start_server();
    server.script(tool_call_stream(
        "call_1",
        "read_file",
        r#"{"path":"notes.txt"}"#,
    ));
    server.script(text_stream("Read it."));
    let args = json_run(&server, "Read the notes.");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let environment = vec![
        (
            "OMATIK_API_KEY".to_owned(),
            "the-omatik-key-value".to_owned(),
        ),
        (
            "OPENAI_API_KEY".to_owned(),
            "the-openai-key-value".to_owned(),
        ),
    ];
    let outcome = run_binary(&refs, &environment, &world.work, &world.home, b"");
    assert_eq!(outcome.code, 0, "the run completed: {:?}", outcome.stderr);
    let all = events(&String::from_utf8(outcome.stdout).expect("the events are text"));
    let hook_ran = event_of(&all, "hook.ran").expect("the hook.ran event");
    assert_eq!(
        hook_ran.get("blocked"),
        Some(&serde_json::Value::from(false)),
        "exit 1 is never a block: {hook_ran}"
    );
    let error = hook_ran
        .get("error")
        .and_then(serde_json::Value::as_str)
        .expect("exit 1 is an error");
    assert!(error.contains("status 1"), "{error}");
    assert!(
        event_of(&all, "tool.result").is_some(),
        "the tool ran: the result is in the events"
    );
    // The hook saw neither key variable, in its own fixed words. The
    // values the run was handed are nowhere in what it wrote.
    let seen = std::fs::read_to_string(world.work.join("seen.txt")).expect("the hook reported");
    assert_eq!(
        seen, "OMATIK_UNSET\nOPENAI_UNSET\n",
        "neither key variable is handed on: {seen:?}"
    );
}

/// A mistake in a `[[hooks]]` table is exit 2 before anything runs,
/// and the line names the hook.
#[test]
fn a_mistake_in_the_hooks_table_exits_two_naming_the_hook() {
    let world = sandbox();
    std::fs::write(
        world.work.join("omatik.toml"),
        "[[hooks]]\nevent = \"whenever\"\ncommand = \"echo x\"\n",
    )
    .expect("the file is written");
    let outcome = run_binary(
        &["run", "--format", "json", "--model", "test-model", "Read."],
        &[],
        &world.work,
        &world.home,
        b"",
    );
    assert_eq!(outcome.code, 2, "a mistake in a hook is a usage error");
    let stderr = String::from_utf8_lossy(&outcome.stderr);
    assert!(stderr.contains("hook 1"), "{stderr}");
}

/// A `before_tool` hook that exits 0 lets the allowed call run.
#[test]
fn an_exit_zero_hook_lets_the_tool_run() {
    let world = sandbox();
    std::fs::write(
        world.work.join("omatik.toml"),
        "[[hooks]]\nevent = \"before_tool\"\ncommand = \"echo hi\"\n",
    )
    .expect("the file is written");
    std::fs::write(world.work.join("notes.txt"), "the notes").expect("the notes are written");
    let server = start_server();
    server.script(tool_call_stream(
        "call_1",
        "read_file",
        r#"{"path":"notes.txt"}"#,
    ));
    server.script(text_stream("Read it."));
    let args = json_run(&server, "Read the notes.");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let outcome = run_binary(&refs, &[], &world.work, &world.home, b"");
    assert_eq!(outcome.code, 0, "the run completed: {:?}", outcome.stderr);
    let all = events(&String::from_utf8(outcome.stdout).expect("the events are text"));
    let hook_ran = event_of(&all, "hook.ran").expect("the hook.ran event");
    assert_eq!(
        hook_ran.get("blocked"),
        Some(&serde_json::Value::from(false)),
        "exit 0 goes on: {hook_ran}"
    );
    assert!(
        event_of(&all, "tool.result").is_some(),
        "the tool ran: the result is in the events"
    );
}

/// A hook is given the run's own id: the `run` in its JSON is the id
/// of the run's own `run.started`.
#[test]
fn the_hook_is_given_the_runs_own_id() {
    let world = sandbox();
    std::fs::write(
        world.work.join("omatik.toml"),
        "[[hooks]]\nevent = \"run_started\"\ncommand = \"cat > captured.json\"\n",
    )
    .expect("the file is written");
    let server = start_server();
    server.script(text_stream("All done."));
    let args = json_run(&server, "Say hello.");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let outcome = run_binary(&refs, &[], &world.work, &world.home, b"");
    assert_eq!(outcome.code, 0, "the run completed: {:?}", outcome.stderr);
    let run_id = run_id_of(&String::from_utf8(outcome.stdout).expect("the events are text"));
    let captured = std::fs::read_to_string(world.work.join("captured.json"))
        .expect("the hook copied its input");
    let given: serde_json::Value = serde_json::from_str(&captured).expect("the copy is JSON");
    assert_eq!(
        given.get("run"),
        Some(&serde_json::Value::from(run_id.as_str())),
        "the run's own id: {given}"
    );
    assert_eq!(
        given.get("event"),
        Some(&serde_json::Value::from("run_started")),
        "the moment: {given}"
    );
}

/// A `hooks` key that is not a list of tables is exit 2, and the
/// standard error is the hooks crate's own words: the file is valid
/// TOML, and the key's shape is what is wrong.
#[test]
fn a_hooks_key_of_the_wrong_shape_exits_two_saying_list_of_tables() {
    let world = sandbox();
    std::fs::write(world.work.join("omatik.toml"), "hooks = 3\n").expect("the file is written");
    let outcome = run_binary(
        &["run", "--format", "json", "--model", "test-model", "Read."],
        &[],
        &world.work,
        &world.home,
        b"",
    );
    assert_eq!(outcome.code, 2, "a wrong-shaped key is a usage error");
    let stderr = String::from_utf8_lossy(&outcome.stderr);
    assert!(
        stderr.contains("list of tables"),
        "the hooks crate's words are what the user sees: {stderr}"
    );
}

/// A `rules` key that is not a list of tables is exit 2, and the
/// standard error is the policy crate's own words: the binary's reader
/// holds the key in any shape, the policy crate reads the text, and
/// nothing is written to standard output.
#[test]
fn a_rules_key_of_the_wrong_shape_exits_two_with_the_policy_crate_s_words() {
    let world = sandbox();
    std::fs::write(world.work.join("omatik.toml"), "rules = 3\n").expect("the file is written");
    let outcome = run_binary(
        &["run", "--format", "json", "--model", "test-model", "Read."],
        &[],
        &world.work,
        &world.home,
        b"",
    );
    assert_eq!(outcome.code, 2, "a wrong-shaped key is a usage error");
    assert!(
        outcome.stdout.is_empty(),
        "nothing is written to standard output: {:?}",
        String::from_utf8_lossy(&outcome.stdout)
    );
    let stderr = String::from_utf8_lossy(&outcome.stderr);
    assert!(
        stderr.contains("omatik.toml is not valid TOML"),
        "the policy crate's words are what the user sees: {stderr}"
    );
    let messages = stderr
        .lines()
        .filter(|line| line.starts_with("omatik: "))
        .count();
    assert_eq!(messages, 1, "one message, and nothing else: {stderr}");
}

/// The MCP end-to-end cases. The fake MCP server is the `sh` script of
/// `omatik-mcp`'s `testing` feature: the test writes it to a file of
/// its own and names it in the `omatik.toml` of the sandbox, with the
/// log the script appends to as its second file.
///
/// The cases are of a build that knows the servers: in the light
/// build the table is ignored, no server starts, and every case would
/// fail there, so the whole module is behind `#[cfg(feature = "mcp")]`
/// and `just check`'s light shape runs none of it.
#[cfg(feature = "mcp")]
mod mcp_end_to_end {
    use omatik_mcp::testing::script_text as mcp_script_text;

    use super::*;

    /// Writes the fake MCP server's script and log beside the
    /// `omatik.toml` of the directory the test names (the run's
    /// working directory, which a `--cwd` test points elsewhere), and
    /// appends the `[[mcp.servers]]` table onto that file, beside any
    /// text a test already put there. The table is written with the
    /// toml crate: a path spelled with Rust's `{:?}` escapes what TOML
    /// does not read (a directory name with a zero-width space comes
    /// out `\u{200b}`), while the toml crate writes the characters as
    /// themselves.
    fn write_mcp_server(dir: &std::path::Path, mode: &str) -> std::path::PathBuf {
        let script = dir.join("fake-mcp.sh");
        std::fs::write(&script, mcp_script_text()).expect("the MCP script is written");
        let log = dir.join("mcp-requests.log");
        let mut server = toml::Table::new();
        server.insert("name".into(), "docs".into());
        server.insert("command".into(), "/bin/sh".into());
        server.insert(
            "args".into(),
            toml::Value::Array(vec![
                script.display().to_string().into(),
                log.display().to_string().into(),
                mode.into(),
            ]),
        );
        let mut mcp = toml::Table::new();
        mcp.insert("servers".into(), toml::Value::Array(vec![server.into()]));
        let mut root = toml::Table::new();
        root.insert("mcp".into(), mcp.into());
        let mut text = std::fs::read_to_string(dir.join("omatik.toml")).unwrap_or_default();
        text.push('\n');
        text.push_str(&toml::to_string(&root).expect("the server table serializes"));
        std::fs::write(dir.join("omatik.toml"), text).expect("the omatik.toml is written");
        log
    }

    /// Case mcp-1: a call of `mcp__docs__search` runs through the policy
    /// (the rule names the tool) and its result is in the events. The
    /// read-only default case is the next test's.
    #[test]
    fn an_mcp_tool_call_runs_through_the_policy() {
        let world = sandbox();
        // The rule names the tool and nothing else: an MCP call carries no
        // `command` argument, so a rule narrowed by one would never match.
        // The rules go in first; the mcp table is appended to the same
        // file after them.
        std::fs::write(
            world.work.join("omatik.toml"),
            "[[rules]]\ntool = \"mcp__docs__search\"\ndecision = \"allow\"\n",
        )
        .expect("the sandbox's omatik.toml is written");
        let _log = write_mcp_server(&world.work, "none");
        let server = start_server();
        server.script(tool_call_stream(
            "call_1",
            "mcp__docs__search",
            r#"{"query":"the docs"}"#,
        ));
        server.script(text_stream("Found it."));
        let args = json_run(&server, "Search the docs.");
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let outcome = run_binary(&refs, &[], &world.work, &world.home, b"");

        assert_eq!(outcome.code, 0, "the call ran: {:?}", outcome.stderr);
        let run_events = events(&String::from_utf8(outcome.stdout).expect("the events are text"));
        let result = event_of(&run_events, "tool.result").expect("the mcp call ran");
        // The rule allowed it, not the default: the test is named for
        // the policy, so the decision is what it pins.
        assert_eq!(
            result.get("allowed_by").and_then(serde_json::Value::as_str),
            Some("rule"),
            "the rule allowed the call, not the default: {result}"
        );
        assert_eq!(
            result.get("tool").and_then(serde_json::Value::as_str),
            Some("mcp__docs__search"),
            "the tool as the model spelled it: {result}"
        );
        let output = result
            .get("output")
            .and_then(serde_json::Value::as_str)
            .expect("an output");
        assert!(
            output.contains("found") && output.contains("also found"),
            "the server's answer is in the result: {output:?}"
        );
    }

    /// Case mcp-1b: `mcp__docs__lookup` with no rule naming it is allowed
    /// by the built-in default (`allowed_by: "default"`), because its
    /// server marked it read-only.
    #[test]
    fn an_mcp_read_only_tool_is_allowed_by_the_default() {
        let world = sandbox();
        let _log = write_mcp_server(&world.work, "none");
        let server = start_server();
        server.script(tool_call_stream("call_1", "mcp__docs__lookup", "{}"));
        server.script(text_stream("Looked it up."));
        let args = json_run(&server, "Look up one entry.");
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let outcome = run_binary(&refs, &[], &world.work, &world.home, b"");

        assert_eq!(
            outcome.code, 0,
            "the read-only tool was allowed: {:?}",
            outcome.stderr
        );
        let run_events = events(&String::from_utf8(outcome.stdout).expect("the events are text"));
        let result = event_of(&run_events, "tool.result").expect("the mcp call ran");
        assert_eq!(
            result.get("tool").and_then(serde_json::Value::as_str),
            Some("mcp__docs__lookup")
        );
        assert_eq!(
            result.get("allowed_by").and_then(serde_json::Value::as_str),
            Some("default"),
            "the built-in default allowed the read-only tool: {result}"
        );
    }

    /// Case mcp-2: a call a rule denies gives `tool.denied` with
    /// `by: "policy"`, and the server is never asked the call: its log
    /// holds what the server was asked before the call (the handshake and
    /// the listing) and no `tools/call`. The rules go in first; the mcp
    /// table is appended to the same file after them.
    #[test]
    fn a_denied_mcp_call_reaches_no_server() {
        let world = sandbox();
        std::fs::write(
            world.work.join("omatik.toml"),
            "[[rules]]\ntool = \"mcp__docs__*\"\ndecision = \"deny\"\n",
        )
        .expect("the sandbox's omatik.toml is written");
        let log = write_mcp_server(&world.work, "none");
        let server = start_server();
        server.script(tool_call_stream(
            "call_1",
            "mcp__docs__search",
            r#"{"query":"x"}"#,
        ));
        server.script(text_stream("The call was denied, so I stopped."));
        let args = json_run(&server, "Search the docs.");
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let outcome = run_binary(&refs, &[], &world.work, &world.home, b"");

        assert_eq!(outcome.code, 3, "a call was denied");
        let run_events = events(&String::from_utf8(outcome.stdout).expect("the events are text"));
        let denied = event_of(&run_events, "tool.denied").expect("the denial is in the events");
        assert_eq!(
            denied.get("by").and_then(serde_json::Value::as_str),
            Some("policy"),
            "the rule denied it: {denied}"
        );
        let written = std::fs::read_to_string(&log).expect("the log is written");
        assert!(
            written.contains("initialize") && written.contains("tools/list"),
            "the server came up and was listed: {written:?}"
        );
        assert!(
            !written.contains("tools/call"),
            "the server was never asked the call: {written:?}"
        );
    }

    #[test]
    fn an_mcp_server_that_exits_at_once_is_an_error_that_is_not_fatal() {
        let world = sandbox();
        let _log = write_mcp_server(&world.work, "exit");
        let server = start_server();
        server.script(text_stream(
            "The server was down, so I answered from what I know.",
        ));
        let args = json_run(&server, "Search the docs.");
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let outcome = run_binary(&refs, &[], &world.work, &world.home, b"");

        assert_eq!(outcome.code, 0, "the run goes on: {:?}", outcome.stderr);
        let run_events = events(&String::from_utf8(outcome.stdout).expect("the events are text"));
        let error = event_of(&run_events, "error").expect("the problem is in the events");
        assert_eq!(
            error.get("fatal").and_then(serde_json::Value::as_bool),
            Some(false),
            "not fatal: {error}"
        );
        let completed = event_of(&run_events, "run.completed").expect("the run completed");
        assert_eq!(
            completed.get("status").and_then(serde_json::Value::as_str),
            Some("completed"),
            "the run went on: {completed}"
        );
    }

    /// Question 70, end to end: the server runs in the run's working
    /// directory, not in the directory the binary runs in. `--cwd` names
    /// a directory of the test's own; the fake server, in its `where`
    /// mode, writes `pwd -P` first in its log, and the model answers with
    /// text only, because the server starts when the run gets ready,
    /// before the first request. The log's first line is the `--cwd`
    /// directory in its canonical spelling, and it is not the canonical
    /// spelling of the binary's own directory.
    #[test]
    fn an_mcp_server_runs_in_the_cwd_directory() {
        let world = sandbox();
        // The name holds a zero-width space: a path spelled with
        // Rust's `{:?}` would escape it, and TOML would not read that
        // spelling. The table is written with the toml crate, so the
        // name travels as itself.
        let run_dir = world.root().join("run\u{200b}here");
        std::fs::create_dir_all(&run_dir).expect("the run directory is made");
        // The run directory is a root of its own, like every working
        // directory the harness makes.
        std::fs::write(run_dir.join(".git"), "gitdir: elsewhere\n")
            .expect("the run directory's .git is written");
        std::fs::write(run_dir.join("omatik.toml"), "")
            .expect("the run directory's omatik.toml is written");
        let log = write_mcp_server(&run_dir, "where");
        let canonical = std::fs::canonicalize(&run_dir).expect("the run directory resolves");
        let binary_dir = std::fs::canonicalize(&world.work).expect("the sandbox resolves");
        let server = start_server();
        server.script(text_stream("All done."));
        let outcome = run_binary(
            &[
                "run",
                "--format",
                "json",
                "--model",
                "test-model",
                "--base-url",
                &server_url(&server),
                "--cwd",
                &canonical.display().to_string(),
                "Say hello.",
            ],
            &[],
            &world.work,
            &world.home,
            b"",
        );

        assert_eq!(outcome.code, 0, "the run completed: {:?}", outcome.stderr);
        let written = std::fs::read_to_string(&log).expect("the log is written");
        let first = written.lines().next().expect("the log's first line");
        assert_eq!(
            first,
            canonical.display().to_string(),
            "the server ran in the --cwd directory as the kernel spells it: {written:?}"
        );
        assert_ne!(
            first,
            binary_dir.display().to_string(),
            "the server did not run in the binary's own directory: {first:?}"
        );
    }

    /// Question 78, end to end: a first Ctrl-C while a server is
    /// still starting ends the run at once. The model holds its
    /// answer, so the run is between getting ready — which starts the
    /// server — and the first model question when the signal comes;
    /// the wait being ended is the server's. The child ends with 130
    /// within five seconds (the red is the 28.5 seconds a handshake
    /// that ignores the cancel waits), no event says the handshake
    /// timed out, the run's last status is `stopped`, and the server
    /// and its sleeper are gone.
    #[test]
    fn a_ctrl_c_while_a_server_is_starting_ends_the_run_at_once() {
        use std::io::Read as _;

        let world = sandbox();
        let model = start_server();
        // The model holds its answer long past the test's end.
        model.script(ScriptedResponse {
            before: std::time::Duration::from_secs(600),
            abort: false,
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: vec![Piece {
                delay: std::time::Duration::ZERO,
                bytes: b"data: {\"choices\":[{\"delta\":{\"content\":\"late\"}}]}\n\n".to_vec(),
            }],
        });
        std::fs::write(world.work.join("omatik.toml"), "")
            .expect("the sandbox's omatik.toml is written");
        let log = write_mcp_server(&world.work, "hang");
        let args = json_run(&model, "Say hello.");
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut child = spawn_binary(&refs, &[], &world.work, &world.home, b"");
        // The binary is guarded from the spawn: a red in the loop
        // below — the ids never coming, a line not parsing — must not
        // leave it running until the model's hold ends, 600 seconds.
        let _binary = KillOnDrop(vec![child.id() as i32]);

        // The script's own id and the sleeper's, as `hang` writes
        // them, first in the log. The guard below keeps the two, so a
        // red there leaves neither behind.
        let started_log = std::time::Instant::now();
        let pids = loop {
            if let Ok(written) = std::fs::read_to_string(&log) {
                let lines: Vec<&str> = written.lines().collect();
                if lines.len() >= 2 {
                    let script: i32 = lines[0].trim().parse().expect("the script's id");
                    let sleeper: i32 = lines[1].trim().parse().expect("the sleeper's id");
                    break (script, sleeper);
                }
            }
            assert!(
                started_log.elapsed() < std::time::Duration::from_secs(15),
                "the two process ids were never written"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let _cleanup = KillOnDrop(vec![pids.0, pids.1]);

        // The signal, one and a half seconds after the ids are in the
        // log.
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let signal = std::process::Command::new("/bin/kill")
            .args(["-s", "INT", &child.id().to_string()])
            .status()
            .expect("the signal is sent");
        assert!(signal.success(), "the signal was sent to the child");

        // The child ends within five seconds: the wait the cancel
        // ends is the server's start, not the handshake's whole limit.
        let started = std::time::Instant::now();
        let status = loop {
            match child.try_wait().expect("the child's status is known") {
                Some(status) => break status,
                None => {
                    assert!(
                        started.elapsed() < std::time::Duration::from_secs(5),
                        "the child did not end within the bound: {:?}",
                        started.elapsed()
                    );
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
        };
        assert_eq!(status.code(), Some(130), "the run was interrupted");

        // The child is done and both processes are gone before the
        // pipes are read to their end: a sleeper left behind would
        // hold the standard error it inherited and hang every read.
        let started = std::time::Instant::now();
        loop {
            if !a_process_is_alive(pids.0) && !a_process_is_alive(pids.1) {
                break;
            }
            assert!(
                started.elapsed() < std::time::Duration::from_secs(5),
                "the server and its sleeper did not end"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        let mut stdout = Vec::new();
        child
            .stdout
            .take()
            .expect("standard output is piped")
            .read_to_end(&mut stdout)
            .expect("the events are read");
        let stdout = String::from_utf8(stdout).expect("the events are text");
        assert!(
            !stdout.contains("handshake"),
            "no event says the handshake timed out: {stdout}"
        );
        assert_eq!(the_last_status(&stdout), "stopped");
    }

    /// Question on the filtered environment, end to end (SPEC-mcp.md,
    /// "A server's environment holds no secret"): the server in its
    /// `env` mode writes the names of its variables to the log before
    /// anything else, values stripped. The run hands the binary a
    /// made-up value for each key variable and lists one more made-up
    /// variable in `[secrets] env`, handing that one too. The log's
    /// names hold neither key, neither the listed secret — and both
    /// `OMATIK_HOME` and `PATH`, which nothing filters. The table is
    /// written before `write_mcp_server`, which appends to the file.
    #[test]
    fn a_server_gets_the_filtered_environments_names() {
        let world = sandbox();
        let listed = "LANE_SECRET_VARIABLE";
        std::fs::write(
            world.work.join("omatik.toml"),
            "[secrets]\nenv = [\"LANE_SECRET_VARIABLE\"]\n",
        )
        .expect("the sandbox's omatik.toml is written");
        let log = write_mcp_server(&world.work, "env");
        let model = start_server();
        model.script(text_stream("All done."));
        let args = json_run(&model, "Say hello.");
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let outcome = run_binary(
            &refs,
            &[
                (
                    "OMATIK_API_KEY".to_owned(),
                    "an-omatik-key-not-real".to_owned(),
                ),
                (
                    "OPENAI_API_KEY".to_owned(),
                    "an-openai-key-not-real".to_owned(),
                ),
                (listed.to_owned(), "a-secret-value-not-real".to_owned()),
            ],
            &world.work,
            &world.home,
            b"",
        );

        assert_eq!(outcome.code, 0, "the run completed: {:?}", outcome.stderr);
        // The binary's end closed the server's input: the script is
        // over, so the log is whole. It holds no process id — `env`
        // writes names, not pids — and starts nothing that could
        // outlive it, so no guard and no wait are needed here.
        let written = std::fs::read_to_string(&log).expect("the log is written");
        assert!(
            !written.contains("OMATIK_API_KEY"),
            "the key variable's name is filtered: {written:?}"
        );
        assert!(
            !written.contains("OPENAI_API_KEY"),
            "the second key's name is filtered: {written:?}"
        );
        assert!(
            !written.contains(listed),
            "the listed secret's name is filtered: {written:?}"
        );
        assert!(
            written.contains("OMATIK_HOME") && written.contains("PATH"),
            "the names nothing filters are there: {written:?}"
        );
        assert!(
            !written.contains('='),
            "the script strips every value: {written:?}"
        );
    }

    /// A `[[mcp.servers]]` table with neither `command` nor `url` is
    /// exit 2, and nothing starts: no server, as there is no command to
    /// start, and no model, as the run is refused when the agent is put
    /// together, before the first request. The reason is one line on
    /// standard error, with the mcp crate's own words for the server,
    /// and nothing is written to standard output. The address the model
    /// would be asked at is an address nothing answers at: the refusal
    /// holds before anything starts, and this way the test can never
    /// reach a model server, whoever listens on the default address.
    #[test]
    fn a_server_with_neither_command_nor_url_exits_two_before_anything_starts() {
        let world = sandbox();
        std::fs::write(
            world.work.join("omatik.toml"),
            "[[mcp.servers]]\nname = \"docs\"\n",
        )
        .expect("the sandbox's omatik.toml is written");
        let base_url = an_empty_address();
        let outcome = run_binary(
            &[
                "run",
                "--format",
                "json",
                "--model",
                "test-model",
                "--base-url",
                &base_url,
                "Read.",
            ],
            &[],
            &world.work,
            &world.home,
            b"",
        );
        assert_eq!(
            outcome.code, 2,
            "a server that can never start is a usage error"
        );
        assert!(
            outcome.stdout.is_empty(),
            "nothing is written to standard output: {:?}",
            String::from_utf8_lossy(&outcome.stdout)
        );
        let stderr = String::from_utf8(outcome.stderr).expect("the reason is text");
        assert_eq!(
            stderr,
            "omatik: server `docs`: a server needs a `command` or a `url`, and has neither\n",
            "one line, and the mcp crate's own words for the server"
        );
    }
}
