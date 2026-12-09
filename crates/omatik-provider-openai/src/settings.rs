//! The three settings and where each comes from.
//!
//! Each setting is resolved on its own, and the first source with a value
//! wins: the flag, then `OMATIK_*`, then `OPENAI_*`, then `omatik.toml`,
//! then the default. The environment is handed in as a lookup and is never
//! read inside this module.

use crate::ProviderError;

/// The default base url: a local Ollama.
const DEFAULT_BASE_URL: &str = "http://localhost:11434/v1";

/// What a flag and `omatik.toml` carry for one setting, before it is
/// resolved. The key takes no flag and no file source, so the key is not
/// resolved from this type.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingSources {
    /// What the flag carries: `--base-url` or `--model`. An empty value
    /// counts as no value.
    pub flag: Option<String>,
    /// What `omatik.toml` carries, read by the host and handed in. An
    /// empty value counts as no value.
    pub file: Option<String>,
}

/// The settings one provider talks with.
#[derive(Clone, PartialEq, Eq)]
pub struct Settings {
    /// Where the endpoint is, as the requests are built on it.
    pub base_url: String,
    /// The model to ask for. There is no default: without one there is no
    /// run.
    pub model: String,
    /// The key, from the environment only. When there is none, no
    /// `Authorization` header is sent: a local server needs none.
    pub api_key: Option<String>,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The key is never shown: a `Debug` of the settings must not carry
        // it, wherever the settings end up printed.
        f.debug_struct("Settings")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| "***"))
            .finish()
    }
}

impl Settings {
    /// Resolves the three settings, each on its own: the flag, then
    /// `OMATIK_*`, then `OPENAI_*`, then `omatik.toml`, then the default.
    /// The key comes from the environment alone.
    ///
    /// # Errors
    /// `ProviderError::Config` when no model is set anywhere, with how to
    /// set one, or when the base url that won is not `http` or `https`.
    pub fn resolve(
        base_url: &SettingSources,
        model: &SettingSources,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, ProviderError> {
        let env_base_url = env("OMATIK_BASE_URL");
        let env_base_url_openai = env("OPENAI_BASE_URL");
        let env_model = env("OMATIK_MODEL");
        let env_model_openai = env("OPENAI_MODEL");
        let api_key = non_empty(env("OMATIK_API_KEY")).or_else(|| non_empty(env("OPENAI_API_KEY")));

        let base_url = first_non_empty(&[
            base_url.flag.as_deref(),
            env_base_url.as_deref(),
            env_base_url_openai.as_deref(),
            base_url.file.as_deref(),
        ])
        .unwrap_or(DEFAULT_BASE_URL)
        .to_owned();
        if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            return Err(ProviderError::Config(format!(
                "the base url `{base_url}` is not http or https: set --base-url, \
                 OMATIK_BASE_URL (or OPENAI_BASE_URL), or base-url in omatik.toml"
            )));
        }

        let Some(model) = first_non_empty(&[
            model.flag.as_deref(),
            env_model.as_deref(),
            env_model_openai.as_deref(),
            model.file.as_deref(),
        ])
        .map(str::to_owned) else {
            return Err(ProviderError::Config(
                "no model is set: set --model, OMATIK_MODEL (or OPENAI_MODEL), \
                 or model in omatik.toml"
                    .to_owned(),
            ));
        };

        Ok(Self {
            base_url,
            model,
            api_key,
        })
    }
}

/// The first value that is there and not empty, or none.
fn first_non_empty<'a>(levels: &[Option<&'a str>]) -> Option<&'a str> {
    levels
        .iter()
        .flatten()
        .copied()
        .find(|value| !value.is_empty())
}

