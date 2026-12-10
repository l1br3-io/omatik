//! The settings and their order of precedence (P19).
//!
//! For each setting, the first one that has a value wins: the flag, then
//! the environment, then `omatik.toml`, then the default. The order
//! holds per setting, so `--model` on the command line does not stop
//! `omatik.toml` from supplying `base_url`. An empty value is no value:
//! the next place is read, as the provider's own settings read them.
//!
//! The environment and the current directory are read at the edge, by
//! `main`, and handed in here: a lookup and a path, never read from the
//! machine inside this module, so a test hands in its own.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::path::{Path, PathBuf};

/// What went wrong while resolving the settings.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SettingsError {
    /// No model is set anywhere: not on the command line, not in the
    /// environment, not in `omatik.toml`.
    #[error(
        "no model is set: set --model, OMATIK_MODEL (or OPENAI_MODEL), or model in omatik.toml"
    )]
    NoModel,
    /// Neither `OMATIK_HOME` nor `HOME` names where runs are kept.
    #[error("no home directory: neither OMATIK_HOME nor HOME is set")]
    NoHomeDirectory,
}

/// What the command line carries for the settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Flags {
    /// What `--model` carried.
    pub model: Option<String>,
    /// What `--base-url` carried.
    pub base_url: Option<String>,
    /// What `--max-turns` carried.
    pub max_turns: Option<u32>,
    /// What `--policy` carried.
    pub policy: Option<PathBuf>,
    /// What `--cwd` carried.
    pub cwd: Option<PathBuf>,
}

/// What `omatik.toml` carried for the settings at its top. The parts of
/// other modules (`[[rules]]`, `[secrets]`) are read by their own crates
/// out of the same text; nothing of them is here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileSettings {
    /// What `model` carried.
    pub model: Option<String>,
    /// What `base_url` carried.
    pub base_url: Option<String>,
    /// What `max_turns` carried.
    pub max_turns: Option<u32>,
}

/// The policy file to read, as the settings resolved it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyPath {
    /// The file `--policy` named: it is read, and a file that cannot be
    /// read is an error.
    Named(PathBuf),
    /// `omatik.toml` in the run's working directory: read when there is
    /// one, and the defaults when there is none.
    Default(PathBuf),
}

/// The settings one run needs, each resolved on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The model to ask for.
    pub model: String,
    /// Where the endpoint answers. The default is a local Ollama.
    pub base_url: String,
    /// The key, from the environment alone, or none.
    pub api_key: Option<String>,
    /// How many turns a run may take before it stops at the limit. 50
    /// by default.
    pub max_turns: u32,
    /// Where runs are kept: the home directory the store opens at.
    pub home: PathBuf,
    /// The run's working directory, made absolute before anything sees
    /// it.
    pub working_directory: PathBuf,
    /// The policy file to read.
    pub policy_path: PolicyPath,
}

/// The default base url, when nothing is set anywhere: a local Ollama.
const DEFAULT_BASE_URL: &str = "http://localhost:11434/v1";

/// The default number of turns, when nothing is set anywhere.
const DEFAULT_MAX_TURNS: u32 = 50;

