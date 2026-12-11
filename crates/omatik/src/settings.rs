//! The settings and their order of precedence (P19).
//!
//! For each setting, the first one that has a value wins: the flag, then
//! the environment, then `omatik.toml`, then the default. The order
//! holds per setting, so `--model` on the command line does not stop
//! `omatik.toml` from supplying `base_url`. An empty value is no value:
//! the next place is read, as the provider's own settings read them.
//!
//! The policy file is read once, here: its text goes whole to the parts
//! of other modules (`policy` takes `[[rules]]` and `[secrets]` out of
//! the same document), and the settings at its top are read with a
//! refusal for a key at the top that nobody knows, so a typo never
//! passes in silence.
//!
//! The environment and the current directory are read at the edge, by
//! `main`, and handed in here: a lookup and a path, never read from the
//! machine inside this module, so a test hands in its own.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// What went wrong while resolving the settings, or while reading
/// `omatik.toml`.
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
    #[error("no home directory: neither OMATIK_HOME nor HOME has a value")]
    NoHomeDirectory,
    /// The policy file could not be read.
    #[error("{}: {source}", path.display())]
    ReadFile {
        /// The path that could not be read.
        path: PathBuf,
        /// What the operating system said.
        source: std::io::Error,
    },
    /// The policy file is not valid TOML, or a key at its top that this
    /// build does not know is there. The message names the line, the
    /// column and the reason, and shows no line of the file: a slip on
    /// a line that holds a key must not print it. The render is the
    /// policy crate's own, the first copy (`not_valid_toml_message`).
    #[error(
        "omatik.toml: {}",
        omatik_policy::file::not_valid_toml_message(.0)
    )]
    Toml(#[from] toml::de::Error),
    /// The file carries `api_key`. The key never comes from this file.
    #[error(
        "api_key never comes from omatik.toml: set the key with OMATIK_API_KEY or OPENAI_API_KEY"
    )]
    ApiKeyInFile,
    /// A price is not one omatik reads. The message says why.
    #[error("{key}: {reason}")]
    BadPrice {
        /// The key the price came from.
        key: &'static str,
        /// Why the price is refused.
        reason: String,
    },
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
    /// What `input_price` carried, as whole millionths of a dollar per
    /// million tokens.
    pub input_price: Option<u64>,
    /// What `output_price` carried, as whole millionths of a dollar per
    /// million tokens.
    pub output_price: Option<u64>,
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
    /// The variable the key came from, or none when there is no key: a
    /// command is stripped of it, so it never sees the key.
    pub api_key_variable: Option<&'static str>,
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

/// The two variables the key comes from, in the order of the settings:
/// `resolve` reads the key from them, and `assemble` strips both from a
/// command's environment and masks each value that is set, whichever
/// the order picked. One fact, one place.
pub(crate) const KEY_VARIABLES: [&str; 2] = ["OMATIK_API_KEY", "OPENAI_API_KEY"];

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
/// `HOME` has a value.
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
    let [first_key, second_key] = KEY_VARIABLES;
    let (api_key, api_key_variable) = match env_value(first_key) {
        Some(value) => (Some(value), Some(first_key)),
        None => match env_value(second_key) {
            Some(value) => (Some(value), Some(second_key)),
            None => (None, None),
        },
    };
    let max_turns = flags
        .max_turns
        .or(file.max_turns)
        .unwrap_or(DEFAULT_MAX_TURNS);
    // The rule of where runs are kept lives in the store: `OMATIK_HOME`
    // when the lookup has it, else `.omatik` under `HOME`. Whatever the
    // store hands back, the settings say there is no home directory,
    // with the same message.
    let home =
        omatik_store::paths::default_dir(env_value).map_err(|_| SettingsError::NoHomeDirectory)?;
    let (working_directory, policy_path) = paths(flags, current_directory);
    Ok(Settings {
        model,
        base_url,
        api_key,
        api_key_variable,
        max_turns,
        home,
        working_directory,
        policy_path,
    })
}