/// A value that is there and not empty, or none.
fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// One level of a setting: the flag, `OMATIK_*`, `OPENAI_*`, or
    /// `omatik.toml`. The default is the absence of all four.
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Level {
        Flag,
        OmatikEnv,
        OpenaiEnv,
        File,
    }

    /// The value each level of `base_url` carries.
    const BASE_URL_VALUES: &[(Level, &str)] = &[
        (Level::Flag, "http://flag-host:11434/v1"),
        (Level::OmatikEnv, "http://omatik-env:11434/v1"),
        (Level::OpenaiEnv, "http://openai-env:11434/v1"),
        (Level::File, "http://file-host:11434/v1"),
    ];

    /// The value each level of `model` carries.
    const MODEL_VALUES: &[(Level, &str)] = &[
        (Level::Flag, "flag-model"),
        (Level::OmatikEnv, "omatik-env-model"),
        (Level::OpenaiEnv, "openai-env-model"),
        (Level::File, "file-model"),
    ];

    /// Sources where the named levels carry a value, with the value the
    /// level holds in the tables above.
    fn sources(table: &[(Level, &str)], levels: &[Level]) -> SettingSources {
        SettingSources {
            flag: table
                .iter()
                .find(|(level, _)| levels.contains(level) && *level == Level::Flag)
                .map(|(_, value)| (*value).to_owned()),
            file: table
                .iter()
                .find(|(level, _)| levels.contains(level) && *level == Level::File)
                .map(|(_, value)| (*value).to_owned()),
        }
    }

    /// An environment where the named levels of one setting are set at the
    /// variables the levels name for that setting.
    fn env(
        table: &[(Level, &str)],
        levels: &[Level],
        setting: &str,
    ) -> impl Fn(&str) -> Option<String> {
        let mut map: HashMap<String, String> = HashMap::new();
        for (level, value) in table {
            if !levels.contains(level) {
                continue;
            }
            let name = match (setting, level) {
                ("base_url", Level::OmatikEnv) => "OMATIK_BASE_URL",
                ("base_url", Level::OpenaiEnv) => "OPENAI_BASE_URL",
                ("model", Level::OmatikEnv) => "OMATIK_MODEL",
                ("model", Level::OpenaiEnv) => "OPENAI_MODEL",
                _ => continue,
            };
            map.insert(name.to_owned(), (*value).to_owned());
        }
        move |name| map.get(name).cloned()
    }

    #[test]
    fn base_url_takes_the_first_level_that_carries_a_value() {
        let all = [Level::Flag, Level::OmatikEnv, Level::OpenaiEnv, Level::File];
        for skip in 0..=all.len() {
            let levels = &all[skip..];
            let resolved = Settings::resolve(
                &sources(BASE_URL_VALUES, levels),
                &sources(MODEL_VALUES, &[Level::Flag]),
                env(BASE_URL_VALUES, levels, "base_url"),
            )
            .unwrap_or_else(|error| panic!("base_url at level {skip} did not resolve: {error}"));
            let expected = if skip < BASE_URL_VALUES.len() {
                BASE_URL_VALUES[skip].1.to_owned()
            } else {
                // Every level is absent: the default stands.
                "http://localhost:11434/v1".to_owned()
            };
            assert_eq!(
                resolved.base_url, expected,
                "base_url skipped {skip} levels"
            );
        }
    }

    #[test]
    fn model_takes_the_first_level_that_carries_a_value() {
        let all = [Level::Flag, Level::OmatikEnv, Level::OpenaiEnv, Level::File];
        for skip in 0..all.len() {
            let levels = &all[skip..];
            let resolved = Settings::resolve(
                &sources(BASE_URL_VALUES, &[Level::Flag]),
                &sources(MODEL_VALUES, levels),
                env(MODEL_VALUES, levels, "model"),
            )
            .unwrap_or_else(|error| panic!("model at level {skip} did not resolve: {error}"));
            assert_eq!(
                resolved.model, MODEL_VALUES[skip].1,
                "model skipped {skip} levels"
            );
        }
    }

    #[test]
    fn a_flag_for_the_model_does_not_stop_the_file_from_supplying_the_base_url() {
        let resolved = Settings::resolve(
            &sources(BASE_URL_VALUES, &[Level::File]),
            &sources(MODEL_VALUES, &[Level::Flag]),
            env(&[], &[], "base_url"),
        )
        .expect("both settings resolve on their own");
        assert_eq!(resolved.base_url, "http://file-host:11434/v1");
        assert_eq!(resolved.model, "flag-model");
    }

    #[test]
    fn api_key_comes_from_the_environment_only() {
        let both = env_of(&[
            ("OMATIK_API_KEY", "omatik-key"),
            ("OPENAI_API_KEY", "openai-key"),
        ]);
        let resolved = Settings::resolve(
            &sources(BASE_URL_VALUES, &[Level::Flag]),
            &sources(MODEL_VALUES, &[Level::Flag]),
            both,
        )
        .expect("the settings resolve");
        assert_eq!(resolved.api_key.as_deref(), Some("omatik-key"));

        let openai_only = env_of(&[("OPENAI_API_KEY", "openai-key")]);
        let resolved = Settings::resolve(
            &sources(BASE_URL_VALUES, &[Level::Flag]),
            &sources(MODEL_VALUES, &[Level::Flag]),
            openai_only,
        )
        .expect("the settings resolve");
        assert_eq!(resolved.api_key.as_deref(), Some("openai-key"));

        // No variable, no flag, no file: there is no key. The `SettingSources`
        // carry values for the other two settings only, to show the key
        // ignores them.
        let none = env_of(&[]);
        let resolved = Settings::resolve(
            &sources(BASE_URL_VALUES, &[Level::Flag, Level::File]),
            &sources(MODEL_VALUES, &[Level::Flag, Level::File]),
            none,
        )
        .expect("the settings resolve");
        assert_eq!(resolved.api_key, None);
    }

    #[test]
    fn no_model_is_config_with_how_to_set_one() {
        let error = Settings::resolve(
            &sources(BASE_URL_VALUES, &[]),
            &sources(MODEL_VALUES, &[]),
            env_of(&[]),
        )
        .expect_err("no model anywhere is an error");
        let ProviderError::Config(message) = error else {
            panic!("no model read as {error:?}");
        };
        assert!(
            message.contains("--model"),
            "says how to set one: {message}"
        );
        assert!(
            message.contains("OMATIK_MODEL"),
            "names the variable: {message}"
        );
    }

    #[test]
    fn a_base_url_that_is_not_http_or_https_is_config() {
        let ftp_flag = SettingSources {
            flag: Some("ftp://host".to_owned()),
            file: None,
        };
        let error = Settings::resolve(
            &ftp_flag,
            &sources(MODEL_VALUES, &[Level::Flag]),
            env_of(&[]),
        )
        .expect_err("ftp over the flag is an error");
        assert!(
            matches!(error, ProviderError::Config(_)),
            "ftp over the flag read as {error:?}"
        );

        let ftp_file = SettingSources {
            flag: None,
            file: Some("ftp://host".to_owned()),
        };
        let error = Settings::resolve(
            &ftp_file,
            &sources(MODEL_VALUES, &[Level::Flag]),
            env_of(&[]),
        )
        .expect_err("ftp over the file is an error");
        assert!(
            matches!(error, ProviderError::Config(_)),
            "ftp over the file read as {error:?}"
        );
    }

    #[test]
    fn the_debug_of_the_settings_shows_the_key_as_three_stars() {
        let key = "a-made-up-key-word";
        let resolved = Settings::resolve(
            &sources(BASE_URL_VALUES, &[Level::Flag]),
            &sources(MODEL_VALUES, &[Level::Flag]),
            env_of(&[("OMATIK_API_KEY", key)]),
        )
        .expect("the settings resolve");
        let printed = format!("{resolved:?}");
        assert!(
            !printed.contains(key),
            "the key is nowhere in it: {printed}"
        );
        assert!(printed.contains("***"), "the key shows as ***: {printed}");

        // No error the crate hands back carries the key either: the
        // Config error names the settings that are missing or wrong.
        let error = Settings::resolve(
            &sources(BASE_URL_VALUES, &[Level::Flag]),
            &sources(MODEL_VALUES, &[]),
            env_of(&[("OMATIK_API_KEY", key)]),
        )
        .expect_err("no model anywhere is an error");
        let printed = error.to_string();
        assert!(
            !printed.contains(key),
            "the key is nowhere in it: {printed}"
        );
    }

    /// An empty value is no value: wherever one sits, the next place is
    /// read, and for the key the next variable is read.
    #[test]
    fn an_empty_value_is_no_value() {
        // An empty flag is passed over for the file.
        let empty_flag = SettingSources {
            flag: Some(String::new()),
            file: Some("http://file-host:11434/v1".to_owned()),
        };
        let resolved = Settings::resolve(
            &empty_flag,
            &sources(MODEL_VALUES, &[Level::Flag]),
            env_of(&[]),
        )
        .expect("the settings resolve");
        assert_eq!(
            resolved.base_url, "http://file-host:11434/v1",
            "an empty flag is no value"
        );

        // An empty `OMATIK_MODEL` is passed over for `OPENAI_MODEL`.
        let resolved = Settings::resolve(
            &sources(BASE_URL_VALUES, &[Level::Flag]),
            &sources(MODEL_VALUES, &[]),
            env_of(&[("OMATIK_MODEL", ""), ("OPENAI_MODEL", "openai-env-model")]),
        )
        .expect("the settings resolve");
        assert_eq!(
            resolved.model, "openai-env-model",
            "an empty OMATIK_MODEL is no value"
        );

        // An empty `OMATIK_API_KEY` is passed over for `OPENAI_API_KEY`,
        // and with both empty there is no key.
        let resolved = Settings::resolve(
            &sources(BASE_URL_VALUES, &[Level::Flag]),
            &sources(MODEL_VALUES, &[Level::Flag]),
            env_of(&[("OMATIK_API_KEY", ""), ("OPENAI_API_KEY", "openai-key")]),
        )
        .expect("the settings resolve");
        assert_eq!(
            resolved.api_key.as_deref(),
            Some("openai-key"),
            "an empty OMATIK_API_KEY is no key"
        );

        let resolved = Settings::resolve(
            &sources(BASE_URL_VALUES, &[Level::Flag]),
            &sources(MODEL_VALUES, &[Level::Flag]),
            env_of(&[("OMATIK_API_KEY", ""), ("OPENAI_API_KEY", "")]),
        )
        .expect("the settings resolve");
        assert_eq!(resolved.api_key, None, "two empty keys are no key");
    }

    /// An environment lookup from a plain table.
    fn env_of<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        let map: HashMap<&str, &str> = pairs.iter().copied().collect();
        move |name| map.get(name).map(|value| (*value).to_owned())
    }
}
