//! Putting an agent together: the one place that hands the pieces to
//! the core. `run`, chat and serve all call [`assemble`].
//!
//! The provider talks with the three settings; the four built-in tools
//! work in the run's working directory; the policy carries the rules of
//! `omatik.toml`, or nothing, when there is no file and the core's
//! built-in default applies; the user's hooks carry the `[[hooks]]`
//! tables of the same file, with the same filtered environment the
//! tools' commands get; nobody answers an ask, so an ask is a deny;
//! the store keeps every event at the home directory; one sink
//! carries the events to the output of the mode; the secrets are the
//! key and the listed variables that are set; the instructions are
//! `omatik-instructions`'s piece, over the run's working directory; and
//! the turn limit is the settings' number.
//!
//! `mcp` adds its piece here: the `[[mcp.servers]]` tables of the
//! same file are read by the mcp crate, its piece is built with the
//! same filtered environment the tools' commands get and the run's
//! working directory, and one `Tools` piece carries the built-in
//! tools and the servers' together.

use omatik_core::adapter::{Cancel, EventSink, Policy};
use omatik_core::run::{Adapters, RunId};
use omatik_core::secrets::Secrets;
use omatik_provider_openai::ProviderError;
use omatik_provider_openai::client::OpenAiProvider;
use omatik_provider_openai::settings::SettingSources;
use omatik_store::{SessionStore, StoreError};
use omatik_tools::Builtin;
use omatik_tools::prelude::command_environment;

use crate::settings::{FileText, KEY_VARIABLES, Settings};