/// The run's working directory, made absolute, and the policy file to
/// read: what the flags and the current directory make of the two
/// paths. The run command calls this before it resolves, to read the
/// policy file once, and [`resolve`] calls it again for its own
/// settings; both read the same two paths, from the same two inputs.
///
/// The working directory is made absolute: a relative `--cwd` is joined
/// onto the current directory, an absolute one stands as it is, and
/// with no `--cwd` the current directory stands. The current directory
/// handed in is absolute, as `current_dir` gives it.
pub fn paths(flags: &Flags, current_directory: &Path) -> (PathBuf, PolicyPath) {
    let working_directory = match flags.cwd.as_deref() {
        None => current_directory.to_path_buf(),
        Some(cwd) if cwd.is_absolute() => cwd.to_path_buf(),
        Some(cwd) => current_directory.join(cwd),
    };
    let policy_path = match &flags.policy {
        Some(path) => PolicyPath::Named(path.clone()),
        None => PolicyPath::Default(working_directory.join("omatik.toml")),
    };
    (working_directory, policy_path)
}

/// The two prices of the file's settings, both set or none: the input
/// tokens' price and the output tokens', whole millionths of a dollar
/// per million tokens. The sink of a run is the caller's to give
/// (assemble's door takes one), and the caller finds the prices here,
/// from the file it already read.
pub fn prices(file: &FileSettings) -> Option<(u64, u64)> {
    match (file.input_price, file.output_price) {
        (Some(input), Some(output)) => Some((input, output)),
        _ => None,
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

/// The text of the policy file, read once, and what this build's own
/// keys at its top say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileText {
    /// The whole text of the file, for the parts of other modules that
    /// read the same document (`policy` takes `[[rules]]` and
    /// `[secrets]` out of it; it is not read again).
    pub text: String,
    /// The settings at the top of the file.
    pub settings: FileSettings,
    /// One line per table for a part this build lacks, to go to standard
    /// error.
    pub warnings: Vec<String>,
}

/// The shape of the policy file, as far as this build reads it. A key at
/// the top that is not here is refused by the reader, so a typo never
/// passes in silence. `rules` and `secrets` belong to the `policy`
/// crate, which reads them out of the same text; `mcp` belongs to a part
/// this build does not have, and is ignored with a line.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileDocument {
    /// The model to ask for.
    model: Option<String>,
    /// Where the endpoint answers.
    base_url: Option<String>,
    /// How many turns a run may take.
    max_turns: Option<u32>,
    /// The price of the tokens a turn takes in, per million.
    input_price: Option<String>,
    /// The price of the tokens a turn writes, per million.
    output_price: Option<String>,
    /// The key, refused: it never comes from this file. Held as any
    /// value, so the refusal fires in every shape the key can take - a
    /// string, a table, a number - and the parser's message never shows
    /// instead.
    #[allow(
        dead_code,
        reason = "held only so the key is refused in every shape; the value is never read"
    )]
    api_key: Option<toml::Value>,
    /// The `[[rules]]` tables, the policy crate's own. Named here only
    /// so the key is known, and held in any shape, so a key of the wrong
    /// shape is not refused here but answered by the policy crate's own
    /// words; the policy crate reads its part out of the same text.
    #[allow(
        dead_code,
        reason = "the key is named so it is not refused; the policy crate reads it from the text"
    )]
    rules: Option<toml::Value>,
    /// The `hooks` key, the hooks crate's own. Named here only so the
    /// key is known, and held in any shape, so a key of the wrong
    /// shape is not refused here but answered by the hooks crate's
    /// own words; the hooks crate reads its part out of the same text.
    #[allow(
        dead_code,
        reason = "the key is named so it is not refused; the hooks crate reads it from the text"
    )]
    hooks: Option<toml::Value>,
    /// The `[secrets]` table, the policy crate's own. Named here only
    /// so the key is known; the policy crate reads its part out of the
    /// same text.
    #[allow(
        dead_code,
        reason = "the key is named so it is not refused; the policy crate reads it from the text"
    )]
    secrets: Option<toml::Table>,
    /// The `mcp` table, the `mcp` crate's own. Named here only so the
    /// key is not refused; that crate reads its part out of the same
    /// text. In a build without the `mcp` feature the table is ignored
    /// with a line.
    #[allow(
        dead_code,
        reason = "the key is named so it is not refused; the mcp crate reads it from the text"
    )]
    mcp: Option<toml::Table>,
}

