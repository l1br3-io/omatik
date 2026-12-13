//! The TOML shape of the two parts of `omatik.toml` this crate reads:
//! `[[rules]]` and `[secrets]`.
//!
//! Every other key at the top of the file belongs to another part of it
//! (`model`, `base_url` and the rest are `cli`'s) and is left alone; the
//! check for a key at the top that nobody knows is `cli`'s. A mistake in
//! a rule is an error that names the rule by its number, counting from
//! 1: a mistake is never a rule that is quietly skipped.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use serde::Deserialize;

/// What a reader of `omatik.toml` says for text that is not valid
/// TOML: the first line of the TOML reader's own display, which names
/// the line and the column, and the reason, with the line of the file
/// left out. The first line of the display is that header for every
/// error these readers see. A slip on a line that holds a key must not
/// print the line, to a terminal, a log or a client; and a reason of a
/// wrong type carries the value that was read, so the kind is kept and
/// the value is cut: an argument of a server may hold a token. The
/// other kinds of reason name a value where a value of its kind
/// belongs, and a key by its name; they stand.
///
/// The first copy of this function is this one. `crates/omatik/src/
/// settings.rs` calls it from here; `omatik-hooks` and `omatik-mcp`
/// carry their own, because neither may depend on this crate, and
/// `omatik-core` could not hold one copy without a dependency of its
/// own on the TOML reader.
pub fn not_valid_toml_message(error: &toml::de::Error) -> String {
    let whole = error.to_string();
    // The first line of the display is the header, `TOML parse error
    // at line L, column C`, for every error that carries a span and
    // its input; the readers of this workspace read a whole text, so
    // every error they hand back carries both. An error that carries
    // neither shows the message alone: taking the first line then
    // would give the message, and the message again. One such error
    // can be made by hand (serde's `custom`), and none is known to
    // come out of a reader here; the guard is there for one that does.
    match whole.lines().next() {
        Some(header) if header.starts_with("TOML parse error") => {
            format!("{header}: {}", without_value(error.message()))
        }
        // A message made by hand can end in a line break; a message of
        // a reader is one line, and ends in none.
        _ => without_value(whole.trim_end()),
    }
}

/// The reason of a TOML error, with the value of a wrong type or of a
/// value that is not one cut: `invalid type: integer \`3\`, expected a
/// sequence` and `invalid value: integer \`999...\`, expected u32` are
/// answered with the kind and the expectation, and no value. Any other
/// reason stands as the reader wrote it.
fn without_value(reason: &str) -> String {
    let cut = |kind: &str, rest: &str| {
        // The separator is the last ", expected": the value the reader
        // echoes sits before it, and what follows it holds no such
        // words.
        let Some(at) = rest.rfind(", expected") else {
            return format!("{kind}: {rest}");
        };
        // The kind is what stands before the value the reader quotes: a
        // kind that carries no quoted value (`sequence`, `unit value`)
        // stands whole.
        let kind_of_value = rest
            .get(..at)
            .unwrap_or(rest)
            .split(['`', '"'])
            .next()
            .unwrap_or_default()
            .trim_end();
        let expected = rest.get(at..).unwrap_or(rest);
        format!("{kind}: {kind_of_value}{expected}")
    };
    if let Some(rest) = reason.strip_prefix("invalid type: ") {
        cut("invalid type", rest)
    } else if let Some(rest) = reason.strip_prefix("invalid value: ") {
        cut("invalid value", rest)
    } else {
        reason.to_owned()
    }
}

