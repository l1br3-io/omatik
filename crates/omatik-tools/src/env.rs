//! The environment a command is given.
//!
//! omatik's own environment, minus two kinds of variable: the one
//! omatik read the provider key from, and every variable named in
//! `[secrets] env` in `omatik.toml`. The environment is handed in and
//! what comes back is handed to the command: nothing here reads the
//! process environment, and neither do the tests.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

/// The environment a command is given: the one handed in, minus the
/// key variable and every variable named in the secrets list.
///
/// `assemble()` in the binary calls this once with omatik's own
/// environment and hands what comes back to the tools, to `hooks` and
/// to `mcp`, so every child process sees the same environment, and
/// neither crate depends on this one.
pub fn command_environment(
    env: impl IntoIterator<Item = (String, String)>,
    key_variable: &str,
    secret_variables: &[String],
) -> Vec<(String, String)> {
    env.into_iter()
        .filter(|(name, _)| {
            name != key_variable && !secret_variables.iter().any(|secret| secret == name)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The key variable and a listed variable are gone; an unlisted one
    /// is still there.
    #[test]
    fn the_key_variable_and_a_listed_one_are_gone() {
        let given = vec![
            ("OMATIK_API_KEY".to_owned(), "its value".to_owned()),
            ("MY_TOOL_VAR".to_owned(), "visible".to_owned()),
            ("LISTED_SECRET".to_owned(), "hidden".to_owned()),
        ];
        let given_env = command_environment(given, "OMATIK_API_KEY", &["LISTED_SECRET".to_owned()]);
        let names: Vec<&str> = given_env.iter().map(|(name, _)| name.as_str()).collect();
        assert!(
            !names.contains(&"OMATIK_API_KEY"),
            "the key variable is gone: {names:?}"
        );
        assert!(
            !names.contains(&"LISTED_SECRET"),
            "the listed variable is gone: {names:?}"
        );
        assert!(
            names.contains(&"MY_TOOL_VAR"),
            "the unlisted variable is still there: {names:?}"
        );
    }

    /// An empty list removes only the key variable.
    #[test]
    fn an_empty_list_removes_only_the_key_variable() {
        let given = vec![
            ("OMATIK_API_KEY".to_owned(), "its value".to_owned()),
            ("MY_TOOL_VAR".to_owned(), "visible".to_owned()),
        ];
        let given_env = command_environment(given, "OMATIK_API_KEY", &[]);
        let names: Vec<&str> = given_env.iter().map(|(name, _)| name.as_str()).collect();
        assert!(
            !names.contains(&"OMATIK_API_KEY"),
            "the key variable is gone: {names:?}"
        );
        assert!(
            names.contains(&"MY_TOOL_VAR"),
            "the unlisted variable is still there: {names:?}"
        );
    }
}