/// Reads the policy file the settings name, once. The file `--policy`
/// named must be readable; the default file is the defaults when there
/// is none.
///
/// # Errors
/// `SettingsError::ReadFile` when a file that must be read cannot be,
/// `SettingsError::Toml` when it is not valid TOML or carries a key at
/// the top that this build does not know, `SettingsError::ApiKeyInFile`
/// when it carries `api_key`, and `SettingsError::BadPrice` when a
/// price is not one omatik reads.
pub fn read_policy_file(path: &PolicyPath) -> Result<Option<FileText>, SettingsError> {
    let must_read = matches!(path, PolicyPath::Named(_));
    let path = match path {
        PolicyPath::Named(path) | PolicyPath::Default(path) => path,
    };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(source) if !must_read && source.kind() == std::io::ErrorKind::NotFound => {
            // The default file is not there: the defaults stand, and
            // nothing else is read.
            return Ok(None);
        }
        Err(source) => {
            return Err(SettingsError::ReadFile {
                path: path.clone(),
                source,
            });
        }
    };
    let (settings, warnings) = parse_settings(&text)?;
    Ok(Some(FileText {
        text,
        settings,
        warnings,
    }))
}

/// Reads this build's own keys out of the text of the policy file, with
/// one line per table for a part this build lacks.
///
/// # Errors
/// `SettingsError::Toml` when the text is not valid TOML or a key at
/// the top is not one this build knows, `SettingsError::ApiKeyInFile`
/// when it carries `api_key`, and `SettingsError::BadPrice` when a
/// price is not one omatik reads.
fn parse_settings(text: &str) -> Result<(FileSettings, Vec<String>), SettingsError> {
    let document: FileDocument = toml::from_str(text)?;
    if document.api_key.is_some() {
        return Err(SettingsError::ApiKeyInFile);
    }
    // In a build with the `mcp` feature the table is known: the mcp
    // crate reads it where the hooks are read, and no warning is due,
    // so nothing is pushed. In the light build the part does not
    // exist, and the one line is the whole of it.
    #[cfg_attr(feature = "mcp", allow(unused_mut))]
    let mut warnings = Vec::new();
    #[cfg(not(feature = "mcp"))]
    if document.mcp.is_some() {
        warnings.push(
            "mcp servers are a part this build does not have: the mcp table is ignored".to_owned(),
        );
    }
    let input_price = price_of(document.input_price.as_deref(), "input_price")?;
    let output_price = price_of(document.output_price.as_deref(), "output_price")?;
    Ok((
        FileSettings {
            model: document.model,
            base_url: document.base_url,
            max_turns: document.max_turns,
            input_price,
            output_price,
        },
        warnings,
    ))
}

/// A price from its text: whole millionths of a dollar per million
/// tokens. `"0.15"` is 150,000. The text is digits with at most one dot
/// and at most six decimals; nothing is a floating-point number.
///
/// # Errors
/// `SettingsError::BadPrice` for a negative price, one with more than
/// six decimals, one that is not such a number, and one too large to
/// hold.
fn price_of(text: Option<&str>, key: &'static str) -> Result<Option<u64>, SettingsError> {
    let Some(text) = text else {
        return Ok(None);
    };
    let bad = |reason: &str| SettingsError::BadPrice {
        key,
        reason: reason.to_owned(),
    };
    if text.starts_with('-') {
        return Err(bad("a negative price is refused"));
    }
    let (whole, fraction) = match text.split_once('.') {
        Some((whole, fraction)) => (whole, fraction),
        None => (text, ""),
    };
    if fraction.len() > 6 {
        return Err(bad("it has more than six decimals"));
    }
    let whole_ok = !whole.is_empty() && whole.bytes().all(|byte| byte.is_ascii_digit());
    let fraction_ok = fraction.bytes().all(|byte| byte.is_ascii_digit());
    if !whole_ok || !fraction_ok {
        return Err(bad(
            "it is not a number: digits with at most one dot and at most six decimals",
        ));
    }
    let whole_millionths = whole
        .parse::<u64>()
        .map_err(|_| bad("it is too large to hold"))?
        .checked_mul(1_000_000)
        .ok_or_else(|| bad("it is too large to hold"))?;
    let mut padded = fraction.to_owned();
    while padded.len() < 6 {
        padded.push('0');
    }
    let fraction_millionths = padded
        .parse::<u64>()
        .map_err(|_| bad("it is too large to hold"))?;
    Ok(Some(
        whole_millionths
            .checked_add(fraction_millionths)
            .ok_or_else(|| bad("it is too large to hold"))?,
    ))
}

/// The cost of tokens at a price, in millionths of a dollar: the tokens
/// times the price, divided by a million, rounded to the nearest whole
/// millionth. A product beyond what a u64 holds is saturated: a cost
/// that large is beyond absurd, and the line still shows a number.
pub fn cost_micros(tokens: u64, price: u64) -> u64 {
    tokens.saturating_mul(price).saturating_add(500_000) / 1_000_000
}

