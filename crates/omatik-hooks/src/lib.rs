//! Runs the user's own scripts at fixed moments of a run; a script can
//! block an action. Added by a file: the binary does not change.
//!
//! This crate fills the core's `Hooks` slot
//! (`omatik_core::adapter::Hooks`), so a run asks it by handing one
//! [`Hooks`] in. Three things stay with the core: when hooks are asked,
//! what a block does, and that a hook is never asked about a call the
//! policy already denied. So a hook can stop something the policy
//! allowed, and can never allow what the policy denied.
//!
//! A hook runs as `/bin/sh -c <command>` in the run's working
//! directory, gets the filtered environment the host built and one
//! JSON object on its standard input, and says what it said with its
//! exit code: 0 goes on, 2 blocks, and any other end is an error the
//! action goes on from. Nothing is shown while a hook runs, and a
//! hook's output is untrusted input: kept as text, never parsed.
//!
//! The futures of this crate are polled inside a tokio 1.x runtime
//! with its time driver on (`enable_all`). Polled outside one, every
//! hook panics: there is no reactor running.
#![warn(missing_docs)]

mod config;
mod run;

#[cfg(test)]
mod testdir;

pub mod prelude {
    //! The items a user of `omatik-hooks` almost always names.
    //!
    //! What a hook said comes back as the core's `HookOutcome`; a
    //! program that embeds both crates names it from `omatik-core`.

    pub use crate::Hooks;
    pub use crate::config::{Hook, HookList, HooksError};
}

pub use crate::config::{Hook, HookList, HooksError};

use std::path::{Path, PathBuf};

use omatik_core::adapter::{BoxFut, CallRequest, HookOutcome, Moment};

/// The user's hooks: the `[[hooks]]` tables of `omatik.toml`, and what
/// a hook is given when one runs. A run asks it by handing one in as
/// its hooks (`omatik_core::adapter::Hooks`). With no table, nothing
/// runs.
pub struct Hooks {
    /// The hooks, in the order of the file.
    hooks: HookList,
    /// The environment a hook is given. What the host hands over is
    /// already filtered, and nothing is added here.
    environment: Vec<(String, String)>,
    /// The run's id, as its 32 hex characters.
    run: String,
    /// The run's working directory, as a path: the hook starts here as
    /// the directory is named, whatever its bytes are.
    cwd: PathBuf,
}

impl Hooks {
    /// Builds the hooks from the tables the file parsed, the filtered
    /// environment a hook is given, the run's id, and the run's
    /// working directory: the four things a hook is handed when it is
    /// asked. The directory is taken as a path, so a hook starts in it
    /// whatever its name's bytes are; only the `cwd` in the JSON is
    /// the lossy text of it.
    pub fn new(
        hooks: HookList,
        environment: Vec<(String, String)>,
        run: impl Into<String>,
        cwd: impl Into<PathBuf>,
    ) -> Self {
        Self {
            hooks,
            environment,
            run: run.into(),
            cwd: cwd.into(),
        }
    }
}

/// The one JSON object a hook of this moment is given on its standard
/// input: the moment, the run's id, the directory, and at the two tool
/// moments the tool and its arguments, as the call names them. The
/// directory is the lossy text of the path: a byte of the name that is
/// not UTF-8 comes out as one replacement character.
fn given_json(moment: Moment, run: &str, cwd: &Path, call: Option<&CallRequest>) -> String {
    use serde_json::Value;
    let mut object = serde_json::Map::new();
    object.insert(
        String::from("event"),
        Value::from(config::moment_word(moment)),
    );
    object.insert(String::from("run"), Value::from(run));
    object.insert(
        String::from("cwd"),
        Value::from(cwd.to_string_lossy().as_ref()),
    );
    if let Some(call) = call {
        object.insert(String::from("tool"), Value::from(call.tool.as_str()));
        object.insert(
            String::from("arguments"),
            Value::Object(call.arguments.clone()),
        );
    }
    Value::Object(object).to_string()
}