/// What went wrong while putting an agent together. The messages of the
/// pieces carry their own words.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AssembleError {
    /// The three settings of the provider are not usable.
    #[error(transparent)]
    Provider(#[from] ProviderError),
    /// The rules of `omatik.toml` could not be read.
    #[error(transparent)]
    Policy(#[from] omatik_policy::file::PolicyError),
    /// A hook of `omatik.toml` breaks one of its checks.
    #[error(transparent)]
    Hooks(#[from] omatik_hooks::HooksError),
    /// A server of `omatik.toml` breaks one of its checks. Only in a
    /// build with the `mcp` feature.
    #[cfg(feature = "mcp")]
    #[error(transparent)]
    Mcp(#[from] omatik_mcp::ServerError),
    /// The store could not open at the home directory.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// A ready agent: the adapters the core takes, and the fixed parts of a
/// run the command fills in.
pub struct Agent {
    /// The adapters.
    pub adapters: Adapters,
    /// The model the run talks to, as the events name it.
    pub model: String,
    /// How many turns a run may take before it stops at the limit.
    pub turn_limit: u32,
    /// The secret values to mask everywhere the run writes.
    pub secrets: Secrets,
}

/// The tools of a run: the built-in tools and, in a build with the
/// `mcp` feature, the tools of the servers the run started. One piece,
/// because the core's `Tools` slot takes one.
struct CombinedTools {
    /// The four built-in tools, in the run's working directory.
    built_in: Builtin,
    /// The servers' piece. It exists whenever this build has `mcp` at
    /// all, and `assemble` always fills it: with an empty table when
    /// `omatik.toml` names no server, so there is no `None` case to
    /// reach.
    #[cfg(feature = "mcp")]
    mcp: omatik_mcp::Mcp,
}

impl omatik_core::adapter::Tools for CombinedTools {
    /// Getting ready asks both lists and joins them: the tools, and
    /// one problem per server that would not start. The built-in tools
    /// are always ready, so their list is asked first only for the
    /// order of the problems.
    fn ready(&self) -> omatik_core::adapter::BoxFut<'static, omatik_core::adapter::ToolsReady> {
        // In a build with `mcp` this block is the body's last
        // expression and the run below is compiled out; in the light
        // build the block is compiled out and the run is all there is.
        #[cfg(feature = "mcp")]
        {
            let built_in = self.built_in.ready();
            let mcp = self.mcp.ready();
            Box::pin(async move {
                let mut built = built_in.await;
                let mcp_ready = mcp.await;
                built.tools.extend(mcp_ready.tools);
                built.problems.extend(mcp_ready.problems);
                built
            })
        }
        #[cfg(not(feature = "mcp"))]
        self.built_in.ready()
    }

    /// Whether the tool is read-only. A name that starts with
    /// `mcp__` belongs to the servers' list, and it is asked first;
    /// no built-in tool's name can start with it, so the order cannot
    /// change an answer.
    fn read_only(&self, name: &str) -> bool {
        #[cfg(feature = "mcp")]
        if name.starts_with("mcp__") {
            return self.mcp.read_only(name);
        }
        self.built_in.read_only(name)
    }

    /// Runs one call. A name that starts with `mcp__` goes to the
    /// servers' list - asked first, for the same reason as above; when
    /// no server offers the tool, that list's own error says so. Every
    /// other name goes to the built-in tools.
    fn run(
        &self,
        request: &omatik_core::adapter::CallRequest,
        cancel: omatik_core::adapter::Cancel,
    ) -> omatik_core::adapter::BoxFut<'static, omatik_core::adapter::ToolOutcome> {
        #[cfg(feature = "mcp")]
        if request.tool.starts_with("mcp__") {
            return self.mcp.run(request, cancel);
        }
        self.built_in.run(request, cancel)
    }
}

/// Puts an agent together from the resolved settings, the policy file
/// the settings read (when there is one), the sink the run's events go
/// to, the environment `main` read at the edge, the run's id, which
/// the hooks' JSON carries, the extra values to mask everywhere
/// the run writes, and the run's cancel flag, which the servers' piece
/// holds so a cancel reaches it before the servers start (question 78
/// of the mcp spec). The sink is the caller's to give: `run` hands the
/// one text or JSON mode hands today on the standard streams, and the
/// chat session hands its own on its lines. The extra values are what
/// the caller holds that no setting named — `serve` hands its own
/// token, `run` and the chat hand none. One flag for one run, from
/// before the servers start to the end. Nothing is started before the
/// provider's own settings are known to be usable.
///
/// # Errors
/// `AssembleError::Provider` when the provider's settings are not
/// usable, `AssembleError::Policy` when the rules of `omatik.toml`
/// could not be read, `AssembleError::Hooks` when a hook of
/// `omatik.toml` breaks one of its checks, and `AssembleError::Store`
/// when the store could not open at the home directory.
pub fn assemble(
    settings: &Settings,
    policy_file: Option<&FileText>,
    sink: Box<dyn EventSink>,
    environment: Vec<(String, String)>,
    run: &RunId,
    extra_secrets: &[String],
    // The light build holds no servers, so the flag has no reader
    // there; the attribute keeps the parameter name in both shapes.
    #[cfg_attr(not(feature = "mcp"), allow(unused_variables))] cancel: Cancel,
) -> Result<Agent, AssembleError> {
    // The provider's own settings, resolved once more for their checks:
    // the winners of the order are handed over as the flag level, so no
    // place is read twice. No model is an error at the settings, before
    // anything is started; a base url that is not usable is an error
    // here.
    let lookup = |name: &str| {
        environment
            .iter()
            .find(|(variable, _)| variable == name)
            .map(|(_, value)| value.clone())
    };
    let provider_settings = omatik_provider_openai::settings::Settings::resolve(
        &SettingSources {
            flag: Some(settings.base_url.clone()),
            file: None,
        },
        &SettingSources {
            flag: Some(settings.model.clone()),
            file: None,
        },
        lookup,
    )?;

    // The policy: the rules of the file, or none, when there is no file
    // and the core's built-in default applies. The names of the secret
    // variables come out of the same policy.
    let secret_variables: Vec<String> = policy_file
        .map(|file| {
            omatik_policy::file::Policy::parse(&file.text).map(|policy| policy.secrets().to_vec())
        })
        .transpose()?
        .unwrap_or_default();
    let policy = policy_file
        .map(|file| {
            omatik_policy::file::Policy::parse(&file.text).map(|policy| {
                Box::new(
                    policy.with_working_directory(settings.working_directory.to_string_lossy()),
                ) as Box<dyn Policy>
            })
        })
        .transpose()?;

    // The user's hooks, out of the same text the policy's rules came
    // from. With no `[[hooks]]` table there are none, and a mistake in
    // one is an error here, before anything is opened or started.
    let hook_list = match policy_file {
        Some(file) => omatik_hooks::HookList::parse(&file.text)?,
        None => omatik_hooks::HookList::default(),
    };

    // The servers' tools, out of the same text. With no
    // `[[mcp.servers]]` table there are none; a mistake in one is an
    // error here, before anything is opened or started. Nothing is
    // started at the assembly: the servers start when the run asks the
    // piece to get ready.
    #[cfg(feature = "mcp")]
    let server_list = match policy_file {
        Some(file) => omatik_mcp::ServerList::parse(&file.text)?,
        None => omatik_mcp::ServerList::default(),
    };

    // The store at the home directory.
    let store = SessionStore::open(&settings.home)?;

    // One sink for the events, the caller's. The cost on a text
    // sink's last line is shown when both prices are set, and the
    // caller that builds a text sink finds the prices in the policy
    // file it already read (`settings::prices`).
    let sinks: Vec<Box<dyn EventSink>> = vec![sink];

    // The four built-in tools, working in the run's working directory. A
    // command gets the environment of the run, minus both key
    // variables, whichever the order picked, and every variable named
    // in `[secrets] env`.
    let key_variable = settings.api_key_variable.unwrap_or("");
    let mut stripped = secret_variables.clone();
    for name in KEY_VARIABLES {
        if name != key_variable {
            stripped.push(name.to_owned());
        }
    }
    let filtered_environment = command_environment(environment.clone(), key_variable, &stripped);
    let built_in =
        Builtin::new(&settings.working_directory).with_environment(filtered_environment.clone());

    // The servers' piece, with the same filtered environment the
    // built-in tools get and the run's working directory (question 70
    // of the mcp spec). The bounds are the spec's: 30 seconds for a
    // server's handshake and for its listing, 120 seconds for one
    // call, as a `shell` call has. The run's cancel flag goes with
    // them: a cancel while a server is still starting ends the wait at
    // once (question 78).
    #[cfg(feature = "mcp")]
    let mcp = omatik_mcp::Mcp::new(
        server_list,
        filtered_environment.clone(),
        std::time::Duration::from_secs(30),
        std::time::Duration::from_secs(120),
        settings.working_directory.clone(),
        cancel.clone(),
    );

    // One `Tools` for both lists: the built-in tools and the servers'.
    let tools = CombinedTools {
        built_in,
        #[cfg(feature = "mcp")]
        mcp,
    };

    // The hooks adapter, with the same filtered environment the `shell`
    // tool gets, the run's id for its JSON, and the run's working
    // directory, as a path: a hook starts in the directory whatever its
    // name's bytes are, and only the JSON's `cwd` is the lossy text.
    let hooks = omatik_hooks::Hooks::new(
        hook_list,
        filtered_environment,
        run.as_str(),
        settings.working_directory.clone(),
    );

    // The secrets: each key variable that is set, whichever the order
    // picked, the values of the listed variables that are set, and
    // the caller's own — `serve` hands its token here, so it is
    // masked in everything a run writes though no setting named it.
    // `Secrets` leaves out a value under 8 characters.
    let mut values = Vec::new();
    for name in KEY_VARIABLES {
        if let Some(value) = lookup(name).filter(|value| !value.is_empty()) {
            values.push(value);
        }
    }
    for name in &secret_variables {
        if let Some(value) = lookup(name) {
            values.push(value);
        }
    }
    values.extend(
        extra_secrets
            .iter()
            .filter(|value| !value.is_empty())
            .cloned(),
    );
    let secrets = Secrets::new(values);

    Ok(Agent {
        adapters: Adapters {
            provider: Box::new(OpenAiProvider::new(provider_settings)),
            tools: Box::new(tools),
            store: Box::new(store),
            sinks,
            policy,
            ask: None,
            hooks: Some(Box::new(hooks)),
            // The instructions piece over the run's working directory:
            // the base text, the `AGENTS.md` files and the skills the
            // walk finds from the repository root down to it.
            instructions: Some(Box::new(omatik_instructions::ProjectInstructions::new(
                settings.working_directory.clone(),
            ))),
            context: None,
        },
        model: settings.model.clone(),
        turn_limit: settings.max_turns,
        secrets,
    })
}

#[cfg(test)]
mod tests {
    use super::{AssembleError, assemble};
    use crate::output::JsonSink;
    use crate::settings::{FileSettings, FileText, Flags, Settings, SettingsError, resolve};
    use omatik_core::adapter::{CallRequest, Decision};
    use omatik_core::event::AllowedBy;
    use omatik_core::run::RunId;
    use std::future::Future;
    use std::path::{Path, PathBuf};

    /// The run's id the tests hand the agent: the hooks' JSON carries
    /// it.
    fn a_run_id() -> RunId {
        RunId::from_text("3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b").expect("the test's run id is a run id")
    }

    /// Runs one future of a test that brings no runtime of its own.
    fn wait<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the test runtime builds")
            .block_on(future)
    }

    /// A fresh directory beside the test binary, removed when the value
    /// drops: the copy of the helper of
    /// `crates/omatik-tools/src/testdir.rs` that a unit test of this
    /// module uses for a home directory of its own. That a unit test of
    /// the assembled agent needs a fourth copy of it is a finding for
    /// the end of the run.
    struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        /// Makes the directory.
        ///
        /// # Panics
        ///
        /// When the test binary's path is not known, or no name is free.
        fn new() -> Self {
            let exe = std::env::current_exe().expect("the test binary's path is known");
            let beside = exe
                .parent()
                .expect("the test binary's directory is known")
                .to_path_buf();
            for ordinal in 0..1_000u64 {
                let path = beside.join(format!(
                    "omatik-cli-assemble-{}-{ordinal}",
                    std::process::id()
                ));
                match std::fs::create_dir(&path) {
                    Ok(()) => return Self { path },
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!(
                        "a fresh temporary directory is created at {}: {error}",
                        path.display()
                    ),
                }
            }
            panic!(
                "1,000 names for a fresh temporary directory in {} were taken already",
                beside.display()
            );
        }

        /// The directory itself.
        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    /// Settings that resolve, in a home directory of the test's own,
    /// with the key and the model a test wants.
    fn settings_at(home: &Path, environment: &[(String, String)]) -> Settings {
        let lookup = |name: &str| {
            environment
                .iter()
                .find(|(variable, _)| variable == name)
                .map(|(_, value)| value.clone())
        };
        resolve(
            &Flags {
                model: Some("test-model".to_owned()),
                ..Default::default()
            },
            &FileSettings::default(),
            Path::new("/home/me/project"),
            |name| {
                lookup(name).or_else(|| match name {
                    "OMATIK_HOME" => Some(home.display().to_string()),
                    _ => None,
                })
            },
        )
        .expect("the settings resolve")
    }

    /// A policy file's text with the rules and secrets a test asks for.
    fn file_text(text: &str) -> FileText {
        FileText {
            text: text.to_owned(),
            settings: FileSettings::default(),
            warnings: Vec::new(),
        }
    }

    /// A shell call the rules of the tests name.
    fn a_shell_call(command: &str) -> CallRequest {
        let mut arguments = serde_json::Map::new();
        arguments.insert(
            "command".to_owned(),
            serde_json::Value::String(command.to_owned()),
        );
        CallRequest {
            call: "call_1".to_owned(),
            tool: "shell".to_owned(),
            arguments,
        }
    }

    /// The one piece that holds both lists, in a build with `mcp`,
    /// built by hand: the built-in tools of a directory of the test's
    /// own, and the servers' piece over an empty table.
    #[cfg(feature = "mcp")]
    fn a_combined(dir: &TestDir) -> super::CombinedTools {
        super::CombinedTools {
            built_in: omatik_tools::Builtin::new(dir.path()),
            mcp: omatik_mcp::Mcp::new(
                omatik_mcp::ServerList::parse("").expect("an empty table parses"),
                Vec::new(),
                std::time::Duration::from_secs(10),
                std::time::Duration::from_secs(10),
                dir.path(),
                omatik_core::adapter::Cancel::new(),
            ),
        }
    }

    /// A call the tests hand a piece.
    #[cfg(feature = "mcp")]
    fn a_call(tool: &str, arguments: serde_json::Value) -> CallRequest {
        CallRequest {
            call: "call_1".to_owned(),
            tool: tool.to_owned(),
            arguments: arguments.as_object().cloned().unwrap_or_default(),
        }
    }

    /// The piece's four lists, each behind its own gate of the code.
    #[cfg(feature = "mcp")]
    mod combined {
        use super::{TestDir, a_call, a_combined, wait};
        use omatik_core::adapter::{Cancel, Tools as _};

        /// Getting ready with no server lists the four built-in tools
        /// and brings no problem.
        #[test]
        fn getting_ready_with_no_server_lists_the_built_in_tools_alone() {
            let dir = TestDir::new();
            let piece = a_combined(&dir);
            let ready = wait(piece.ready());
            assert!(
                ready.problems.is_empty(),
                "no problems: {:?}",
                ready.problems
            );
            let names: Vec<&str> = ready.tools.iter().map(|spec| spec.name.as_str()).collect();
            assert_eq!(
                names,
                ["read_file", "write_file", "edit_file", "shell"],
                "the four built-in tools, and nothing of a server"
            );
        }

        /// `read_only` asks the list that names the tool: the built-in
        /// names answer as the built-in list says, and a name that
        /// starts with `mcp__` is not read-only when no server offers
        /// it.
        #[test]
        fn read_only_asks_the_list_that_names_the_tool() {
            let dir = TestDir::new();
            let piece = a_combined(&dir);
            assert!(piece.read_only("read_file"), "the built-in mark");
            assert!(!piece.read_only("write_file"), "the built-in mark");
            assert!(
                !piece.read_only("mcp__docs__search"),
                "no server offers it, so it is not read-only"
            );
        }

        /// A call of a server's tool with no server ends with the
        /// servers' piece's own words, and no output.
        #[test]
        fn a_call_of_a_servers_tool_with_no_server_is_the_servers_error() {
            let dir = TestDir::new();
            let piece = a_combined(&dir);
            let outcome = wait(piece.run(
                &a_call("mcp__docs__search", serde_json::json!({"query":"x"})),
                Cancel::new(),
            ));
            assert_eq!(
                outcome.error.as_deref(),
                Some("no server offers the tool `mcp__docs__search`"),
                "the servers' piece's own words: {outcome:?}"
            );
            assert_eq!(outcome.output, "", "no output beside the error");
        }

        /// A call of a built-in tool goes to the built-in list: a file
        /// of the test's own comes back numbered.
        #[test]
        fn a_call_of_a_built_in_tool_goes_to_the_built_in_list() {
            let dir = TestDir::new();
            std::fs::write(dir.path().join("notes.txt"), "alpha\nbeta\n")
                .expect("the test's file is written");
            let piece = a_combined(&dir);
            let outcome = wait(piece.run(
                &a_call("read_file", serde_json::json!({"path":"notes.txt"})),
                Cancel::new(),
            ));
            assert_eq!(outcome.error, None, "the call ran: {outcome:?}");
            assert_eq!(outcome.output, "1: alpha\n2: beta\n");
        }
    }

    /// No model anywhere is an error at the settings: resolve refuses,
    /// so assemble is never reached and nothing is started. The check
    /// is the refusal itself; that nothing starts follows from where
    /// it sits.
    #[test]
    fn no_model_anywhere_is_an_error_at_the_settings() {
        let error = resolve(
            &Flags::default(),
            &FileSettings::default(),
            Path::new("/home/me/project"),
            |name| match name {
                "OMATIK_HOME" => Some("/home/me/omatik-home".to_owned()),
                _ => None,
            },
        )
        .expect_err("no model anywhere is an error");
        assert!(matches!(error, SettingsError::NoModel));
    }

    /// With both key variables in the environment, a command the tools
    /// run sees neither name, the mask can be asked about the two
    /// values, and nothing else is taken out.
    #[test]
    fn a_command_sees_neither_key_variable_when_both_are_set() {
        let environment = vec![
            ("PATH".to_owned(), "/bin:/usr/bin".to_owned()),
            (
                "OMATIK_API_KEY".to_owned(),
                "the-omatik-key-value".to_owned(),
            ),
            (
                "OPENAI_API_KEY".to_owned(),
                "the-openai-key-value".to_owned(),
            ),
            ("KEEP_ME".to_owned(), "visible".to_owned()),
        ];
        let home = TestDir::new();
        // The command the tools run starts in the settings' working
        // directory, so the test gives the one directory that is there.
        let mut settings = settings_at(home.path(), &environment);
        settings.working_directory = home.path().to_path_buf();
        let agent = assemble(
            &settings,
            None,
            Box::new(JsonSink::new(Vec::new())),
            environment,
            &a_run_id(),
            &[],
            omatik_core::adapter::Cancel::new(),
        )
        .expect("the agent is built");
        let tools = &agent.adapters.tools;
        let cancel = omatik_core::adapter::Cancel::new();

        // Each name gets a command of its own: this machine's printenv
        // prints nothing at all when the first name it is given is
        // missing, so one command with two names could never show the
        // second key's value here.
        for (name, value) in [
            ("OMATIK_API_KEY", "the-omatik-key-value"),
            ("OPENAI_API_KEY", "the-openai-key-value"),
        ] {
            let outcome =
                wait(tools.run(&a_shell_call(&format!("printenv {name}")), cancel.clone()));
            assert!(
                outcome.output.contains("exit status: 1"),
                "printenv found nothing for {name}: {output:?} {error:?}",
                output = outcome.output,
                error = outcome.error
            );
            assert!(
                !outcome.output.contains(value),
                "no {name} value in what the command wrote: {out:?}",
                out = outcome.output
            );
        }

        // The mask can be asked about the two values.
        assert_eq!(agent.secrets.mask("the-omatik-key-value"), "***");
        assert_eq!(agent.secrets.mask("the-openai-key-value"), "***");

        // Nothing else is taken out.
        let outcome = wait(tools.run(&a_shell_call("printenv KEEP_ME"), cancel));
        assert!(
            outcome.output.contains("visible"),
            "an unlisted variable is still there: {out:?}",
            out = outcome.output
        );
    }

    /// The secrets list holds the key and the listed variables that are
    /// set, and leaves out one under 8 characters and one that is not
    /// set.
    #[test]
    fn the_secrets_list_holds_the_key_and_the_listed_variables_that_are_set() {
        let environment = vec![
            ("OMATIK_API_KEY".to_owned(), "a-long-key-value".to_owned()),
            ("LONG_VAR".to_owned(), "a-long-secret-value".to_owned()),
            ("SHORT_VAR".to_owned(), "short".to_owned()),
        ];
        let home = TestDir::new();
        let settings = settings_at(home.path(), &environment);
        let file = file_text("[secrets]\nenv = [\"LONG_VAR\", \"SHORT_VAR\", \"UNSET_VAR\"]\n");
        let agent = assemble(
            &settings,
            Some(&file),
            Box::new(JsonSink::new(Vec::new())),
            environment,
            &a_run_id(),
            &[],
            omatik_core::adapter::Cancel::new(),
        )
        .expect("the agent is built");
        assert_eq!(agent.secrets.mask("a-long-key-value"), "***", "the key");
        assert_eq!(
            agent.secrets.mask("a-long-secret-value"),
            "***",
            "a listed variable that is set"
        );
        assert_eq!(
            agent.secrets.mask("short"),
            "short",
            "a value under 8 characters is left out"
        );
    }

    /// With no `omatik.toml` the agent gets no policy adapter, and the
    /// core's built-in default applies: a read-only tool is allowed and
    /// every other tool asks.
    #[test]
    fn with_no_omatik_toml_the_agent_gets_the_default_policy() {
        let home = TestDir::new();
        let settings = settings_at(home.path(), &[]);
        let agent = assemble(
            &settings,
            None,
            Box::new(JsonSink::new(Vec::new())),
            Vec::new(),
            &a_run_id(),
            &[],
            omatik_core::adapter::Cancel::new(),
        )
        .expect("the agent is built");
        assert!(agent.adapters.policy.is_none(), "no policy adapter");
    }

    /// With a file, the agent gets the file's rules: a call the rules
    /// name is allowed by the rule, and a call no rule names falls to
    /// the default.
    #[test]
    fn with_a_file_the_agent_gets_the_files_rules() {
        let home = TestDir::new();
        let settings = settings_at(home.path(), &[]);
        let file = file_text(
            "[[rules]]\ntool = \"shell\"\ncommand = \"cargo test*\"\ndecision = \"allow\"\n",
        );
        let agent = assemble(
            &settings,
            Some(&file),
            Box::new(JsonSink::new(Vec::new())),
            Vec::new(),
            &a_run_id(),
            &[],
            omatik_core::adapter::Cancel::new(),
        )
        .expect("the agent is built");
        let policy = agent
            .adapters
            .policy
            .as_ref()
            .expect("the file's policy is there");

        let allowed =
            wait(policy.decide(&a_shell_call("cargo test --lib"), false)).expect("a rule matched");
        assert!(
            matches!(
                allowed,
                Decision::Allow {
                    allowed_by: AllowedBy::Rule
                }
            ),
            "the rule allowed the call: {allowed:?}"
        );
        let unmatched = wait(policy.decide(&a_shell_call("rm -rf build"), false));
        assert_eq!(unmatched, None, "no rule matched, and the default applies");
    }

    /// A base url that the provider refuses is an error, with nothing
    /// started: the provider's settings are resolved before anything
    /// else opens.
    #[test]
    fn an_unusable_base_url_is_an_error_before_anything_starts() {
        let home = TestDir::new();
        let mut settings = settings_at(home.path(), &[]);
        settings.base_url = "not a url".to_owned();
        let error = match assemble(
            &settings,
            None,
            Box::new(JsonSink::new(Vec::new())),
            Vec::new(),
            &a_run_id(),
            &[],
            omatik_core::adapter::Cancel::new(),
        ) {
            Err(error) => error,
            Ok(_) => panic!("the provider refuses the base url"),
        };
        assert!(matches!(error, AssembleError::Provider(_)));
    }

    /// A mistake in a `[[hooks]]` table is an error before anything
    /// runs, and names the hook.
    #[test]
    fn a_mistake_in_the_hooks_table_is_an_error_before_anything_runs() {
        let home = TestDir::new();
        let environment = Vec::new();
        let settings = settings_at(home.path(), &environment);
        let file = file_text("[[hooks]]\nevent = \"whenever\"\ncommand = \"echo x\"\n");
        let error = match assemble(
            &settings,
            Some(&file),
            Box::new(JsonSink::new(Vec::new())),
            environment,
            &a_run_id(),
            &[],
            omatik_core::adapter::Cancel::new(),
        ) {
            Err(error) => error,
            Ok(_) => panic!("a mistake in a hook is an error"),
        };
        assert!(matches!(error, AssembleError::Hooks(_)), "{error}");
        assert!(error.to_string().contains("hook 1"), "{error}");
    }

    /// The masking of a value no setting holds: the serve token goes
    /// in the last argument, and what a run writes has it masked,
    /// while a word of the same length that was not handed in is left
    /// as it is (fix round three). The end-to-end test of `serve`
    /// cannot see this on its own: with the variable taken out of the
    /// environment of a run, no run can reach the token to print it.
    #[test]
    fn a_value_handed_in_as_an_extra_secret_is_masked_in_what_a_run_writes() {
        let environment = vec![
            ("PATH".to_owned(), "/bin:/usr/bin".to_owned()),
            ("OMATIK_MODEL".to_owned(), "test-model".to_owned()),
        ];
        let home = TestDir::new();
        let mut settings = settings_at(home.path(), &environment);
        settings.working_directory = home.path().to_path_buf();
        let serve_token = "a-serve-token-value-0123456789".to_owned();
        let agent = assemble(
            &settings,
            None,
            Box::new(JsonSink::new(Vec::new())),
            environment,
            &a_run_id(),
            std::slice::from_ref(&serve_token),
            omatik_core::adapter::Cancel::new(),
        )
        .expect("the agent is built");
        assert_eq!(
            agent.secrets.mask(&serve_token),
            "***",
            "the value handed in is masked"
        );
        let stranger = "x".repeat(serve_token.len());
        assert_eq!(
            agent.secrets.mask(&stranger),
            stranger,
            "a word of the same length that was not handed in is left as it is"
        );
    }
}