/// Resolves the settings, each on its own, in the order of P19. The
/// file's values are handed in, read by the caller from the policy file
/// the resolved [`PolicyPath`] names; the environment comes as a
/// lookup, and the current directory as the absolute path `main` read
/// at the edge.
///
/// # Errors
/// `SettingsError::NoModel` when no model is set anywhere, and
/// `SettingsError::NoHomeDirectory` when neither `OMATIK_HOME` nor
/// `HOME` is set.
pub fn resolve(
    flags: &Flags,
    file: &FileSettings,
    current_directory: &Path,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Settings, SettingsError> {
    let env_value = |name: &str| env(name).filter(|value| !value.is_empty());
    let model = first_set(&[
        flags.model.as_deref(),
        env_value("OMATIK_MODEL").as_deref(),
        env_value("OPENAI_MODEL").as_deref(),
        file.model.as_deref(),
    ])
    .map(str::to_owned)
    .ok_or(SettingsError::NoModel)?;
    let base_url = first_set(&[
        flags.base_url.as_deref(),
        env_value("OMATIK_BASE_URL").as_deref(),
        env_value("OPENAI_BASE_URL").as_deref(),
        file.base_url.as_deref(),
    ])
    .unwrap_or(DEFAULT_BASE_URL)
    .to_owned();
    let api_key = env_value("OMATIK_API_KEY").or_else(|| env_value("OPENAI_API_KEY"));
    let max_turns = flags
        .max_turns
        .or(file.max_turns)
        .unwrap_or(DEFAULT_MAX_TURNS);
    let home = home_of(&env_value)?;
    let working_directory = absolute_working_directory(flags.cwd.as_deref(), current_directory);
    let policy_path = match &flags.policy {
        Some(path) => PolicyPath::Named(path.clone()),
        None => PolicyPath::Default(working_directory.join("omatik.toml")),
    };
    Ok(Settings {
        model,
        base_url,
        api_key,
        max_turns,
        home,
        working_directory,
        policy_path,
    })
}

/// The home directory runs are kept at: `OMATIK_HOME` when the lookup
/// has it, else `HOME`, else an error. An empty value is not set.
fn home_of(env: &impl Fn(&str) -> Option<String>) -> Result<PathBuf, SettingsError> {
    env("OMATIK_HOME")
        .or_else(|| env("HOME"))
        .map(PathBuf::from)
        .ok_or(SettingsError::NoHomeDirectory)
}

/// The run's working directory, made absolute: a relative `--cwd` is
/// joined onto the current directory, an absolute one stands as it is,
/// and with no `--cwd` the current directory stands. The current
/// directory handed in is absolute, as `current_dir` gives it.
fn absolute_working_directory(cwd: Option<&Path>, current_directory: &Path) -> PathBuf {
    match cwd {
        None => current_directory.to_path_buf(),
        Some(cwd) if cwd.is_absolute() => cwd.to_path_buf(),
        Some(cwd) => current_directory.join(cwd),
    }
}

/// The first value that is there and not empty, or none.
fn first_set<'a>(levels: &[Option<&'a str>]) -> Option<&'a str> {
    levels
        .iter()
        .flatten()
        .copied()
        .find(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::{FileSettings, Flags, PolicyPath, SettingsError, resolve};
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    /// One level of a setting.
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Level {
        Flag,
        OmatikEnv,
        OpenaiEnv,
        File,
    }

    /// The value each level of `model` carries.
    const MODEL_VALUES: &[(Level, &str)] = &[
        (Level::Flag, "flag-model"),
        (Level::OmatikEnv, "omatik-env-model"),
        (Level::OpenaiEnv, "openai-env-model"),
        (Level::File, "file-model"),
    ];

    /// The value each level of `base_url` carries.
    const BASE_URL_VALUES: &[(Level, &str)] = &[
        (Level::Flag, "https://flag-host:11434/v1"),
        (Level::OmatikEnv, "https://omatik-env:11434/v1"),
        (Level::OpenaiEnv, "https://openai-env:11434/v1"),
        (Level::File, "https://file-host:11434/v1"),
    ];

    /// `Flags` where the named levels of one setting carry the value the
    /// table holds for the level.
    fn flags_for(table: &[(Level, &str)], levels: &[Level], setting: Which) -> Flags {
        let value = |level: Level| {
            table
                .iter()
                .find(|(table_level, _)| *table_level == level)
                .map(|(_, value)| (*value).to_owned())
        };
        let (model, base_url) = match (setting, levels.contains(&Level::Flag)) {
            (Which::Model, true) => (value(Level::Flag), None),
            (Which::BaseUrl, true) => (None, value(Level::Flag)),
            (_, false) => (None, None),
        };
        Flags {
            model,
            base_url,
            ..Default::default()
        }
    }

    /// Which setting a table is about.
    #[derive(Clone, Copy, PartialEq)]
    enum Which {
        Model,
        BaseUrl,
    }

    /// `FileSettings` where the file level carries the value the table
    /// holds, for the setting asked about.
    fn file_for(table: &[(Level, &str)], levels: &[Level], setting: Which) -> FileSettings {
        let file_value = || {
            table
                .iter()
                .find(|(level, _)| *level == Level::File)
                .map(|(_, value)| (*value).to_owned())
        };
        let (model, base_url) = match (setting, levels.contains(&Level::File)) {
            (Which::Model, true) => (file_value(), None),
            (Which::BaseUrl, true) => (None, file_value()),
            (_, false) => (None, None),
        };
        FileSettings {
            model,
            base_url,
            ..Default::default()
        }
    }

    /// An environment where the named levels of one setting are set at
    /// the variables the levels name for that setting, and a home
    /// directory of the test's own stands for everything a resolution
    /// needs besides.
    fn env_for(
        table: &[(Level, &str)],
        levels: &[Level],
        setting: Which,
    ) -> impl Fn(&str) -> Option<String> {
        let mut map: HashMap<String, String> = HashMap::new();
        for (level, value) in table {
            if !levels.contains(level) {
                continue;
            }
            let name = match (setting, level) {
                (Which::Model, Level::OmatikEnv) => "OMATIK_MODEL",
                (Which::Model, Level::OpenaiEnv) => "OPENAI_MODEL",
                (Which::BaseUrl, Level::OmatikEnv) => "OMATIK_BASE_URL",
                (Which::BaseUrl, Level::OpenaiEnv) => "OPENAI_BASE_URL",
                _ => continue,
            };
            map.insert(name.to_owned(), (*value).to_owned());
        }
        move |name| {
            map.get(name).cloned().or_else(|| match name {
                "OMATIK_HOME" => Some("/home/me/omatik-home".to_owned()),
                _ => None,
            })
        }
    }

    /// An environment with a home directory of the test's own and
    /// nothing else set.
    fn env_with_home() -> impl Fn(&str) -> Option<String> {
        |name| match name {
            "OMATIK_HOME" => Some("/home/me/omatik-home".to_owned()),
            _ => None,
        }
    }

    /// The current directory every test hands in, absolute.
    fn current_directory() -> PathBuf {
        PathBuf::from("/home/me/project")
    }

    /// Flags with a model set, so a resolution that is not about the
    /// model succeeds.
    fn flags_with_model() -> Flags {
        Flags {
            model: Some("test-model".to_owned()),
            ..Default::default()
        }
    }

    /// The model takes the first level that carries a value, and no
    /// model anywhere is an error.
    #[test]
    fn model_takes_the_first_level_that_carries_a_value() {
        let all = [Level::Flag, Level::OmatikEnv, Level::OpenaiEnv, Level::File];
        for from in 0..all.len() {
            let levels = all.get(from..).expect("the suffix starts inside the table");
            let settings = resolve(
                &flags_for(MODEL_VALUES, levels, Which::Model),
                &file_for(MODEL_VALUES, levels, Which::Model),
                &current_directory(),
                env_for(MODEL_VALUES, levels, Which::Model),
            )
            .unwrap_or_else(|error| panic!("the model at level {from} did not resolve: {error}"));
            let first = levels
                .first()
                .and_then(|level| {
                    MODEL_VALUES
                        .iter()
                        .find(|(table, _)| *table == *level)
                        .map(|(_, value)| *value)
                })
                .expect("the table holds every level");
            assert_eq!(settings.model, first, "the model skipped {from} levels");
        }
        let error = resolve(
            &flags_for(MODEL_VALUES, &[], Which::Model),
            &file_for(MODEL_VALUES, &[], Which::Model),
            &current_directory(),
            env_for(MODEL_VALUES, &[], Which::Model),
        )
        .expect_err("no model anywhere is an error");
        assert!(matches!(error, SettingsError::NoModel));
    }

    /// The base url takes the first level that carries a value, and the
    /// default stands when every level is empty.
    #[test]
    fn base_url_takes_the_first_level_that_carries_a_value() {
        let all = [Level::Flag, Level::OmatikEnv, Level::OpenaiEnv, Level::File];
        for from in 0..=all.len() {
            let levels = all.get(from..).unwrap_or(&[]);
            let mut flags = flags_for(BASE_URL_VALUES, levels, Which::BaseUrl);
            flags.model = Some("test-model".to_owned());
            let settings = resolve(
                &flags,
                &file_for(BASE_URL_VALUES, levels, Which::BaseUrl),
                &current_directory(),
                env_for(BASE_URL_VALUES, levels, Which::BaseUrl),
            )
            .unwrap_or_else(|error| {
                panic!("the base url at level {from} did not resolve: {error}")
            });
            let expected = levels
                .first()
                .and_then(|level| {
                    BASE_URL_VALUES
                        .iter()
                        .find(|(table, _)| table == level)
                        .map(|(_, value)| (*value).to_owned())
                })
                .unwrap_or_else(|| "http://localhost:11434/v1".to_owned());
            assert_eq!(
                settings.base_url, expected,
                "the base url skipped {from} levels"
            );
        }
    }

    /// A flag for one setting leaves another to the file: `--model` on
    /// the command line does not stop `omatik.toml` from supplying
    /// `base_url`.
    #[test]
    fn a_flag_for_one_setting_leaves_another_to_the_file() {
        let settings = resolve(
            &flags_for(MODEL_VALUES, &[Level::Flag], Which::Model),
            &file_for(BASE_URL_VALUES, &[Level::File], Which::BaseUrl),
            &current_directory(),
            env_with_home(),
        )
        .expect("the settings resolve");
        assert_eq!(settings.model, "flag-model");
        assert_eq!(settings.base_url, "https://file-host:11434/v1");
    }

    /// An empty value is no value, wherever it sits: the next place is
    /// read.
    #[test]
    fn an_empty_value_is_no_value() {
        let flags = Flags {
            model: Some(String::new()),
            ..Default::default()
        };
        let file = FileSettings {
            model: Some("file-model".to_owned()),
            ..Default::default()
        };
        let settings = resolve(&flags, &file, &current_directory(), env_with_home())
            .expect("an empty flag is no value");
        assert_eq!(settings.model, "file-model", "an empty flag is passed over");

        let env = |name: &str| match name {
            "OMATIK_MODEL" => Some(String::new()),
            "OPENAI_MODEL" => Some("openai-env-model".to_owned()),
            "OMATIK_HOME" => Some("/home/me/omatik-home".to_owned()),
            _ => None,
        };
        let settings = resolve(
            &Flags::default(),
            &FileSettings::default(),
            &current_directory(),
            env,
        )
        .expect("an empty OMATIK_MODEL is no value");
        assert_eq!(
            settings.model, "openai-env-model",
            "an empty OMATIK_MODEL is passed over"
        );
    }

    /// `max_turns` takes the flag, then the file, then the default of
    /// 50.
    #[test]
    fn max_turns_takes_the_flag_then_the_file_then_the_default() {
        let mut flags = flags_with_model();
        flags.max_turns = Some(7);
        let file = FileSettings {
            max_turns: Some(9),
            ..Default::default()
        };
        let settings = resolve(&flags, &file, &current_directory(), env_with_home())
            .expect("the settings resolve");
        assert_eq!(settings.max_turns, 7, "the flag wins");

        let settings = resolve(
            &flags_with_model(),
            &file,
            &current_directory(),
            env_with_home(),
        )
        .expect("the settings resolve");
        assert_eq!(settings.max_turns, 9, "the file is next");

        let settings = resolve(
            &flags_with_model(),
            &FileSettings::default(),
            &current_directory(),
            env_with_home(),
        )
        .expect("the settings resolve");
        assert_eq!(settings.max_turns, 50, "the default stands");
    }

    /// The key comes from the environment alone: `OMATIK_API_KEY`, then
    /// `OPENAI_API_KEY`. Nothing on the command line or in the file
    /// names it.
    #[test]
    fn the_key_comes_from_the_environment_only() {
        let omatik = |name: &str| match name {
            "OMATIK_API_KEY" => Some("omatik-key-value".to_owned()),
            "OMATIK_MODEL" => Some("test-model".to_owned()),
            "OMATIK_HOME" => Some("/home/me/omatik-home".to_owned()),
            _ => None,
        };
        let settings = resolve(
            &Flags::default(),
            &FileSettings::default(),
            &current_directory(),
            omatik,
        )
        .expect("the settings resolve");
        assert_eq!(settings.api_key.as_deref(), Some("omatik-key-value"));

        let openai = |name: &str| match name {
            "OPENAI_API_KEY" => Some("openai-key-value".to_owned()),
            "OMATIK_MODEL" => Some("test-model".to_owned()),
            "OMATIK_HOME" => Some("/home/me/omatik-home".to_owned()),
            _ => None,
        };
        let settings = resolve(
            &Flags::default(),
            &FileSettings::default(),
            &current_directory(),
            openai,
        )
        .expect("the settings resolve");
        assert_eq!(settings.api_key.as_deref(), Some("openai-key-value"));

        let settings = resolve(
            &flags_with_model(),
            &FileSettings::default(),
            &current_directory(),
            env_with_home(),
        )
        .expect("the settings resolve without a key");
        assert_eq!(settings.api_key, None, "no variable, no key");
    }

    /// The home directory is `OMATIK_HOME`, else `HOME`, else an error.
    /// An empty value is not set.
    #[test]
    fn the_home_directory_is_omatik_home_then_home() {
        let env = |name: &str| match name {
            "OMATIK_HOME" => Some("/data/omatik".to_owned()),
            "HOME" => Some("/home/me".to_owned()),
            "OMATIK_MODEL" => Some("test-model".to_owned()),
            _ => None,
        };
        let settings = resolve(
            &Flags::default(),
            &FileSettings::default(),
            &current_directory(),
            env,
        )
        .expect("the settings resolve");
        assert_eq!(settings.home, PathBuf::from("/data/omatik"));

        let home_only = |name: &str| match name {
            "HOME" => Some("/home/me".to_owned()),
            "OMATIK_MODEL" => Some("test-model".to_owned()),
            _ => None,
        };
        let settings = resolve(
            &Flags::default(),
            &FileSettings::default(),
            &current_directory(),
            home_only,
        )
        .expect("the settings resolve");
        assert_eq!(settings.home, PathBuf::from("/home/me"));

        let error = resolve(
            &flags_with_model(),
            &FileSettings::default(),
            &current_directory(),
            |_| None,
        )
        .expect_err("neither OMATIK_HOME nor HOME is an error");
        assert!(matches!(error, SettingsError::NoHomeDirectory));

        let empty_omatik = |name: &str| match name {
            "OMATIK_HOME" => Some(String::new()),
            "HOME" => Some("/home/me".to_owned()),
            "OMATIK_MODEL" => Some("test-model".to_owned()),
            _ => None,
        };
        let settings = resolve(
            &Flags::default(),
            &FileSettings::default(),
            &current_directory(),
            empty_omatik,
        )
        .expect("an empty OMATIK_HOME is not set");
        assert_eq!(settings.home, PathBuf::from("/home/me"));
    }

    /// The run's working directory handed on is absolute: with no
    /// `--cwd` it is the current directory, with a relative one it is
    /// joined onto it, and with an absolute one it stands as it is.
    #[test]
    fn the_working_directory_is_absolute_in_every_case() {
        let current = current_directory();
        let settings = resolve(
            &flags_with_model(),
            &FileSettings::default(),
            &current,
            env_with_home(),
        )
        .expect("the settings resolve");
        assert_eq!(
            settings.working_directory, current,
            "with no --cwd the current directory stands"
        );

        let mut flags = flags_with_model();
        flags.cwd = Some(PathBuf::from("sub/dir"));
        let settings = resolve(&flags, &FileSettings::default(), &current, env_with_home())
            .expect("the settings resolve");
        assert_eq!(
            settings.working_directory,
            current.join("sub/dir"),
            "a relative --cwd is joined onto the current directory"
        );

        let mut flags = flags_with_model();
        flags.cwd = Some(PathBuf::from("/elsewhere/run"));
        let settings = resolve(&flags, &FileSettings::default(), &current, env_with_home())
            .expect("the settings resolve");
        assert_eq!(
            settings.working_directory,
            PathBuf::from("/elsewhere/run"),
            "an absolute --cwd stands as it is"
        );
    }

    /// The policy file is the one `--policy` named, else `omatik.toml`
    /// in the run's working directory.
    #[test]
    fn the_policy_path_is_the_named_file_or_omatik_toml_in_the_working_directory() {
        let mut flags = flags_with_model();
        flags.policy = Some(PathBuf::from("/etc/omatik.toml"));
        let settings = resolve(
            &flags,
            &FileSettings::default(),
            &current_directory(),
            env_with_home(),
        )
        .expect("the settings resolve");
        assert_eq!(
            settings.policy_path,
            PolicyPath::Named(PathBuf::from("/etc/omatik.toml")),
            "--policy names the file"
        );

        let settings = resolve(
            &flags_with_model(),
            &FileSettings::default(),
            &current_directory(),
            env_with_home(),
        )
        .expect("the settings resolve");
        assert_eq!(
            settings.policy_path,
            PolicyPath::Default(Path::new("/home/me/project").join("omatik.toml")),
            "without --policy the file is omatik.toml in the working directory"
        );
    }

    /// No model anywhere is an error that says how to set one.
    #[test]
    fn no_model_anywhere_is_an_error_that_says_how_to_set_one() {
        let error = resolve(
            &Flags::default(),
            &FileSettings::default(),
            &current_directory(),
            env_with_home(),
        )
        .expect_err("no model anywhere is an error");
        let shown = error.to_string();
        assert!(shown.contains("--model"), "names the flag: {shown}");
        assert!(
            shown.contains("OMATIK_MODEL"),
            "names the variable: {shown}"
        );
        assert!(shown.contains("omatik.toml"), "names the file: {shown}");
    }
}
