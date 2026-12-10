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
///
/// The fields are private to the crate: `resolve` is the only way to
/// make a `Settings`, so every one has passed the checks — a base url
/// that is `http` or `https`, no password in it, and a key that goes
/// nowhere but over `https` or to this machine. A `Settings` built by
/// hand would go around all of that, and its `Debug` would print the
/// base url, on which a connect error builds the address it prints.
#[derive(Clone, PartialEq, Eq)]
pub struct Settings {
    /// Where the endpoint is, as the requests are built on it.
    pub(crate) base_url: String,
    /// The model to ask for. There is no default: without one there is no
    /// run.
    pub(crate) model: String,
    /// The key, from the environment only. When there is none, no
    /// `Authorization` header is sent: a local server needs none.
    pub(crate) api_key: Option<String>,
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
    /// set one, when the base url that won is not `http` or `https`, when
    /// the base url carries a password in its user information, or
    /// percent escapes there that cannot be read, or when a key is set
    /// and the base url is plain `http` to a host that is not this
    /// machine.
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
        // A password in the base url is refused, plainly written or
        // behind percent escapes, and so is a user information whose
        // escapes cannot be read: the key belongs in the environment, and
        // what cannot be read cannot be trusted. Judged first, so no
        // error of this module can print any part of such a url, whatever
        // the scheme.
        if refused_user_information(&base_url) {
            return Err(ProviderError::Config(
                "the base url carries a password in it, or user information \
                 whose percent escapes cannot be read, which is refused: \
                 the key belongs in OMATIK_API_KEY or OPENAI_API_KEY, \
                 not in the base url"
                    .to_owned(),
            ));
        }
        if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            return Err(ProviderError::Config(format!(
                "the base url `{base_url}` is not http or https: set --base-url, \
                 OMATIK_BASE_URL (or OPENAI_BASE_URL), or base-url in omatik.toml"
            )));
        }
        // A key does not go over plain http to another machine: it can be
        // read on the way. Judged once, here, before any request can be
        // built on these settings.
        if api_key.is_some() && base_url.starts_with("http://") {
            let host = host_of(&base_url);
            if host.is_none_or(|host| !is_this_machine(host)) {
                let where_to = match host {
                    Some(host) => {
                        format!("the base url names the host `{host}`, which is not this machine")
                    }
                    None => "the base url does not name a host, so it is not known to be \
                         this machine"
                        .to_owned(),
                };
                return Err(ProviderError::Config(format!(
                    "a key does not go over plain http to another machine: {where_to}; \
                     use https, or a server on this machine (localhost, an address in \
                     127.x.x.x with each number written without a leading zero, ::1)"
                )));
            }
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

/// Whether the base url is refused for its user information: it carries
/// a password — a colon in the part before the last `@`, once the
/// percent escapes are undone — or it carries a malformed escape, whose
/// text cannot be known. The client reads the user information the same
/// way — everything before the last `@`, as `http` and ureq do — so this
/// is the password it would send. The rest of the url is left alone: a
/// user name alone is no password, a port after the host is not the
/// user, and a query is not the authority.
fn refused_user_information(url: &str) -> bool {
    match authority_of(url).rsplit_once('@') {
        Some((user_information, _)) => match unescaped(user_information) {
            Some(text) => text.contains(&b':'),
            None => true,
        },
        None => false,
    }
}

/// The percent escapes undone: `%41` is an `A`, `%3a` a colon. None when
/// an escape is malformed: a `%` not followed by two hexadecimal digits.
/// Each escape stands for one byte, and the text is judged for a colon,
/// so a byte over the ASCII range is carried as its own value.
fn unescaped(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('%') {
        bytes.extend_from_slice(&rest.as_bytes()[..at]);
        let digits = rest.get(at + 1..at + 3)?;
        let high = (digits.as_bytes()[0] as char).to_digit(16)?;
        let low = (digits.as_bytes()[1] as char).to_digit(16)?;
        bytes.push((high * 16 + low) as u8);
        rest = &rest[at + 3..];
    }
    bytes.extend_from_slice(rest.as_bytes());
    Some(bytes)
}

/// The host of a base url: between `://` and the first `/`, `?` or `#`,
/// without a user name or a password before it and without its port.
/// None when the url does not name one.
fn host_of(url: &str) -> Option<&str> {
    let authority = authority_of(url);
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host_port)| host_port);
    if let Some(in_brackets) = host_port.strip_prefix('[') {
        // An IPv6 address, maybe with a port after the closing bracket.
        let host = in_brackets
            .split_once(']')
            .map_or(in_brackets, |(host, _)| host);
        return (!host.is_empty()).then_some(host);
    }
    let host = host_port.split(':').next().unwrap_or(host_port);
    (!host.is_empty()).then_some(host)
}