#[cfg(test)]
mod tests {
    use super::{
        FileSettings, Flags, PolicyPath, SettingsError, cost_micros, parse_settings, price_of,
        read_policy_file, resolve,
    };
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

    /// The home directory is `OMATIK_HOME`, else `.omatik` under `HOME`,
    /// else an error. An empty value is not set.
    #[test]
    fn the_home_directory_is_omatik_home_then_omatik_under_home() {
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
        assert_eq!(settings.home, PathBuf::from("/home/me").join(".omatik"));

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
        assert_eq!(settings.home, PathBuf::from("/home/me").join(".omatik"));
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

    /// Every key this build knows at the top of the file is read.
    #[test]
    fn every_key_is_read() {
        let text = r#"
model = "qwen3:8b"
base_url = "http://localhost:11434/v1"
max_turns = 20
input_price = "0.15"
output_price = "0.60"
"#;
        let (file, warnings) = parse_settings(text).expect("every key is read");
        assert_eq!(file.model.as_deref(), Some("qwen3:8b"));
        assert_eq!(file.base_url.as_deref(), Some("http://localhost:11434/v1"));
        assert_eq!(file.max_turns, Some(20));
        assert_eq!(
            file.input_price,
            Some(150_000),
            "0.15 is 150,000 millionths"
        );
        assert_eq!(
            file.output_price,
            Some(600_000),
            "0.60 is 600,000 millionths"
        );
        assert!(warnings.is_empty(), "nothing to warn about: {warnings:?}");
    }

    /// A key at the top that this build does not know is an error that
    /// names it, so a typo never passes in silence.
    #[test]
    fn an_unknown_top_level_key_is_an_error_that_names_it() {
        let text = "model2 = \"qwen3:8b\"\n";
        let error = parse_settings(text).expect_err("an unknown key is an error");
        let shown = error.to_string();
        assert!(shown.contains("model2"), "names the key: {shown}");
    }

    /// `api_key` in the file is refused: the key never comes from this
    /// file.
    #[test]
    fn api_key_in_the_file_is_refused_and_names_the_key() {
        let text = "api_key = \"never-in-a-file\"\n";
        let error = parse_settings(text).expect_err("api_key is refused");
        let shown = error.to_string();
        assert!(shown.contains("api_key"), "names the key: {shown}");
        assert!(
            shown.contains("OMATIK_API_KEY"),
            "says where the key belongs: {shown}"
        );
        assert!(
            !shown.contains("never-in-a-file"),
            "the value is not shown: {shown}"
        );
    }

    /// A fresh directory beside the test binary, removed when the value
    /// drops, for the policy files a test reads: the copy of the helper
    /// of `crates/omatik-tools/src/testdir.rs` that these tests use.
    /// That this is another copy of it is a finding for the end of the
    /// run.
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
                    "omatik-cli-settings-{}-{ordinal}",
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

    /// A named file that is there is read, whole: its settings come out.
    #[test]
    fn a_named_file_that_is_there_is_read() {
        let dir = TestDir::new();
        let path = dir.path().join("mine.toml");
        std::fs::write(&path, "model = \"from-the-file\"\n")
            .expect("the test's policy file is written");
        let file = read_policy_file(&PolicyPath::Named(path))
            .expect("a named file that is there is read")
            .expect("the file is read");
        assert_eq!(
            file.settings.model.as_deref(),
            Some("from-the-file"),
            "the settings come out of it"
        );
    }

    /// A named file that is missing is an error that names the path.
    #[test]
    fn a_named_file_that_is_missing_is_an_error_that_names_the_path() {
        let dir = TestDir::new();
        let path = dir.path().join("no-such-file.toml");
        let error = read_policy_file(&PolicyPath::Named(path.clone()))
            .expect_err("a named file that is missing is an error");
        assert!(matches!(error, SettingsError::ReadFile { .. }), "{error}");
        assert!(
            error.to_string().contains(&path.display().to_string()),
            "names the path: {error}"
        );
    }

    /// A named file that is a directory is an error that names the
    /// path.
    #[test]
    fn a_named_file_that_is_a_directory_is_an_error_that_names_the_path() {
        let dir = TestDir::new();
        let path = dir.path().join("a-directory");
        std::fs::create_dir(&path).expect("the test's directory is made");
        let error = read_policy_file(&PolicyPath::Named(path.clone()))
            .expect_err("a directory is an error");
        assert!(matches!(error, SettingsError::ReadFile { .. }), "{error}");
        assert!(
            error.to_string().contains(&path.display().to_string()),
            "names the path: {error}"
        );
    }

    /// The default file that is missing is none: the defaults stand.
    #[test]
    fn a_default_file_that_is_missing_is_none() {
        let dir = TestDir::new();
        let file = read_policy_file(&PolicyPath::Default(dir.path().join("omatik.toml")))
            .expect("a missing default file is no error");
        assert!(file.is_none(), "the defaults stand: {file:?}");
    }

    /// The default file that is there is read.
    #[test]
    fn a_default_file_that_is_there_is_read() {
        let dir = TestDir::new();
        let path = dir.path().join("omatik.toml");
        std::fs::write(&path, "model = \"from-the-default-file\"\n")
            .expect("the test's policy file is written");
        let file = read_policy_file(&PolicyPath::Default(path))
            .expect("a default file that is there is read")
            .expect("the file is read");
        assert_eq!(
            file.settings.model.as_deref(),
            Some("from-the-default-file"),
            "the settings come out of it"
        );
    }

    /// `api_key` is refused in every form it can take: a string, empty
    /// or not, a table, a number. The refusal tells where the key
    /// belongs, and the parser's message never shows instead.
    #[test]
    fn api_key_is_refused_in_every_form_it_can_take() {
        for text in [
            "api_key = \"never-in-a-file\"\n",
            "api_key = \"\"\n",
            "[api_key]\nserver = \"x\"\n",
            "api_key = 5\n",
        ] {
            let error = parse_settings(text).expect_err("api_key is refused");
            assert!(
                matches!(error, SettingsError::ApiKeyInFile),
                "the refusal, not the parser's message: {text:?} gave {error}"
            );
            let shown = error.to_string();
            assert!(
                shown.contains("OMATIK_API_KEY"),
                "says where the key belongs: {shown}"
            );
        }
    }

    /// A price is a string that becomes whole millionths of a dollar
    /// per million tokens.
    #[test]
    fn a_price_becomes_whole_millionths_of_a_dollar() {
        assert_eq!(
            price_of(Some("0.15"), "input_price").expect("0.15 is a price"),
            Some(150_000)
        );
        assert_eq!(
            price_of(Some("15"), "input_price").expect("15 is a price"),
            Some(15_000_000)
        );
        assert_eq!(
            price_of(Some("0.150000"), "input_price").expect("six decimals is a price"),
            Some(150_000)
        );
        assert_eq!(
            price_of(Some("0"), "input_price").expect("0 is a price"),
            Some(0)
        );
    }

    /// 812 tokens at the price of "0.15" cost 122 millionths.
    #[test]
    fn tokens_times_the_price_rounded_cost_122() {
        assert_eq!(cost_micros(812, 150_000), 122);
    }

    /// The price forms nothing pinned: `"1."` is accepted, as 1;
    /// `"01.5"` is accepted, as 1.5.
    #[test]
    fn a_price_of_one_dot_and_a_leading_zero_are_accepted() {
        assert_eq!(
            price_of(Some("1."), "input_price").expect("1. is a price"),
            Some(1_000_000),
            "\"1.\" is 1 dollar"
        );
        assert_eq!(
            price_of(Some("01.5"), "input_price").expect("01.5 is a price"),
            Some(1_500_000),
            "\"01.5\" is 1.5 dollars"
        );
    }

    /// `cost_micros` at its limit does not overflow: the product and
    /// the rounding are saturated, and a number comes out.
    #[test]
    fn the_cost_at_its_limit_does_not_overflow() {
        assert_eq!(
            cost_micros(u64::MAX, u64::MAX),
            u64::MAX / 1_000_000,
            "saturated, then divided"
        );
    }

    /// More than six decimals, and a negative price, are errors that
    /// name the key.
    #[test]
    fn a_price_with_more_than_six_decimals_or_a_negative_one_is_an_error() {
        let error =
            price_of(Some("0.1500001"), "input_price").expect_err("seven decimals is an error");
        let shown = error.to_string();
        assert!(shown.contains("input_price"), "names the key: {shown}");
        assert!(shown.contains("six decimals"), "says why: {shown}");

        let error =
            price_of(Some("-0.15"), "output_price").expect_err("a negative price is an error");
        let shown = error.to_string();
        assert!(shown.contains("output_price"), "names the key: {shown}");
        assert!(shown.contains("negative"), "says why: {shown}");

        let error = price_of(Some("half"), "input_price").expect_err("not a number is an error");
        let shown = error.to_string();
        assert!(shown.contains("input_price"), "names the key: {shown}");
        assert!(shown.contains("not a number"), "says why: {shown}");
    }

    /// `[[mcp.servers]]`, a table for a part this build does not have,
    /// is ignored with one line to carry to standard error.
    #[cfg(not(feature = "mcp"))]
    #[test]
    fn an_mcp_table_is_ignored_with_one_line() {
        let text = "model = \"qwen3:8b\"\n\n[[mcp.servers]]\ncommand = [\"a-server\"]\n";
        let (file, warnings) = parse_settings(text).expect("the mcp table is ignored");
        assert_eq!(file.model.as_deref(), Some("qwen3:8b"), "the rest is read");
        let warning = warnings.first().expect("one line for the mcp table");
        assert_eq!(warnings.len(), 1, "one line: {warnings:?}");
        assert!(
            warning.contains("mcp"),
            "the line names the part: {warning}"
        );
    }

    /// With the `mcp` feature on, the table is known and gives no
    /// warning: the mcp crate reads it where the hooks are read.
    #[cfg(feature = "mcp")]
    #[test]
    fn an_mcp_table_gives_no_warning() {
        let text = "model = \"qwen3:8b\"\n\n[[mcp.servers]]\ncommand = [\"a-server\"]\n";
        let (file, warnings) = parse_settings(text).expect("the mcp table is known in this build");
        assert_eq!(file.model.as_deref(), Some("qwen3:8b"), "the rest is read");
        assert!(
            warnings.iter().all(|line| !line.contains("mcp")),
            "no line about the mcp table: {warnings:?}"
        );
    }

    /// `[[rules]]` and `[secrets]` are not this build's keys, but they
    /// are known: the file parses, and their parts are left to their own
    /// crate, which reads them out of the same text.
    #[test]
    fn the_rules_and_secrets_are_left_to_their_own_crate() {
        let text = r#"
model = "qwen3:8b"

[secrets]
env = ["GITHUB_TOKEN"]

[[rules]]
tool = "shell"
command = "cargo test*"
decision = "allow"
"#;
        let (file, warnings) = parse_settings(text).expect("the parts of policy are known keys");
        assert_eq!(file.model.as_deref(), Some("qwen3:8b"));
        assert!(warnings.is_empty());
    }

    /// A `rules` key in the wrong shape is not refused here: the key is
    /// held in any shape, the way `hooks` and `api_key` are, so the
    /// policy crate reads the text and its own words answer a file like
    /// this.
    #[test]
    fn a_rules_key_in_any_shape_is_left_to_the_policy_crate() {
        let (file, warnings) = parse_settings("rules = 3\n")
            .expect("the shape of `rules` is the policy crate's to judge");
        assert_eq!(file.model, None, "nothing is read out of the rest");
        assert!(warnings.is_empty(), "no line is written: {warnings:?}");
    }

    /// A line that is not valid TOML is an error.
    #[test]
    fn a_line_that_is_not_valid_toml_is_an_error() {
        let error = parse_settings("model = ").expect_err("a broken line is an error");
        assert!(matches!(error, SettingsError::Toml(_)));
    }

    /// A parse error says where and why, and shows no line of the file:
    /// the wrong-typed value of `max_turns` is in the reason, and it is
    /// on the file's line too, and neither is shown. A slip on a line
    /// that holds a key must not print the line, to a terminal, a log
    /// or a client.
    #[test]
    fn a_parse_error_says_where_and_why_and_no_line_of_the_file() {
        let error = parse_settings("max_turns = \"FAKE-0123456789\"")
            .expect_err("a wrong type is an error");
        let shown = error.to_string();
        assert!(
            shown.contains("TOML parse error at line 1, column"),
            "the line and the column are named: {shown}"
        );
        assert!(
            shown.contains("invalid type"),
            "the reason is named: {shown}"
        );
        assert!(
            !shown.contains("FAKE-0123456789"),
            "the value is not shown, from the line or the reason: {shown}"
        );
        assert!(
            !shown.contains("max_turns ="),
            "the file's own line is not shown: {shown}"
        );
    }
}
