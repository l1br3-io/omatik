//! The end-to-end tests of the `omatik` binary: the real binary, the
//! fake model server, and a fresh world of each test's own.
//!
//! The helpers sit in `tests/harness/mod.rs`, where a second test file
//! (`tests/serve.rs`, with `serve`) finds them too.

mod harness;

use harness::{FakeModelServer, RunOutcome, run_binary, sandbox, start_server, text_stream};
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
    let stdout = String::from_utf8(outcome.stdout).expect("the events are text");

    // The session file of that run: the same bytes.
    let first = stdout.lines().next().expect("the run starts");
    let run_id = serde_json::from_str::<serde_json::Value>(first)
        .expect("the first line is one JSON object")
        .get("run")
        .and_then(serde_json::Value::as_str)
        .expect("the first line names the run")
        .to_owned();
    let session = std::fs::read_to_string(world.home.join("sessions").join(format!("{run_id}.jsonl")))
        .expect("the session file is there");
    assert_eq!(stdout, session, "the events and the session are the same bytes");

    // The golden file, once the varying values are placeholders.
    let actual = placeholders(&stdout, &run_id, &world.work);
    let golden = include_str!("golden/plain.jsonl");
    assert_eq!(actual, golden, "the run is the golden run");
}
