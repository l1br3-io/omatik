//! The end-to-end tests of the `omatik` binary: the real binary, the
//! fake model server, and a fresh world of each test's own.
//!
//! The helpers sit in `tests/harness/mod.rs`, where a second test file
//! (`tests/serve.rs`, with `serve`) finds them too.

mod harness;

use harness::{RunOutcome, run_binary, sandbox};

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