/// What went wrong while reading the policy text.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PolicyError {
    /// The text is not valid TOML. The message names the line, the
    /// column and the reason, and shows no line of the file.
    #[error("omatik.toml is not valid TOML: {}", not_valid_toml_message(.0))]
    Toml(#[from] toml::de::Error),
    /// Rule `index`: the rule has no `tool`.
    #[error("rule {index}: the rule has no `tool`")]
    MissingTool {
        /// The rule's number, counting from 1.
        index: u32,
    },
    /// Rule `index`: `tool` is not a tool name.
    #[error("rule {index}: `tool` is not a name")]
    BadTool {
        /// The rule's number, counting from 1.
        index: u32,
    },
    /// Rule `index`: the rule has no `decision`.
    #[error("rule {index}: the rule has no `decision`")]
    MissingDecision {
        /// The rule's number, counting from 1.
        index: u32,
    },
    /// Rule `index`: the decision is none of the three words. The value
    /// the file wrote is held on the variant, for a caller that reads
    /// it, and is not in the message: a value a file wrote is not
    /// printed back.
    #[error("rule {index}: unknown decision: the decision is one of allow, ask and deny")]
    UnknownDecision {
        /// The rule's number, counting from 1.
        index: u32,
        /// The decision as the file wrote it.
        decision: String,
    },
    /// Rule `index`: the rule has a key this module does not know.
    #[error("rule {index}: unknown key `{key}`")]
    UnknownKey {
        /// The rule's number, counting from 1.
        index: u32,
        /// The key the rule carries.
        key: String,
    },
    /// Rule `index`: `key` does not hold pattern text.
    #[error("rule {index}: `{key}` is not a pattern")]
    BadPattern {
        /// The rule's number, counting from 1.
        index: u32,
        /// The field that does not hold pattern text.
        key: String,
    },
    /// Rule `index`: the tool runs no commands, so a `command` pattern
    /// on it can never match.
    #[error("rule {index}: a command pattern never matches `{tool}`, which runs no commands")]
    CommandOnFileTool {
        /// The rule's number, counting from 1.
        index: u32,
        /// The tool the rule names.
        tool: String,
    },
    /// Rule `index`: `shell` takes no `path` argument, so a `path`
    /// pattern on it can never match.
    #[error("rule {index}: a path pattern never matches `shell`")]
    PathOnShell {
        /// The rule's number, counting from 1.
        index: u32,
    },
    /// Rule `index`: `tool` is empty, and names nothing.
    #[error("rule {index}: `tool` is empty")]
    EmptyTool {
        /// The rule's number, counting from 1.
        index: u32,
    },
    /// Rule `index`: a `*` in the tool name stands anywhere but at the
    /// end, so the name can never be meant.
    #[error("rule {index}: a `*` in `{tool}` stands anywhere but at the end")]
    MidStarTool {
        /// The rule's number, counting from 1.
        index: u32,
        /// The tool name as the file wrote it.
        tool: String,
    },
    /// Rule `index`: the `{key}` pattern is empty, and can match
    /// nothing.
    #[error("rule {index}: the `{key}` pattern is empty")]
    EmptyPattern {
        /// The rule's number, counting from 1.
        index: u32,
        /// The field whose pattern is empty.
        key: String,
    },
}

/// The word a rule carries: what a call that matches it gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Decision {
    /// The call may run.
    Allow,
    /// Somebody must answer before the call runs.
    Ask,
    /// The call may not run.
    Deny,
}

/// One `[[rules]]` line of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rule {
    /// The tool's exact name, or a name ending in `*`.
    pub(crate) tool: String,
    /// The pattern on the call's `path` argument, or none.
    pub(crate) path: Option<String>,
    /// The pattern on the call's `command` argument, or none.
    pub(crate) command: Option<String>,
    /// What a call that matches this rule gets.
    pub(crate) decision: Decision,
}

/// The file's shape, as far as this crate reads it.
#[derive(Debug, Default, Deserialize)]
struct Document {
    /// The `[[rules]]` tables, in the order of the file.
    #[serde(default)]
    rules: Vec<toml::Table>,
    /// The `[secrets]` table, or none.
    #[serde(default)]
    secrets: Secrets,
}

/// The `[secrets]` table. It refuses keys it does not know.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Secrets {
    /// The variables a command must not see.
    #[serde(default)]
    env: Vec<String>,
}