impl omatik_core::adapter::Hooks for Hooks {
    fn run(
        &self,
        moment: Moment,
        call: Option<&CallRequest>,
        cancel: omatik_core::adapter::Cancel,
    ) -> BoxFut<'static, Vec<HookOutcome>> {
        // The hooks of the moment, in the order of the file; a hook of
        // another moment is not run. With no hook of the moment there
        // is nothing to run, and none of the work below happens: no
        // JSON, no directory, no environment. What is handed on is
        // cloned, not shared in an Arc: it is built once per ask that
        // has a hook, and the lists are small.
        let hooks: Vec<Hook> = self
            .hooks
            .hooks()
            .iter()
            .filter(|hook| hook.event == moment)
            .cloned()
            .collect();
        if hooks.is_empty() {
            return Box::pin(std::future::ready(Vec::new()));
        }
        let input = given_json(moment, &self.run, &self.cwd, call);
        let cwd = self.cwd.clone();
        let environment = self.environment.clone();
        Box::pin(async move {
            let ran = run::run_moment(
                moment,
                &hooks,
                &cwd,
                &environment,
                input.as_bytes(),
                &cancel,
            )
            .await;
            // What came of each hook that ran, in the order they ran.
            hooks
                .iter()
                .zip(ran)
                .map(|(hook, outcome)| {
                    // Exit 2 can only block at before_tool: at a moment
                    // that cannot block, it is an error, and the hook's
                    // own text is the error.
                    let blocked = outcome.blocked && moment == Moment::BeforeTool;
                    let error = match outcome.reason {
                        Some(reason) => Some(reason),
                        None if outcome.blocked && !blocked => {
                            Some(String::from("the hook exited with status 2"))
                        }
                        None => None,
                    };
                    HookOutcome {
                        hook: hook.command.clone(),
                        blocked,
                        error,
                        duration_ms: outcome.duration_ms,
                    }
                })
                .collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use omatik_core::adapter::{CallRequest, Cancel, Hooks as CoreHooks, Moment};
    use serde_json::Value;

    use crate::Hooks;
    use crate::config::HookList;
    use crate::testdir::{TestDir, block_on};

    /// The run's id a test hands its hooks.
    const RUN: &str = "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b";

    /// A `read_file` call, as the model would ask for one.
    fn a_call() -> CallRequest {
        let mut arguments = serde_json::Map::new();
        arguments.insert(String::from("path"), Value::from("notes.txt"));
        CallRequest {
            call: String::from("call_1"),
            tool: String::from("read_file"),
            arguments,
        }
    }

    /// Asked at each of the four moments, it runs the hooks of that
    /// moment and no other, and it is used as `dyn Hooks`.
    #[test]
    fn asked_at_each_moment_it_runs_that_moments_hooks_and_no_others() {
        let dir = TestDir::new();
        let list = HookList::parse(
            "[[hooks]]\nevent = \"run_started\"\ncommand = \"echo started >> which.txt\"\n\n\
             [[hooks]]\nevent = \"before_tool\"\ncommand = \"echo before >> which.txt\"\n\n\
             [[hooks]]\nevent = \"after_tool\"\ncommand = \"echo after >> which.txt\"\n\n\
             [[hooks]]\nevent = \"run_finished\"\ncommand = \"echo finished >> which.txt\"\n",
        )
        .expect("the hooks parse");
        // The trait object the core takes: the adapter compiles as
        // `dyn Hooks`.
        let hooks: Box<dyn CoreHooks> = Box::new(Hooks::new(
            list,
            Vec::new(),
            RUN,
            dir.path().display().to_string(),
        ));

        for (moment, word) in [
            (Moment::RunStarted, "started"),
            (Moment::BeforeTool, "before"),
            (Moment::AfterTool, "after"),
            (Moment::RunFinished, "finished"),
        ] {
            let outcomes = block_on(hooks.run(moment, None, Cancel::new()));
            assert_eq!(
                outcomes.len(),
                1,
                "the one hook of {word} ran, and no other"
            );
            let outcome = outcomes.first().expect("the one outcome");
            assert!(
                outcome.hook.contains(word),
                "the hook of {word} is the one that ran: {}",
                outcome.hook
            );
        }
        // Every hook ran, once, in the order the moments were asked.
        let which =
            std::fs::read_to_string(dir.file("which.txt")).expect("the hooks wrote their words");
        assert_eq!(which, "started\nbefore\nafter\nfinished\n", "{which:?}");
    }

    /// At `before_tool`, exit 2 comes back as a block with the hook's
    /// reason, and the hooks after it are not run.
    #[test]
    fn a_block_at_before_tool_comes_back_with_its_reason_and_ends_the_matter() {
        let dir = TestDir::new();
        let list = HookList::parse(
            "[[hooks]]\nevent = \"before_tool\"\ncommand = \"echo no way >&2; exit 2\"\n\n\
             [[hooks]]\nevent = \"before_tool\"\ncommand = \"echo never >> which.txt\"\n",
        )
        .expect("the hooks parse");
        let hooks = Hooks::new(list, Vec::new(), RUN, dir.path().display().to_string());
        let outcomes = block_on(hooks.run(Moment::BeforeTool, Some(&a_call()), Cancel::new()));
        assert_eq!(outcomes.len(), 1, "the hooks after the block are not run");
        let first = outcomes.first().expect("the one outcome");
        assert!(first.blocked, "exit 2 is a block");
        assert_eq!(
            first.error.as_deref(),
            Some("no way"),
            "the hook's reason comes back with the block"
        );
    }

    /// An error - exit 1, a command that does not exist, a timeout -
    /// comes back as an error and never as a block.
    #[test]
    fn an_error_comes_back_as_an_error_and_never_as_a_block() {
        let dir = TestDir::new();
        let list = HookList::parse(
            "[[hooks]]\nevent = \"after_tool\"\ncommand = \"exit 1\"\n\n\
             [[hooks]]\nevent = \"after_tool\"\ncommand = \"omatik-no-such-command-4f6b\"\n\n\
             [[hooks]]\nevent = \"after_tool\"\ncommand = \"/bin/sleep 3000; echo never\"\ntimeout_s = 1\n",
        )
        .expect("the hooks parse");
        let hooks = Hooks::new(list, Vec::new(), RUN, dir.path().display().to_string());
        let outcomes = block_on(hooks.run(Moment::AfterTool, Some(&a_call()), Cancel::new()));
        assert_eq!(outcomes.len(), 3, "every hook ran, whatever it said");
        for outcome in &outcomes {
            assert!(!outcome.blocked, "an error is never a block: {outcome:?}");
            assert!(
                outcome.error.is_some(),
                "an error says what went wrong: {outcome:?}"
            );
        }
    }

    /// The JSON a hook is given, seen through the public adapter: the
    /// moment, the run's id and the directory at every moment, and at
    /// a tool moment the tool and its arguments; at another moment,
    /// neither of them.
    #[test]
    fn a_hook_is_given_the_moment_run_cwd_and_at_a_tool_moment_the_tools_call() {
        let dir = TestDir::new();
        let list = HookList::parse(
            "[[hooks]]\nevent = \"run_started\"\ncommand = \"cat > started.json\"\n\n\
             [[hooks]]\nevent = \"before_tool\"\ncommand = \"cat > before.json\"\n",
        )
        .expect("the hooks parse");
        let hooks = Hooks::new(list, Vec::new(), RUN, dir.path().display().to_string());

        block_on(hooks.run(Moment::RunStarted, None, Cancel::new()));
        let started: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.file("started.json")).expect("the hook copied its input"),
        )
        .expect("the copy is one JSON object");
        assert_eq!(started.get("event"), Some(&Value::from("run_started")));
        assert_eq!(started.get("run"), Some(&Value::from(RUN)));
        assert_eq!(
            started.get("cwd"),
            Some(&Value::from(dir.path().display().to_string()))
        );
        assert!(
            started.get("tool").is_none() && started.get("arguments").is_none(),
            "no tool moment, no tool in what the hook is given: {started}"
        );

        block_on(hooks.run(Moment::BeforeTool, Some(&a_call()), Cancel::new()));
        let before: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.file("before.json")).expect("the hook copied its input"),
        )
        .expect("the copy is one JSON object");
        assert_eq!(before.get("event"), Some(&Value::from("before_tool")));
        assert_eq!(before.get("run"), Some(&Value::from(RUN)));
        assert_eq!(before.get("tool"), Some(&Value::from("read_file")));
        assert_eq!(
            before
                .get("arguments")
                .and_then(|arguments| arguments.get("path")),
            Some(&Value::from("notes.txt"))
        );
    }

    /// A set flag ends the hook that is running - an error, never a
    /// block, and what it started is gone - and no hook after it at
    /// that moment runs.
    #[test]
    fn a_cancel_ends_the_hook_that_runs_and_the_moment() {
        let dir = TestDir::new();
        let list = HookList::parse(
            "[[hooks]]\nevent = \"before_tool\"\ncommand = \"/bin/sleep 3000 & echo $! > asleep.pid; wait\"\n\n\
             [[hooks]]\nevent = \"before_tool\"\ncommand = \"echo second >> which.txt\"\n",
        )
        .expect("the hooks parse");
        let hooks = Hooks::new(list, Vec::new(), RUN, dir.path().display().to_string());
        let cancel = Cancel::new();
        let setter = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            setter.cancel();
        });
        let outcomes = block_on(hooks.run(Moment::BeforeTool, Some(&a_call()), cancel));
        // The pid is read and its guard is made before the first
        // assert: whatever fails, the sleep ends with the test.
        let pid_line = std::fs::read_to_string(dir.file("asleep.pid")).expect("the pid is written");
        let pid: i32 = pid_line.trim().parse().expect("the sleep's process id");
        let _ends_the_sleep = crate::testdir::EndByPid(pid);
        // What the hook started is gone: the pid the hook wrote comes
        // off the list of the living within a few seconds.
        let mut gone = false;
        for _ in 0..50 {
            // SAFETY: asking the system whether process `pid` exists;
            // signal 0 changes nothing.
            if unsafe { libc::kill(pid, 0) } != 0 {
                gone = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(gone, "the sleep is gone");
        assert_eq!(
            outcomes.len(),
            1,
            "the hook after the cancelled one did not run"
        );
        let first = outcomes.first().expect("the one outcome");
        assert!(
            !first.blocked,
            "a hook a cancel ended is an error, never a block: {first:?}"
        );
        let error = first
            .error
            .as_deref()
            .expect("a hook a cancel ended is an error");
        assert!(error.contains("cancel"), "{error}");
        assert!(
            !dir.file("which.txt").exists(),
            "the second hook wrote nothing"
        );
    }

    /// Exit 2 at a moment that cannot block is an error: `blocked` is
    /// false, and the hook's own text is the error, so `hook.ran` says
    /// the truth.
    #[test]
    fn exit_two_at_a_moment_that_cannot_block_is_an_error() {
        let dir = TestDir::new();
        let list = HookList::parse(
            "[[hooks]]\nevent = \"run_started\"\ncommand = \"echo no way >&2; exit 2\"\n",
        )
        .expect("the hooks parse");
        let hooks = Hooks::new(list, Vec::new(), RUN, dir.path().display().to_string());
        let outcomes = block_on(hooks.run(Moment::RunStarted, None, Cancel::new()));
        assert_eq!(outcomes.len(), 1, "the one hook ran");
        let first = outcomes.first().expect("the one outcome");
        assert!(
            !first.blocked,
            "exit 2 at run_started is an error, never a block: {first:?}"
        );
        assert_eq!(
            first.error.as_deref(),
            Some("no way"),
            "the hook's own text is the error: {first:?}"
        );
    }

    /// The `cwd` in the JSON a hook is given is the lossy text of the
    /// run's working directory: a byte of the name that is not UTF-8
    /// comes out as one replacement character, and the command still
    /// starts in the directory itself, which the adapter carries as a
    /// path. No test can run a hook in such a directory where these
    /// tests run, on macOS, which refuses such a name; on Linux, where
    /// omatik is built too, it can. This test pins what the change
    /// keeps; there is no red line for it.
    #[test]
    fn the_cwd_in_the_json_is_the_lossy_text_of_the_directory() {
        use std::os::unix::ffi::OsStringExt;

        // A path made from raw bytes, with nothing on disk: the JSON
        // is built from the path alone.
        let not_utf8 = std::path::PathBuf::from(std::ffi::OsString::from_vec(vec![
            b'/', b't', b'm', b'p', 0xFF,
        ]));
        let json = super::given_json(Moment::RunStarted, RUN, &not_utf8, None);
        let given: Value = serde_json::from_str(&json).expect("the JSON is one object");
        let cwd = given
            .get("cwd")
            .and_then(Value::as_str)
            .expect("the directory is in the JSON");
        assert!(
            cwd.contains('\u{FFFD}'),
            "the byte that is not UTF-8 is one replacement character: {cwd:?}"
        );
    }
}