/// The authority of a url: after its scheme end, before the first `/`,
/// `?` or `#`. A url with no scheme end is all authority, so a url in
/// any shape is judged the same way.
fn authority_of(url: &str) -> &str {
    let rest = match url.split_once("://") {
        Some((_, rest)) => rest,
        None => url,
    };
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}

/// Whether a host is this machine: `localhost` in any letter case, an
/// address in `127.x.x.x`, or `::1`.
fn is_this_machine(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host == "::1" || is_loopback_ipv4(host)
}

/// Whether a host is an IPv4 address in `127.x.x.x`: the first octet
/// written `127` and the three after it decimal numbers from zero to
/// 255 written without a leading zero — `0` on its own, or a digit from
/// 1 to 9 and at most two digits after it — so a name that merely
/// begins with `127.` is not waved through, and every spelling taken
/// here is read as `127.x.x.x` by every reader of addresses, whatever
/// it does with octal and hex. A leading zero is not taken: one reader
/// of addresses reads `127.0.0.08` as no address at all, and a host
/// that is no address is looked up as a name. No sign is taken: a
/// reader of addresses refuses `+1`, so a host that carries one is a
/// name.
fn is_loopback_ipv4(host: &str) -> bool {
    let octets: Vec<&str> = host.split('.').collect();
    octets.len() == 4
        && octets[0] == "127"
        && octets.iter().skip(1).all(|octet| {
            if *octet == "0" {
                return true;
            }
            (1..=3).contains(&octet.len())
                && octet.bytes().all(|byte| byte.is_ascii_digit())
                && !octet.starts_with('0')
                && octet.parse::<u8>().is_ok()
        })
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

    /// The value each level of `base_url` carries. Over https: a test
    /// that also sets a key is not about the key-over-plain-http rule,
    /// and its base url should not trip it.
    const BASE_URL_VALUES: &[(Level, &str)] = &[
        (Level::Flag, "https://flag-host:11434/v1"),
        (Level::OmatikEnv, "https://omatik-env:11434/v1"),
        (Level::OpenaiEnv, "https://openai-env:11434/v1"),
        (Level::File, "https://file-host:11434/v1"),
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
        assert_eq!(resolved.base_url, "https://file-host:11434/v1");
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

        // A scheme written in upper case is refused by the scheme check,
        // with a key set too: it never reaches the plain-http rule,
        // which looks for lower-case `http://`.
        let upper = SettingSources {
            flag: Some("HTTP://127.0.0.1:11434/v1".to_owned()),
            file: None,
        };
        let error = Settings::resolve(
            &upper,
            &sources(MODEL_VALUES, &[Level::Flag]),
            env_of(&[("OMATIK_API_KEY", "a-made-up-key-word")]),
        )
        .expect_err("an upper-case scheme is refused");
        let ProviderError::Config(message) = error else {
            panic!("an upper-case scheme read as {error:?}");
        };
        assert!(
            message.contains("is not http or https"),
            "the scheme check refuses it: {message}"
        );
    }

    /// With a key set, a plain http base url to another machine is
    /// refused: `localhost` in any letter case, `127.x.x.x` and `[::1]`
    /// are this machine; over `https`, or with no key, nothing is
    /// refused. A url that names no host is refused: it is not known to
    /// be this machine.
    #[test]
    fn a_key_over_plain_http_is_refused_only_to_another_machine() {
        let with_key = |name: &str| match name {
            "OMATIK_API_KEY" => Some("a-made-up-key-word".to_owned()),
            _ => None,
        };
        let resolve_with = |base_url: &str| {
            Settings::resolve(
                &SettingSources {
                    flag: Some(base_url.to_owned()),
                    file: None,
                },
                &SettingSources {
                    flag: Some("test-model".to_owned()),
                    file: None,
                },
                with_key,
            )
        };

        // The hosts of this machine: not refused.
        for base_url in [
            "http://localhost:11434/v1",
            "http://LOCALHOST:11434/v1",
            "http://127.0.0.1:8080/v1",
            "http://127.9.9.9:8080/v1",
            "http://[::1]:11434/v1",
        ] {
            resolve_with(base_url)
                .unwrap_or_else(|error| panic!("this machine is not refused: {base_url}: {error}"));
        }

        // Another machine: `Config`, whatever the address looks like.
        // The words of the refusal are held here, where the refusal
        // stands: it names the rule, says what to do, names the hosts of
        // this machine, and never carries the key.
        for base_url in [
            "http://example.test:11434/v1",
            "http://0.0.0.0:11434/v1",
            "http://192.168.1.2:11434/v1",
            "http://my-host.local:11434/v1",
        ] {
            let error =
                resolve_with(base_url).expect_err("another machine over plain http is refused");
            assert!(
                matches!(error, ProviderError::Config(_)),
                "{base_url} read as {error:?}"
            );
            let ProviderError::Config(message) = &error else {
                unreachable!("the error is a Config, matched above")
            };
            assert!(
                message.contains("plain http"),
                "says a key does not go over plain http: {message}"
            );
            assert!(
                message.contains("another machine"),
                "names another machine: {message}"
            );
            assert!(message.contains("https"), "says to use https: {message}");
            assert!(
                message.contains("this machine"),
                "says a server on this machine is allowed: {message}"
            );
            assert!(
                message.contains(
                    "(localhost, an address in 127.x.x.x with each number written \
                     without a leading zero, ::1)"
                ),
                "names the hosts of this machine: {message}"
            );
            assert!(
                !message.contains("a-made-up-key-word"),
                "never carries the key: {message}"
            );
        }

        // A url that names no host is not known to be this machine.
        let error =
            resolve_with("http:///v1").expect_err("no host is not known to be this machine");
        assert!(
            matches!(error, ProviderError::Config(_)),
            "http:///v1 read as {error:?}"
        );

        // Over https the key is not on the wire in the open: not refused.
        resolve_with("https://example.test/v1")
            .unwrap_or_else(|error| panic!("https to another machine is not refused: {error}"));

        // With no key, plain http to another machine is not refused.
        Settings::resolve(
            &SettingSources {
                flag: Some("http://example.test/v1".to_owned()),
                file: None,
            },
            &SettingSources {
                flag: Some("test-model".to_owned()),
                file: None,
            },
            |_| None,
        )
        .unwrap_or_else(|error| panic!("no key, nothing is refused: {error}"));
    }

    /// What counts as this machine is held to the letter: a host that
    /// merely begins with `127`, or carries a form no IPv4 parser would
    /// read as an address in `127.x.x.x` — an octet with a leading zero
    /// among them, which one reader takes as an address and another as
    /// a name — is another machine, and an address in `127.x.x.x` with
    /// each octet written without a leading zero, with its port and in
    /// other octets, is this machine. `resolve` only: no request is
    /// made here.
    #[test]
    fn a_host_that_merely_looks_like_the_loopback_is_another_machine() {
        let resolve_with = |base_url: &str| {
            Settings::resolve(
                &SettingSources {
                    flag: Some(base_url.to_owned()),
                    file: None,
                },
                &SettingSources {
                    flag: Some("test-model".to_owned()),
                    file: None,
                },
                |name| match name {
                    "OMATIK_API_KEY" => Some("a-made-up-key-word".to_owned()),
                    _ => None,
                },
            )
        };

        for base_url in [
            "http://127.0.0.1./v1",
            "http://1270.0.0.1/v1",
            "http://127.0.0.256/v1",
            "http://127.0.0.1.5/v1",
            "http://127.0.0.+1/v1",
            "http://127.+0.+0.+1/v1",
            "http://127.0.0.01/v1",
            "http://127.0.0.08/v1",
            "http://127.0.0.09/v1",
            "http://127.00.0.1/v1",
        ] {
            let error = resolve_with(base_url)
                .expect_err("a host that is not the loopback address is another machine");
            assert!(
                matches!(error, ProviderError::Config(_)),
                "{base_url} read as {error:?}"
            );
        }

        // A leading zero is refused: the system's own reader takes
        // `127.0.0.01` as the address `127.0.0.1` but `127.0.0.08` as no
        // address at all, and a host that is no address is looked up as
        // a name, so where it goes is not known here. Written without a
        // leading zero, every reader of addresses reads `127.x.x.x`.
        for base_url in [
            "http://127.0.0.1:11434/v1",
            "http://127.1.2.3/v1",
            "http://127.0.0.0/v1",
            "http://127.255.255.255/v1",
        ] {
            resolve_with(base_url).unwrap_or_else(|error| {
                panic!("an address in 127.x.x.x is this machine: {base_url}: {error}")
            });
        }
    }

    /// A base url whose authority carries a password is refused: the key
    /// belongs in the environment, and no part of such a url comes out in
    /// the error — not the password, not the user name, not the host.
    /// Nothing is sent: the settings never resolve.
    #[test]
    fn a_base_url_with_a_password_is_refused_and_names_nothing_of_it() {
        let error = Settings::resolve(
            &SettingSources {
                flag: Some("http://someone:super-secret@plain.example/v1".to_owned()),
                file: None,
            },
            &SettingSources {
                flag: Some("test-model".to_owned()),
                file: None,
            },
            |_| None,
        )
        .expect_err("a password in the base url is refused");
        let ProviderError::Config(message) = error else {
            panic!("a password in the base url read as {error:?}");
        };
        assert!(message.contains("password"), "says so: {message}");
        assert!(
            message.contains("OMATIK_API_KEY") && message.contains("OPENAI_API_KEY"),
            "says where the key belongs: {message}"
        );
        for part in ["someone", "super-secret", "plain.example", "/v1", "http://"] {
            assert!(
                !message.contains(part),
                "no part of the url in it: {message}"
            );
        }
    }

    /// A password comes out through no error, whatever the scheme: a
    /// scheme that is not http or https is refused too, and prints no
    /// part of the url.
    #[test]
    fn a_base_url_with_a_password_and_a_scheme_that_is_not_http_prints_nothing_of_it() {
        let error = Settings::resolve(
            &SettingSources {
                flag: Some("ftp://someone:super-secret@plain.example/v1".to_owned()),
                file: None,
            },
            &SettingSources {
                flag: Some("test-model".to_owned()),
                file: None,
            },
            |_| None,
        )
        .expect_err("a password in the base url is refused");
        let ProviderError::Config(message) = error else {
            panic!("a password in the base url read as {error:?}");
        };
        for part in ["someone", "super-secret", "plain.example", "/v1", "ftp"] {
            assert!(
                !message.contains(part),
                "no part of the url in it: {message}"
            );
        }
    }

    /// A user name that is an email address, with a password after it: the
    /// authority holds two `@`, and the client reads the user information
    /// as everything before the last one, so the part after the colon of
    /// the email is a password. It is refused, and no part of the url
    /// comes out in the error.
    #[test]
    fn an_email_as_user_name_with_a_password_is_refused_and_names_nothing_of_it() {
        let error = Settings::resolve(
            &SettingSources {
                flag: Some("http://me@example.com:secret@proxy.example/v1".to_owned()),
                file: None,
            },
            &SettingSources {
                flag: Some("test-model".to_owned()),
                file: None,
            },
            |_| None,
        )
        .expect_err("a password behind the last @ is refused");
        let ProviderError::Config(message) = error else {
            panic!("a password in the base url read as {error:?}");
        };
        for part in ["me", "example.com", "secret", "proxy.example"] {
            assert!(
                !message.contains(part),
                "no part of the url in it: {message}"
            );
        }
    }

    /// A user name that is an email address, with no password after it:
    /// the authority holds two `@` and the part before the last one holds
    /// no colon, so there is no password and it is not refused. The host
    /// is read after the last `@` too, so with a key set over plain
    /// `http` the rule names that host, `proxy.example`, and not the
    /// domain of the email.
    #[test]
    fn an_email_as_user_name_without_a_password_resolves_and_its_host_is_after_the_last_at() {
        let resolve_with = |base_url: &str, key: Option<&str>| {
            let key = key.map(str::to_owned);
            Settings::resolve(
                &SettingSources {
                    flag: Some(base_url.to_owned()),
                    file: None,
                },
                &SettingSources {
                    flag: Some("test-model".to_owned()),
                    file: None,
                },
                move |name| match (name, key.as_deref()) {
                    ("OMATIK_API_KEY", Some(key)) => Some(key.to_owned()),
                    _ => None,
                },
            )
        };

        resolve_with("http://me@example.com@proxy.example/v1", None)
            .unwrap_or_else(|error| panic!("a user name with no password is not refused: {error}"));

        let error = resolve_with(
            "http://me@example.com@proxy.example/v1",
            Some("a-made-up-key-word"),
        )
        .expect_err("with a key, plain http to that host is refused");
        let ProviderError::Config(message) = error else {
            panic!("the key over plain http read as {error:?}");
        };
        assert!(
            message.contains("proxy.example"),
            "names the host after the last @: {message}"
        );
    }

    /// Any url whose authority holds two `@` with a colon before the last
    /// one carries a password: the client reads the user information as
    /// everything before the last `@`, whatever the shape of the url.
    #[test]
    fn two_at_signs_and_a_colon_before_the_last_one_is_refused_in_any_shape() {
        for base_url in [
            "https://me@example.com:secret@proxy.example/v1",
            "http://me@example.com:secret@proxy.example",
            "http://me@example.com:secret@proxy.example/v1?api-version=2024",
            "http://me@example.com:secret@proxy.example/v1#anchor",
            "madeup:b@first.test@second.test/v1",
        ] {
            let error = Settings::resolve(
                &SettingSources {
                    flag: Some(base_url.to_owned()),
                    file: None,
                },
                &SettingSources {
                    flag: Some("test-model".to_owned()),
                    file: None,
                },
                |_| None,
            )
            .expect_err("a password behind the last @ is refused");
            assert!(
                matches!(error, ProviderError::Config(_)),
                "{base_url} read as {error:?}"
            );
        }
    }

    /// A password written with percent escapes — `%3A` in upper case,
    /// `%3a` in lower — is a password too: the client sends the user
    /// information as it is written, and its colon is there once the
    /// escapes are undone. It is refused with a key and without, and the
    /// message names nothing of the url.
    #[test]
    fn a_password_written_with_an_escaped_colon_is_refused_and_names_nothing_of_it() {
        let resolve_with = |base_url: &str, key: Option<&str>| {
            let key = key.map(str::to_owned);
            Settings::resolve(
                &SettingSources {
                    flag: Some(base_url.to_owned()),
                    file: None,
                },
                &SettingSources {
                    flag: Some("test-model".to_owned()),
                    file: None,
                },
                move |name| match (name, key.as_deref()) {
                    ("OMATIK_API_KEY", Some(key)) => Some(key.to_owned()),
                    _ => None,
                },
            )
        };
        for base_url in [
            "http://someone%3Asecret@plain.example/v1",
            "http://someone%3asecret@plain.example/v1",
        ] {
            for key in [Some("a-made-up-key-word"), None] {
                let error = resolve_with(base_url, key)
                    .expect_err("a password in escapes is refused, with a key and without");
                let ProviderError::Config(message) = error else {
                    panic!("a password in escapes read as {error:?}");
                };
                for part in ["someone", "secret", "plain.example", "%3A", "%3a"] {
                    assert!(
                        !message.contains(part),
                        "no part of the url in it: {message}"
                    );
                }
            }
        }
    }

    /// A user information whose percent escapes are malformed — here
    /// `%2x`, a `%` followed by one hexadecimal digit and one that is
    /// not — says something that cannot be known, so it is refused the
    /// way a password is, with a key and without, and the message names
    /// nothing of the url.
    #[test]
    fn a_malformed_escape_before_the_last_at_is_refused_and_names_nothing_of_it() {
        let resolve_with = |base_url: &str, key: Option<&str>| {
            let key = key.map(str::to_owned);
            Settings::resolve(
                &SettingSources {
                    flag: Some(base_url.to_owned()),
                    file: None,
                },
                &SettingSources {
                    flag: Some("test-model".to_owned()),
                    file: None,
                },
                move |name| match (name, key.as_deref()) {
                    ("OMATIK_API_KEY", Some(key)) => Some(key.to_owned()),
                    _ => None,
                },
            )
        };
        for key in [Some("a-made-up-key-word"), None] {
            let error = resolve_with("http://user%2xsecret@plain.example/v1", key)
                .expect_err("an escape that cannot be read is refused");
            let ProviderError::Config(message) = error else {
                panic!("a malformed escape read as {error:?}");
            };
            assert!(
                message.contains("user information whose percent escapes cannot be read"),
                "says so: {message}"
            );
            for part in ["secret", "plain.example", "%2x", "/v1"] {
                assert!(
                    !message.contains(part),
                    "no part of the url in it: {message}"
                );
            }
        }
    }

    /// An escape that is not a colon — `%40` is an `@` — is no password:
    /// the user information unescapes to `me@box`, which holds no colon.
    /// Over `https` nothing is refused, with a key and without, and the
    /// host is read as it is written, after the last `@`: `host`.
    #[test]
    fn an_escape_that_is_not_a_colon_is_not_refused_and_the_host_is_after_the_last_at() {
        for key in [Some("a-made-up-key-word"), None] {
            let key = key.map(str::to_owned);
            let resolved = Settings::resolve(
                &SettingSources {
                    flag: Some("https://me%40box@host/v1".to_owned()),
                    file: None,
                },
                &SettingSources {
                    flag: Some("test-model".to_owned()),
                    file: None,
                },
                move |name| match (name, key.as_deref()) {
                    ("OMATIK_API_KEY", Some(key)) => Some(key.to_owned()),
                    _ => None,
                },
            )
            .expect("no password in it, with a key and without");
            assert_eq!(
                host_of(&resolved.base_url),
                Some("host"),
                "the host is the one after the last @"
            );
        }
    }

    /// The rest of the url is left alone: a user name with no password is
    /// not refused, a query on the url is not refused, and a query that
    /// carries a colon and an `@` is not read as a password.
    #[test]
    fn a_user_name_without_a_password_and_a_query_are_not_refused() {
        let resolve_with = |base_url: &str| {
            Settings::resolve(
                &SettingSources {
                    flag: Some(base_url.to_owned()),
                    file: None,
                },
                &SettingSources {
                    flag: Some("test-model".to_owned()),
                    file: None,
                },
                |_| None,
            )
        };
        resolve_with("http://user@plain.example/v1")
            .unwrap_or_else(|error| panic!("a user name alone is not refused: {error}"));
        resolve_with("http://plain.example/v1?api-version=2024")
            .unwrap_or_else(|error| panic!("a query is not refused: {error}"));
        resolve_with("http://plain.example/v1?redirect=user:pass@other").unwrap_or_else(|error| {
            panic!("a query with a colon and an @ is not refused: {error}")
        });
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
            file: Some("https://file-host:11434/v1".to_owned()),
        };
        let resolved = Settings::resolve(
            &empty_flag,
            &sources(MODEL_VALUES, &[Level::Flag]),
            env_of(&[]),
        )
        .expect("the settings resolve");
        assert_eq!(
            resolved.base_url, "https://file-host:11434/v1",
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