/// A permission policy read from `omatik.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    rules: Vec<Rule>,
    secrets: Vec<String>,
    working_directory: String,
}

impl Default for Policy {
    /// The policy with no rules and no secrets: what a run gets when
    /// there is no file.
    fn default() -> Self {
        Self {
            rules: Vec::new(),
            secrets: Vec::new(),
            working_directory: String::from("."),
        }
    }
}

impl Policy {
    /// Reads a policy from the text of `omatik.toml`. A mistake in the
    /// text is an error, never a rule that is skipped.
    ///
    /// # Errors
    /// When the text is not valid TOML, or when a rule breaks one of
    /// this module's checks; the error names the rule by its number,
    /// counting from 1. A rule is refused when it has no `tool`, an
    /// empty `tool`, a `tool` with a `*` anywhere but at the end, an
    /// empty `path` or `command` pattern, a pattern that is not text,
    /// a `decision` that is missing or none of the three words, a key
    /// it does not know, or a pattern the named tool can never use. A
    /// rule that can match nothing is a mistake.
    pub fn parse(text: &str) -> Result<Self, PolicyError> {
        let document: Document = toml::from_str(text)?;
        let mut rules = Vec::with_capacity(document.rules.len());
        for (position, table) in document.rules.into_iter().enumerate() {
            rules.push(rule_from_table(table, rule_number(position))?);
        }
        Ok(Self {
            rules,
            secrets: document.secrets.env,
            working_directory: String::from("."),
        })
    }

    /// The run's working directory, for the `path` patterns: a call's
    /// `path` argument is judged joined onto it, with `.` and `..`
    /// resolved. The default is `.`, the directory the run starts in.
    /// A relative `path` argument is judged as an absolute path only
    /// when the host hands an absolute directory.
    pub fn with_working_directory(mut self, working_directory: impl Into<String>) -> Self {
        self.working_directory = working_directory.into();
        self
    }

    /// The names of the variables a command must not see. Whether one of
    /// them is set is not this crate's to know; an unset name is ignored
    /// later, by the `tools` crate.
    pub fn secrets(&self) -> &[String] {
        &self.secrets
    }

    /// The rules, in the order of the file. Crate-internal: `decide`
    /// reads them to judge a call.
    pub(crate) fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// The run's working directory, as the `path` arguments are joined
    /// onto it. Crate-internal: `decide` reads it to judge a call.
    pub(crate) fn working_directory(&self) -> &str {
        &self.working_directory
    }
}

/// The keys a rule may carry.
const RULE_KEYS: [&str; 4] = ["tool", "path", "command", "decision"];

/// The tools that run no commands: a `command` pattern on one of them
/// can never match.
const NO_COMMANDS: [&str; 3] = ["read_file", "write_file", "edit_file"];

/// A rule's number, counting from 1, as the errors spell it.
pub(crate) fn rule_number(position: usize) -> u32 {
    // A file with more rules than fit in 32 bits is beyond absurd; the
    // number of the last of them would be wrong, and the run is out of
    // memory long before.
    u32::try_from(position).map_or(u32::MAX, |position| position.saturating_add(1))
}

