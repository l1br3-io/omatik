//! Putting an agent together: the one place that hands the pieces to
//! the core. `run`, chat and serve all call [`assemble`].
//!
//! The provider talks with the three settings; the four built-in tools
//! work in the run's working directory; the policy carries the rules of
//! `omatik.toml`, or nothing, when there is no file and the core's
//! built-in default applies; nobody answers an ask, so an ask is a
//! deny; the store keeps every event at the home directory; one sink
//! carries the events to the output of the mode; the secrets are the
//! key and the listed variables that are set; and the turn limit is
//! the settings' number.
//!
//! Until the `instructions` module exists, the base text is handed in
//! by itself, over a constant. `instructions` takes this piece's place.
//! `hooks` and `mcp` are not here yet: each adds its piece inside this
//! function later, and touches nothing else in this crate for it.

use omatik_core::adapter::{EventSink, Instructions, Policy};
use omatik_core::run::Adapters;
use omatik_core::secrets::Secrets;
use omatik_provider_openai::ProviderError;
use omatik_provider_openai::client::OpenAiProvider;
use omatik_provider_openai::settings::SettingSources;
use omatik_store::{SessionStore, StoreError};
use omatik_tools::Builtin;
use omatik_tools::prelude::command_environment;

use crate::output::Mode;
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

/// The base text the model is told in front of the prompt, until the
/// `instructions` module takes this piece's place. The draft wording of
/// that spec.
const BASE_TEXT: &str = "You are omatik, an agent that works in a shell. You have four tools: \
read_file, write_file, edit_file and shell. Read a file before you change it. \
Do what was asked, then stop. Project instructions may follow; follow them.";

/// The instructions piece over the base text.
struct BaseText;

impl Instructions for BaseText {
    fn system_text(&self) -> omatik_core::prelude::BoxFut<'static, Option<String>> {
        Box::pin(std::future::ready(Some(BASE_TEXT.to_owned())))
    }
}

/// Puts an agent together from the resolved settings, the policy file
/// the settings read (when there is one), the output mode, whether
/// standard error is a terminal, and the environment `main` read at
/// the edge. Nothing is started before the provider's own settings
/// are known to be usable.
///
/// # Errors
/// `AssembleError::Provider` when the provider's settings are not
/// usable, `AssembleError::Policy` when the rules of `omatik.toml`
/// could not be read, and `AssembleError::Store` when the store could
/// not open at the home directory.
pub fn assemble(
    settings: &Settings,
    policy_file: Option<&FileText>,
    mode: Mode,
    err_is_terminal: bool,
    environment: Vec<(String, String)>,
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

    // The store at the home directory.
    let store = SessionStore::open(&settings.home)?;

    // One sink for the events, on the output of the mode. The cost is
    // shown in text mode when both prices are set.
    let prices = policy_file.and_then(|file| {
        let settings = &file.settings;
        match (settings.input_price, settings.output_price) {
            (Some(input), Some(output)) => Some((input, output)),
            _ => None,
        }
    });
    let sinks: Vec<Box<dyn EventSink>> = vec![match mode {
        Mode::Text { out_is_terminal } => Box::new(crate::output::TextSink::new(
            std::io::stdout(),
            std::io::stderr(),
            out_is_terminal,
            err_is_terminal,
            prices,
        )),
        Mode::Json => Box::new(crate::output::JsonSink::new(std::io::stdout())),
    }];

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
    let tools = Builtin::new(&settings.working_directory).with_environment(command_environment(
        environment.clone(),
        key_variable,
        &stripped,
    ));

    // The secrets: each key variable that is set, whichever the order
    // picked, and the values of the listed variables that are set.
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
    let secrets = Secrets::new(values);

    Ok(Agent {
        adapters: Adapters {
            provider: Box::new(OpenAiProvider::new(provider_settings)),
            tools: Box::new(tools),
            store: Box::new(store),
            sinks,
            policy,
            ask: None,
            hooks: None,
            instructions: Some(Box::new(BaseText)),
            context: None,
        },
        model: settings.model.clone(),
        turn_limit: settings.max_turns,
        secrets,
    })
}

#[cfg(test)]
mod tests {
    use super::{AssembleError, BASE_TEXT, assemble};
    use crate::output::Mode;
    use crate::settings::{FileSettings, FileText, Flags, Settings, SettingsError, resolve};
    use omatik_core::adapter::{CallRequest, Decision};
    use omatik_core::event::AllowedBy;
    use std::future::Future;
    use std::path::{Path, PathBuf};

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
        let agent =
            assemble(&settings, None, Mode::Json, false, environment).expect("the agent is built");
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
        let agent = assemble(&settings, Some(&file), Mode::Json, false, environment)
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
        let agent =
            assemble(&settings, None, Mode::Json, false, Vec::new()).expect("the agent is built");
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
        let agent = assemble(&settings, Some(&file), Mode::Json, false, Vec::new())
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
        let error = match assemble(&settings, None, Mode::Json, false, Vec::new()) {
            Err(error) => error,
            Ok(_) => panic!("the provider refuses the base url"),
        };
        assert!(matches!(error, AssembleError::Provider(_)));
    }

    /// The base text is the draft wording of the instructions spec, and
    /// the instructions piece hands it over.
    #[test]
    fn the_instructions_piece_hands_the_base_text_over() {
        let home = TestDir::new();
        let settings = settings_at(home.path(), &[]);
        let agent =
            assemble(&settings, None, Mode::Json, false, Vec::new()).expect("the agent is built");
        let instructions = agent
            .adapters
            .instructions
            .as_ref()
            .expect("the base text is there");
        assert_eq!(wait(instructions.system_text()), Some(BASE_TEXT.to_owned()));
        assert!(
            BASE_TEXT.starts_with("You are omatik"),
            "the draft wording: {BASE_TEXT}"
        );
        assert!(
            BASE_TEXT.contains("four tools"),
            "the four tools: {BASE_TEXT}"
        );
    }
}