/// One rule table of the file, with its number for the errors.
fn rule_from_table(mut table: toml::Table, number: u32) -> Result<Rule, PolicyError> {
    for key in table.keys() {
        if !RULE_KEYS.contains(&key.as_str()) {
            return Err(PolicyError::UnknownKey {
                index: number,
                key: key.clone(),
            });
        }
    }
    let tool = match table.remove("tool") {
        None => return Err(PolicyError::MissingTool { index: number }),
        Some(value) => match value.as_str() {
            Some(tool) => tool.to_owned(),
            None => return Err(PolicyError::BadTool { index: number }),
        },
    };
    // A rule that can match nothing is a mistake, not a dead rule.
    if tool.is_empty() {
        return Err(PolicyError::EmptyTool { index: number });
    }
    // A `*` names every tool whose name starts with the part before it,
    // so a `*` anywhere but at the end can never be meant. A bare `*`
    // stays: it names every tool.
    let bare = tool.strip_suffix('*').unwrap_or(&tool);
    if bare.contains('*') {
        return Err(PolicyError::MidStarTool {
            index: number,
            tool,
        });
    }
    let path = pattern_from_table(&mut table, "path", number)?;
    let command = pattern_from_table(&mut table, "command", number)?;
    // An empty pattern matches almost nothing: a mistake.
    if path.as_deref().is_some_and(str::is_empty) {
        return Err(PolicyError::EmptyPattern {
            index: number,
            key: String::from("path"),
        });
    }
    if command.as_deref().is_some_and(str::is_empty) {
        return Err(PolicyError::EmptyPattern {
            index: number,
            key: String::from("command"),
        });
    }
    let decision = match table.remove("decision") {
        None => return Err(PolicyError::MissingDecision { index: number }),
        Some(value) => {
            let word = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            match word.as_str() {
                "allow" => Decision::Allow,
                "ask" => Decision::Ask,
                "deny" => Decision::Deny,
                _ => {
                    return Err(PolicyError::UnknownDecision {
                        index: number,
                        decision: word,
                    });
                }
            }
        }
    };
    // The patterns that can never match are mistakes, not dead rules.
    if command.is_some() && NO_COMMANDS.contains(&tool.as_str()) {
        return Err(PolicyError::CommandOnFileTool {
            index: number,
            tool,
        });
    }
    if path.is_some() && tool == "shell" {
        return Err(PolicyError::PathOnShell { index: number });
    }
    Ok(Rule {
        tool,
        path,
        command,
        decision,
    })
}

/// One pattern field of a rule, or none when the rule does not narrow by
/// it.
fn pattern_from_table(
    table: &mut toml::Table,
    key: &str,
    number: u32,
) -> Result<Option<String>, PolicyError> {
    match table.remove(key) {
        None => Ok(None),
        Some(value) => match value.as_str() {
            Some(text) => Ok(Some(text.to_owned())),
            None => Err(PolicyError::BadPattern {
                index: number,
                key: key.to_owned(),
            }),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{Policy, PolicyError};

    /// A parse error says where and why, and shows no line of the file:
    /// the wrong-typed value of `rules` is in the reason, and it is on
    /// the file's line too, and neither is shown. A slip on a line that
    /// holds a key must not print the line, to a terminal, a log or a
    /// client.
    #[test]
    fn a_parse_error_says_where_and_why_and_no_line_of_the_file() {
        let error = Policy::parse("rules = \"FAKE-0123456789\"")
            .expect_err("a wrong-typed key is an error");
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
            !shown.contains("rules ="),
            "the file's own line is not shown: {shown}"
        );
    }

    /// An unknown decision is named by its rule's number and by the
    /// words a decision takes, and the value the file wrote is not
    /// repeated: a value a file wrote is not printed back.
    #[test]
    fn an_unknown_decision_names_the_accepted_words_and_not_the_value() {
        let error = Policy::parse(&format!(
            "{THREE_RULES}[[rules]]\ntool = \"shell\"\ndecision = \"FAKE-0123456789\""
        ))
        .expect_err("a decision that is none of the three words is an error");
        let shown = error.to_string();
        assert!(
            shown.contains("rule 4"),
            "the rule is named by its number: {shown}"
        );
        assert!(
            shown.contains("allow") && shown.contains("ask") && shown.contains("deny"),
            "the accepted words are named: {shown}"
        );
        assert!(
            !shown.contains("FAKE-0123456789"),
            "the value the file wrote is not repeated: {shown}"
        );
    }

    /// An error that carries no span and no input shows the message
    /// alone, with no header: such an error is given once, and the
    /// value of a wrong type is cut in it all the same. The reader of
    /// this workspace always answers with a header, for it reads a
    /// whole text; the error here is one made by hand, the way serde's
    /// `custom` makes one.
    #[test]
    fn an_error_without_a_span_is_not_doubled() {
        use serde::de::Error as _;
        let error = toml::de::Error::custom(
            "invalid type: string \"FAKE-0123456789\", expected a sequence",
        );
        let shown = super::not_valid_toml_message(&error);
        assert_eq!(
            shown, "invalid type: string, expected a sequence",
            "the message once, with the value cut: {shown}"
        );
    }

    /// An `invalid value` reason is cut of its value too: the kind and
    /// the expectation are named, the digits are not. The reader of
    /// this workspace cannot hand back an `invalid value` reason (its
    /// fields are containers and text), so the error here is one made
    /// by hand, the way serde's `custom` makes one.
    #[test]
    fn an_invalid_value_reason_is_cut_of_its_value_too() {
        use serde::de::Error as _;
        let error =
            toml::de::Error::custom("invalid value: integer `99999999999999999`, expected u32");
        let shown = super::not_valid_toml_message(&error);
        assert!(
            shown.contains("invalid value") && shown.contains("expected u32"),
            "the kind and the expectation are named: {shown}"
        );
        assert!(
            !shown.contains("99999999999999999"),
            "the value is not shown: {shown}"
        );
    }

    /// The head of a file with three good rules; every break test
    /// appends the rule under test as the fourth.
    const THREE_RULES: &str = "\
[[rules]]
tool = \"read_file\"
path = \"**\"
decision = \"allow\"

[[rules]]
tool = \"shell\"
command = \"cargo *\"
decision = \"allow\"

[[rules]]
tool = \"mcp__github__*\"
decision = \"ask\"

";

    #[test]
    fn every_way_to_break_a_rule_names_the_rule_by_number() {
        let broken: &[(&str, &str)] = &[
            // The decision is none of the three words.
            ("tool = \"shell\"\ndecision = \"maybe\"", "rule 4"),
            // A key the rule does not know.
            (
                "tool = \"shell\"\nwhen = \"later\"\ndecision = \"allow\"",
                "rule 4",
            ),
            // `tool` missing, and `tool` that is not a name.
            ("decision = \"allow\"", "rule 4"),
            ("tool = 3\ndecision = \"allow\"", "rule 4"),
            // The patterns that can never match.
            (
                "tool = \"read_file\"\ncommand = \"x\"\ndecision = \"allow\"",
                "rule 4",
            ),
            (
                "tool = \"shell\"\npath = \"**\"\ndecision = \"allow\"",
                "rule 4",
            ),
            // A field that is not text where text belongs.
            ("tool = \"shell\"\ndecision = 7", "rule 4"),
            ("tool = \"shell\"\npath = 3\ndecision = \"allow\"", "rule 4"),
        ];
        for &(fourth, words) in broken {
            let text = format!("{THREE_RULES}[[rules]]\n{fourth}");
            let error = Policy::parse(&text).unwrap_err();
            assert!(
                error.to_string().contains(words),
                "`{words}` missing from: {error}"
            );
        }
    }

    #[test]
    fn a_rule_with_no_decision_is_an_error_that_names_the_rule() {
        let text = format!("{THREE_RULES}[[rules]]\ntool = \"shell\"");
        let error = Policy::parse(&text).unwrap_err();
        assert!(
            error.to_string().contains("rule 4"),
            "no `rule 4` in: {error}"
        );
    }

    #[test]
    fn an_empty_pattern_and_a_star_off_the_end_are_refused_with_the_rule_s_number() {
        let parse_fourth =
            |fourth: &str| Policy::parse(&format!("{THREE_RULES}[[rules]]\n{fourth}"));
        for fourth in [
            // A pattern that can match nothing is a mistake.
            "tool = \"read_file\"\npath = \"\"\ndecision = \"allow\"",
            // A `*` anywhere but at the end of a name can never be
            // meant.
            "tool = \"a*b\"\ndecision = \"deny\"",
            // An empty `tool` names nothing.
            "tool = \"\"\ndecision = \"deny\"",
        ] {
            let error = parse_fourth(fourth).expect_err("a mistake the file refuses");
            assert!(
                error.to_string().contains("rule 4"),
                "no `rule 4` in: {error}"
            );
        }
    }

    #[test]
    fn a_pattern_that_is_not_text_is_an_error_on_a_tool_that_takes_it() {
        let parse_fourth =
            |fourth: &str| Policy::parse(&format!("{THREE_RULES}[[rules]]\n{fourth}"));
        // A number where a `path` pattern belongs, on a tool that takes
        // a path. Under the old break this parsed as the empty pattern.
        let error =
            parse_fourth("tool = \"read_file\"\npath = 3\ndecision = \"allow\"").unwrap_err();
        assert!(matches!(
            error,
            PolicyError::BadPattern { index: 4, ref key } if key == "path"
        ));
        assert!(
            error.to_string().contains("rule 4") && error.to_string().contains("`path`"),
            "no `rule 4` or `path` in: {error}"
        );
        // The same for `command` on `shell`, whose command is text.
        let error =
            parse_fourth("tool = \"shell\"\ncommand = 3\ndecision = \"allow\"").unwrap_err();
        assert!(matches!(
            error,
            PolicyError::BadPattern { index: 4, ref key } if key == "command"
        ));
        // A list and a table are refused the same way.
        assert!(matches!(
            parse_fourth("tool = \"read_file\"\npath = [\"a.rs\"]\ndecision = \"allow\""),
            Err(PolicyError::BadPattern { index: 4, ref key }) if key == "path"
        ));
        assert!(matches!(
            parse_fourth("tool = \"read_file\"\npath = { deep = true }\ndecision = \"allow\""),
            Err(PolicyError::BadPattern { index: 4, ref key }) if key == "path"
        ));
    }

    #[test]
    fn the_spec_four_mistakes_are_each_their_own_variant() {
        let parse_fourth =
            |fourth: &str| Policy::parse(&format!("{THREE_RULES}[[rules]]\n{fourth}")).unwrap_err();
        // A decision that is none of the three words.
        assert!(matches!(
            parse_fourth("tool = \"shell\"\ndecision = \"maybe\""),
            PolicyError::UnknownDecision {
                index: 4,
                ref decision
            } if decision == "maybe"
        ));
        // A key the rule does not know.
        assert!(matches!(
            parse_fourth("tool = \"shell\"\nwhen = \"later\"\ndecision = \"allow\""),
            PolicyError::UnknownKey { index: 4, ref key } if key == "when"
        ));
        // A `tool` missing.
        assert!(matches!(
            parse_fourth("decision = \"allow\""),
            PolicyError::MissingTool { index: 4 }
        )); // A `command` pattern on a tool that runs no commands.
        assert!(matches!(
            parse_fourth("tool = \"read_file\"\ncommand = \"x\"\ndecision = \"allow\""),
            PolicyError::CommandOnFileTool { index: 4, ref tool } if tool == "read_file"
        ));
        // A `path` pattern on `shell`.
        assert!(matches!(
            parse_fourth("tool = \"shell\"\npath = \"**\"\ndecision = \"allow\""),
            PolicyError::PathOnShell { index: 4 }
        ));
    }

    #[test]
    fn the_refusals_are_each_their_own_variant() {
        let parse_fourth =
            |fourth: &str| Policy::parse(&format!("{THREE_RULES}[[rules]]\n{fourth}")).unwrap_err();
        // An empty pattern, on either field.
        assert!(matches!(
            parse_fourth("tool = \"read_file\"\npath = \"\"\ndecision = \"allow\""),
            PolicyError::EmptyPattern { index: 4, ref key } if key == "path"
        ));
        assert!(matches!(
            parse_fourth("tool = \"shell\"\ncommand = \"\"\ndecision = \"allow\""),
            PolicyError::EmptyPattern { index: 4, ref key } if key == "command"
        ));
        // A `*` anywhere but at the end of a name.
        assert!(matches!(
            parse_fourth("tool = \"a*b\"\ndecision = \"deny\""),
            PolicyError::MidStarTool { index: 4, ref tool } if tool == "a*b"
        ));
        // An empty `tool`.
        assert!(matches!(
            parse_fourth("tool = \"\"\ndecision = \"deny\""),
            PolicyError::EmptyTool { index: 4 }
        ));
        // A name ending in a star stays, and so does the bare star
        // that names every tool.
        let policy = Policy::parse("[[rules]]\ntool = \"mcp__github__*\"\ndecision = \"ask\"\n\n[[rules]]\ntool = \"*\"\ndecision = \"deny\"").expect("a good file");
        assert_eq!(policy.rules().len(), 2);
    }

    #[test]
    fn text_that_is_not_toml_is_an_error() {
        let error = Policy::parse("[[rules").unwrap_err();
        assert!(matches!(error, PolicyError::Toml(_)));
        // The page promises the line and the column, and the message
        // has them, with the numbers.
        let words = error.to_string();
        assert!(
            words.contains("line 1") && words.contains("column 8"),
            "no line and column in: {words}"
        );
    }

    #[test]
    fn a_rule_for_a_tool_that_does_not_exist_is_accepted() {
        let text = "[[rules]]\ntool = \"mcp__no-server__pulls\"\ndecision = \"deny\"";
        let policy = Policy::parse(text).expect("a rule for a tool that is not started");
        let rule = policy.rules().first().expect("one rule");
        assert_eq!(rule.tool, "mcp__no-server__pulls");
    }

    #[test]
    fn a_name_ending_in_a_star_is_accepted() {
        let policy = Policy::parse(THREE_RULES).expect("a good file");
        assert_eq!(policy.rules().len(), 3);
        let rule = policy.rules().get(2).expect("the third rule");
        assert_eq!(rule.tool, "mcp__github__*");
    }

    #[test]
    fn the_secrets_list_is_taken_from_the_same_file() {
        let text = "\
[[rules]]
tool = \"shell\"
decision = \"ask\"

[secrets]
env = [\"GITHUB_TOKEN\", \"NOT_SET_TOKEN\"]
";
        let policy = Policy::parse(text).expect("a good file");
        assert_eq!(
            policy.secrets(),
            &["GITHUB_TOKEN".to_owned(), "NOT_SET_TOKEN".to_owned()]
        );
        // An empty env is fine, and so is a name that is not set.
        let empty = Policy::parse("[secrets]\nenv = []").expect("an empty env");
        assert!(empty.secrets().is_empty());
    }

    #[test]
    fn an_unknown_key_in_secrets_is_an_error() {
        let text = "[secrets]\nenv = []\nfiles = [\"/etc/passwd\"]";
        let error = Policy::parse(text).unwrap_err();
        // The error is TOML's own, and it names the key it refuses, so
        // the reader can find the line.
        assert!(matches!(error, PolicyError::Toml(_)));
        assert!(
            error.to_string().contains("files"),
            "no `files` in: {error}"
        );
        // The key is named by its line and column: line 3, column 1.
        let words = error.to_string();
        assert!(
            words.contains("line 3") && words.contains("column 1"),
            "no line and column in: {words}"
        );
    }

    #[test]
    fn the_other_keys_of_the_file_are_left_alone() {
        let text = "\
model = \"qwen3\"
base_url = \"http://localhost:11434/v1\"

[[rules]]
tool = \"shell\"
decision = \"ask\"
";
        let policy = Policy::parse(text).expect("rules beside the other settings");
        assert_eq!(policy.rules().len(), 1);
        assert!(policy.secrets().is_empty());
    }

    #[test]
    fn parsing_the_same_text_twice_gives_the_same_policy() {
        assert_eq!(
            Policy::parse(THREE_RULES).unwrap(),
            Policy::parse(THREE_RULES).unwrap()
        );
    }
}
