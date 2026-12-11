//! How one call is judged: the rules that name its tool are candidates,
//! the strictest of the ones that match wins, and with no match the
//! default applies (P12): a read-only tool is allowed, every other tool
//! asks.
//!
//! A rule with a `path` pattern is judged twice: once on the path as
//! the call gives it, and once on the real path behind links, when that
//! can be read. The stricter of the two decisions applies, the default
//! counting as the decision it makes: so a link to a denied place is
//! denied, and an allow written for the link does not cover what is
//! behind it.
//!
//! The answer carries the number of the rule that decided, or the word
//! `default`. When no rule matched, the core's built-in default makes
//! the same call, so the trait hands it none and lets the core spell
//! the answer.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use crate::file::{Decision as Word, Policy, Rule as PolicyRule, rule_number};
use crate::pattern::{Kind, matches};
use crate::simple::is_simple;
use omatik_core::adapter::{BoxFut, CallRequest, Decision};
use omatik_core::event::{AllowedBy, Rule};

impl Policy {
    /// What this policy says about the call. A `path` pattern is judged
    /// on the path as given and on the real path behind links, and the
    /// stricter decision applies. The default applies here: the answer
    /// is a `Decision` either way, carrying a rule's number or the word
    /// `default`.
    pub fn decide(&self, request: &CallRequest, read_only: bool) -> Decision {
        let texts = judged_path_texts(request, self.working_directory());
        self.decide_over_texts(request, read_only, &texts)
    }

    /// The decision over the texts the call's path may be judged on,
    /// one judgment each: `None` is a judgment with no path in it, and
    /// a rule narrowed by `path` cannot match one. The strictest of the
    /// judgments applies, the default counting as the decision it makes
    /// (P12); when two judgments are equally strict, the earlier text's
    /// answer stands.
    fn decide_over_texts(
        &self,
        request: &CallRequest,
        read_only: bool,
        path_texts: &[Option<String>],
    ) -> Decision {
        let mut decided: Option<Decision> = None;
        for text in path_texts {
            let one = self.decide_one_text(request, read_only, text.as_deref());
            if decided
                .as_ref()
                .is_none_or(|current| is_stricter(&one, current))
            {
                decided = Some(one);
            }
        }
        // A call is judged at least once: the texts are never empty,
        // and a call without a `path` argument is judged without one.
        decided.unwrap_or_else(|| self.decide_one_text(request, read_only, None))
    }

    /// The decision one text alone would get: the strictest of the
    /// rules that match the call with this text in the `path` slot, or
    /// the default (P12) when none does. A text that is none is a
    /// judgment with no path in it.
    fn decide_one_text(
        &self,
        request: &CallRequest,
        read_only: bool,
        path_text: Option<&str>,
    ) -> Decision {
        let mut matched: Option<(u32, Word)> = None;
        for (position, rule) in self.rules().iter().enumerate() {
            if !rule_matches(rule, request, path_text) {
                continue;
            }
            if matched.is_none_or(|(_, word)| rule.decision > word) {
                matched = Some((rule_number(position), rule.decision));
            }
        }
        match matched {
            Some((number, word)) => rule_answer(number, word),
            None => default_answer(read_only),
        }
    }
}

/// Whether `candidate` is stricter than `current`: `deny` beats `ask`,
/// and `ask` beats `allow`. Equally strict decisions leave the current
/// one standing, so the earlier text's answer wins a tie.
fn is_stricter(candidate: &Decision, current: &Decision) -> bool {
    match (candidate, current) {
        (Decision::Deny { .. }, Decision::Deny { .. }) => false,
        (Decision::Deny { .. }, _) => true,
        (Decision::Ask { .. }, Decision::Allow { .. }) => true,
        _ => false,
    }
}

/// The texts the call's path is judged on, one judgment each: `None`
/// when the judgment has no path in it. A call without a `path`
/// argument is judged once, without one. With a path, the first text
/// is the path joined onto the working directory with `.` and `..`
/// resolved on paper, and the second text is the real path behind
/// links, read from the path as the call gives it, when it can be read
/// and differs from the first.
fn judged_path_texts(request: &CallRequest, working_directory: &str) -> Vec<Option<String>> {
    let Some(path) = request
        .arguments
        .get("path")
        .and_then(|value| value.as_str())
    else {
        return vec![None];
    };
    let given = resolve_path(path, working_directory);
    let mut texts = vec![Some(given.clone())];
    if let Some(real) = real_path_text(path, working_directory)
        && real != given
    {
        texts.push(Some(real));
    }
    texts
}

/// The real path behind links of the call's path, when it can be read.
/// The path is taken as the call gives it, dots included: it is joined
/// onto the base and handed to the disk, so the disk follows a link
/// before any `..` is walked, and a link followed by `..` is judged by
/// where it leads.
///
/// The base is nothing for an absolute path, and the real path of the
/// working directory for a relative one: a working directory reached
/// through a link is judged by where the link leads, so the rules for
/// it are written under the real path, or under both spellings. A
/// text longer than 4,096 bytes cannot be opened — Linux stops at
/// 4,096 bytes and macOS at 1,024 — so the answer is `None` for one
/// at once, before any start. The longest start of the joined text
/// that the disk can read is found — `canonicalize` of the whole text,
/// then of the text without its last part, and so on, one lookup per
/// part, with no cap that gives up — and the real path is that start's
/// real path with the parts cut off joined on. When the disk cannot
/// read a start and that start is itself a link — seen with
/// `symlink_metadata`, which does not follow — the lookup follows the
/// link: the new text is the link's target when that is absolute, or
/// the link's folder with the target joined on when it is relative,
/// and the parts that were cut off are joined on after it, and the
/// same lookup runs on the new text, so a link behind a link is read
/// too. At most 40 links are followed — the kernel's own limit is
/// lower: 32 on macOS, 40 on Linux — and past that the answer is
/// `None`. The answer is `None` also when no start can be read at all,
/// or when the text is not valid as a path. A link whose target is not
/// UTF-8 is not followed: it is cut away like a name that is not
/// there, and the answer keeps the real path of the folder with the
/// link's own name. The lookup is a few calls of the system on a
/// local file system, and `decide` is synchronous: the cost, once per
/// call with a path, is accepted.
fn real_path_text(path: &str, working_directory: &str) -> Option<String> {
    // An absolute path joins onto nothing. A relative one is joined
    // onto the working directory as it really is; when that cannot be
    // read, onto the directory as given.
    let base = if path.starts_with('/') {
        String::new()
    } else {
        std::fs::canonicalize(working_directory)
            .ok()
            .and_then(|real| real.to_str().map(str::to_owned))
            .unwrap_or_else(|| String::from(working_directory))
    };
    // The path as the call gives it, dots included. It is never
    // resolved on paper: the disk walks it, link by link.
    let mut joined = if path.starts_with('/') {
        String::from(path)
    } else {
        format!("{base}/{path}")
    };
    // A text that holds a NUL is not valid as a path.
    if joined.contains('\0') {
        return None;
    }
    // A text longer than 4,096 bytes cannot be opened: Linux stops at
    // 4,096 bytes and macOS at 1,024. Nothing can land through one, so
    // a lookup of it is only time spent, and the call is judged once,
    // on the text as given.
    if joined.len() > 4_096 {
        return None;
    }
    // The longest start of the joined text the disk can read: the
    // whole text first, then the text without its last part, and so
    // on. Each failed lookup cuts one part, so there are never more
    // lookups than the text has parts, and nothing gives up early. A
    // start that is itself a link the disk cannot read is followed
    // instead of cut, and the lookup starts over on the new text.
    let mut end = joined.len();
    let mut links: usize = 0;
    loop {
        let text = joined
            .get(..end)
            .expect("a boundary at a slash is a character boundary");
        if let Some(real) = canonicalized(text) {
            // The parts cut off are joined on again.
            let rest = joined
                .get(end..)
                .expect("a boundary at a slash is a character boundary");
            return Some(format!("{real}{rest}"));
        }
        let rest = joined
            .get(end..)
            .expect("a boundary at a slash is a character boundary");
        // When the start is itself a link, the disk cannot read it
        // because its target is not there: follow the link, and run
        // the same lookup on the new text.
        if let Some(next) = followed_link(text, rest) {
            links = links.saturating_add(1);
            if links > 40 {
                return None;
            }
            joined = next;
            end = joined.len();
            continue;
        }
        end = match text.rfind('/') {
            // "/part" is cut to the root: the last start there is.
            Some(0) if end > 1 => 1,
            // "start/part" is cut to "start".
            Some(at) => at,
            // A bare name and the root cannot be cut shorter: no
            // start can be read at all.
            _ => return None,
        };
    }
}

/// The text to look up next when `text` cannot be read and is itself
/// a link, with `rest` the parts that were cut off after it: the
/// link's target when that is absolute, or the link's folder with the
/// target joined on when it is relative, and the parts cut off joined
/// on after. `None` when `text` is not a link, when its target cannot
/// be read, or when the target is not UTF-8.
fn followed_link(text: &str, rest: &str) -> Option<String> {
    let is_link = std::fs::symlink_metadata(text)
        .ok()?
        .file_type()
        .is_symlink();
    if !is_link {
        return None;
    }
    let target = std::fs::read_link(text).ok()?.to_str()?.to_owned();
    if target.starts_with('/') {
        return Some(format!("{target}{rest}"));
    }
    match text.rfind('/') {
        Some(at) => {
            let folder = text
                .get(..at)
                .expect("a boundary at a slash is a character boundary");
            Some(format!("{folder}/{target}{rest}"))
        }
        None => Some(format!("{target}{rest}")),
    }
}

/// The text of a path as it really is, or none when it cannot be read.
fn canonicalized(text: &str) -> Option<String> {
    std::fs::canonicalize(text)
        .ok()?
        .to_str()
        .map(str::to_owned)
}

/// Whether the rule names the call: its tool, and any pattern it
/// narrows by.
fn rule_matches(rule: &PolicyRule, request: &CallRequest, path_text: Option<&str>) -> bool {
    // The rule's tool names the call's tool, exactly or by its start.
    let named = match rule.tool.strip_suffix('*') {
        Some(start) => request.tool.starts_with(start),
        None => rule.tool == request.tool,
    };
    if !named {
        return false;
    }
    // A pattern narrows the rule; with neither, every call of the tool
    // matches.
    if let Some(pattern) = &rule.command
        && !command_argument_matches(pattern, request)
    {
        return false;
    }
    if let Some(pattern) = &rule.path {
        let Some(text) = path_text else {
            // The judgment has no path in it: a rule narrowed by
            // `path` cannot match.
            return false;
        };
        if !matches(pattern, text, Kind::Path) {
            return false;
        }
    }
    true
}

/// Whether the rule's `command` pattern names the call's command: only
/// a simple command can match, and its surrounding spaces do not count.
fn command_argument_matches(pattern: &str, request: &CallRequest) -> bool {
    let Some(command) = request
        .arguments
        .get("command")
        .and_then(|value| value.as_str())
    else {
        return false;
    };
    // The shell would split a command that is not simple; the pattern
    // never sees it, whatever the pattern says.
    if !is_simple(command) {
        return false;
    }
    matches(pattern, command.trim(), Kind::Command)
}

/// The call's path, joined onto the working directory, with `.` and
/// `..` resolved. The join and the dots are work on the text; the real
/// path behind links is `real_path_text`'s to read.
fn resolve_path(path: &str, working_directory: &str) -> String {
    // The join is absolute when either side is; the result keeps the
    // slash, so that a pattern written with one matches it.
    let absolute = path.starts_with('/') || working_directory.starts_with('/');
    let joined = if path.starts_with('/') {
        String::from(path)
    } else {
        format!("{working_directory}/{path}")
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|&last| last != "..") {
                    parts.pop();
                } else if !absolute {
                    // A `..` beyond the start of a relative path stays.
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    if absolute {
        format!("/{}", parts.join("/"))
    } else {
        parts.join("/")
    }
}

/// The answer of one rule: the call's decision, with the rule's number.
fn rule_answer(number: u32, word: Word) -> Decision {
    match word {
        Word::Allow => Decision::Allow {
            allowed_by: AllowedBy::Rule,
        },
        Word::Ask => Decision::Ask {
            rule: Rule::Number(number),
        },
        Word::Deny => Decision::Deny {
            reason: format!("denied by rule {number}"),
        },
    }
}

/// The default (P12): a read-only tool is allowed, every other tool
/// asks, and the answer says so.
fn default_answer(read_only: bool) -> Decision {
    if read_only {
        Decision::Allow {
            allowed_by: AllowedBy::Default,
        }
    } else {
        Decision::Ask {
            rule: Rule::Default,
        }
    }
}

/// The core's `Policy` slot: what a rule says about the call, or none
/// when no rule matched, so that the core's built-in default applies.
impl omatik_core::adapter::Policy for Policy {
    fn decide(&self, request: &CallRequest, read_only: bool) -> BoxFut<'static, Option<Decision>> {
        Box::pin(std::future::ready(match self.decide(request, read_only) {
            // No rule matched: the core makes the same call this crate
            // would, so the default is the core's to spell.
            Decision::Allow {
                allowed_by: AllowedBy::Default,
            }
            | Decision::Ask {
                rule: Rule::Default,
            } => None,
            decided => Some(decided),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;
    use omatik_core::adapter::Policy as CorePolicy;

    /// A call for a tool, with string arguments.
    fn call(tool: &str, arguments: &[(&str, &str)]) -> CallRequest {
        let mut map = serde_json::Map::new();
        for (key, value) in arguments {
            map.insert(
                (*key).to_owned(),
                serde_json::Value::String((*value).to_owned()),
            );
        }
        CallRequest {
            call: String::from("call-1"),
            tool: tool.to_owned(),
            arguments: map,
        }
    }

    /// A future the policy hands back is ready at once: one poll with a
    /// waker that does nothing is enough.
    fn ready<T>(future: impl std::future::Future<Output = T>) -> T {
        let mut future = std::pin::pin!(future);
        let waker = std::task::Waker::noop();
        let mut context = std::task::Context::from_waker(waker);
        match std::future::Future::poll(future.as_mut(), &mut context) {
            std::task::Poll::Ready(value) => value,
            std::task::Poll::Pending => panic!("the policy never waits"),
        }
    }

    #[test]
    fn one_rule_that_matches_decides() {
        let policy = Policy::parse(
            "[[rules]]\ntool = \"shell\"\ncommand = \"cargo *\"\ndecision = \"allow\"",
        )
        .expect("a good file");
        assert_eq!(
            policy.decide(&call("shell", &[("command", "cargo test")]), false),
            Decision::Allow {
                allowed_by: AllowedBy::Rule
            }
        );
        // The same call, denied instead.
        let policy = Policy::parse(
            "[[rules]]\ntool = \"shell\"\ncommand = \"cargo *\"\ndecision = \"deny\"",
        )
        .expect("a good file");
        assert_eq!(
            policy.decide(&call("shell", &[("command", "cargo test")]), false),
            Decision::Deny {
                reason: String::from("denied by rule 1")
            }
        );
    }

    #[test]
    fn a_rule_for_another_tool_does_not_match() {
        let policy =
            Policy::parse("[[rules]]\ntool = \"read_file\"\npath = \"**\"\ndecision = \"deny\"")
                .expect("a good file");
        // `write_file` is not named: the default applies.
        assert_eq!(
            policy.decide(&call("write_file", &[("path", "/etc/hosts")]), false),
            Decision::Ask {
                rule: Rule::Default
            }
        );
    }

    #[test]
    fn the_strictest_matching_rule_wins_whichever_comes_first() {
        // The deny is written after the broad allow.
        let policy = Policy::parse(
            "[[rules]]\ntool = \"shell\"\ndecision = \"allow\"\n\n[[rules]]\ntool = \"shell\"\ncommand = \"rm *\"\ndecision = \"deny\"",
        )
        .expect("a good file");
        assert_eq!(
            policy.decide(&call("shell", &[("command", "rm -rf tmp")]), false),
            Decision::Deny {
                reason: String::from("denied by rule 2")
            }
        );
        // The same two rules, the deny written first.
        let policy = Policy::parse(
            "[[rules]]\ntool = \"shell\"\ncommand = \"rm *\"\ndecision = \"deny\"\n\n[[rules]]\ntool = \"shell\"\ndecision = \"allow\"",
        )
        .expect("a good file");
        assert_eq!(
            policy.decide(&call("shell", &[("command", "rm -rf tmp")]), false),
            Decision::Deny {
                reason: String::from("denied by rule 1")
            }
        );
        // An ask beats an allow.
        let policy = Policy::parse(
            "[[rules]]\ntool = \"shell\"\ndecision = \"allow\"\n\n[[rules]]\ntool = \"shell\"\ncommand = \"git push*\"\ndecision = \"ask\"",
        )
        .expect("a good file");
        assert_eq!(
            policy.decide(
                &call("shell", &[("command", "git push origin main")]),
                false
            ),
            Decision::Ask {
                rule: Rule::Number(2)
            }
        );
    }

    #[test]
    fn with_no_rules_read_only_is_allowed_and_the_rest_asks() {
        // The default policy: what a run gets when there is no file.
        let policy = Policy::default();
        assert_eq!(
            policy.decide(&call("read_file", &[("path", "src/a.rs")]), true),
            Decision::Allow {
                allowed_by: AllowedBy::Default
            }
        );
        for tool in ["write_file", "edit_file", "shell"] {
            assert_eq!(
                policy.decide(&call(tool, &[]), false),
                Decision::Ask {
                    rule: Rule::Default
                },
                "`{tool}` asks by the default"
            );
        }
    }

    #[test]
    fn the_default_policy_is_the_policy_with_no_rules() {
        assert_eq!(
            Policy::default(),
            Policy::parse("").expect("the empty text")
        );
    }

    #[test]
    fn a_star_matches_every_tool_of_that_server() {
        let policy = Policy::parse("[[rules]]\ntool = \"mcp__github__*\"\ndecision = \"ask\"")
            .expect("a good file");
        for tool in ["mcp__github__pulls", "mcp__github__issues"] {
            assert_eq!(
                policy.decide(&call(tool, &[]), false),
                Decision::Ask {
                    rule: Rule::Number(1)
                },
                "`{tool}` is named by the star"
            );
        }
        // Another server is not named.
        assert_eq!(
            policy.decide(&call("mcp__gitlab__pulls", &[]), false),
            Decision::Ask {
                rule: Rule::Default
            }
        );
    }

    #[test]
    fn a_command_pattern_does_not_match_a_command_that_is_not_simple() {
        let policy =
            Policy::parse("[[rules]]\ntool = \"shell\"\ncommand = \"**\"\ndecision = \"allow\"")
                .expect("a good file");
        // Whatever the pattern, the shell would split this text.
        assert_eq!(
            policy.decide(
                &call("shell", &[("command", "git status; rm -rf /")]),
                false
            ),
            Decision::Ask {
                rule: Rule::Default
            }
        );
    }

    #[test]
    fn a_star_in_a_command_pattern_crosses_a_slash() {
        // A command text is not a list of folders: a deny written
        // `rm *` stops `rm /x` and `rm -rf /` too.
        let policy =
            Policy::parse("[[rules]]\ntool = \"shell\"\ncommand = \"rm *\"\ndecision = \"deny\"")
                .expect("a good file");
        for command in ["rm /x", "rm -rf /"] {
            assert_eq!(
                policy.decide(&call("shell", &[("command", command)]), false),
                Decision::Deny {
                    reason: String::from("denied by rule 1")
                },
                "`{command}` is denied by the rule"
            );
        }
    }

    #[test]
    fn a_path_pattern_ignores_case() {
        // On macOS the file system does not tell case apart: `.SSH/id_rsa`
        // is the file the rule denies.
        let policy = Policy::parse(
            "[[rules]]\ntool = \"read_file\"\npath = \".ssh/**\"\ndecision = \"deny\"",
        )
        .expect("a good file");
        assert_eq!(
            policy.decide(&call("read_file", &[("path", ".SSH/id_rsa")]), false),
            Decision::Deny {
                reason: String::from("denied by rule 1")
            }
        );
    }

    /// The two texts one call's path is judged on: as the call gives
    /// it, and the real path behind the link. Handed in, so no file
    /// system is needed.
    fn two_texts() -> [Option<String>; 2] {
        [
            Some(String::from("/wd/link/x")),
            Some(String::from("/wd/denied/x")),
        ]
    }

    #[test]
    fn a_path_rule_judges_the_real_path_behind_links_too() {
        let policy = Policy::parse(
            "[[rules]]\ntool = \"write_file\"\npath = \"**/denied/**\"\ndecision = \"deny\"",
        )
        .expect("a good file");
        // The link is in no deny rule, the file behind it is: the
        // stricter of the two judgments applies.
        assert_eq!(
            policy.decide_over_texts(
                &call("write_file", &[("path", "/wd/link/x")]),
                false,
                &two_texts()
            ),
            Decision::Deny {
                reason: String::from("denied by rule 1")
            }
        );
    }

    #[test]
    fn an_allow_written_for_a_link_does_not_cover_what_is_behind_it() {
        let policy = Policy::parse(
            "[[rules]]\ntool = \"write_file\"\npath = \"**/link/**\"\ndecision = \"allow\"",
        )
        .expect("a good file");
        // The real path is in no allow rule: the default asks, and
        // `ask` beats `allow`.
        assert_eq!(
            policy.decide_over_texts(
                &call("write_file", &[("path", "/wd/link/x")]),
                false,
                &two_texts()
            ),
            Decision::Ask {
                rule: Rule::Default
            }
        );
    }

    #[test]
    fn a_command_pattern_looks_at_the_command_with_its_spaces_removed() {
        let policy = Policy::parse(
            "[[rules]]\ntool = \"shell\"\ncommand = \"cargo test*\"\ndecision = \"allow\"",
        )
        .expect("a good file");
        assert_eq!(
            policy.decide(
                &call("shell", &[("command", "  cargo test --lib  ")]),
                false
            ),
            Decision::Allow {
                allowed_by: AllowedBy::Rule
            }
        );
        // A call without a command argument is not named by the pattern.
        assert_eq!(
            policy.decide(&call("shell", &[]), false),
            Decision::Ask {
                rule: Rule::Default
            }
        );
    }

    #[test]
    fn a_path_pattern_looks_at_the_path_joined_onto_the_working_directory() {
        let policy = Policy::parse(
            "[[rules]]\ntool = \"write_file\"\npath = \"/etc/**\"\ndecision = \"deny\"",
        )
        .expect("a good file")
        .with_working_directory("/home/me/project");
        // An absolute path is judged as it stands.
        assert_eq!(
            policy.decide(&call("write_file", &[("path", "/etc/hosts")]), false),
            Decision::Deny {
                reason: String::from("denied by rule 1")
            }
        );
        // A path outside the rule is not named.
        assert_eq!(
            policy.decide(&call("write_file", &[("path", "src/a.rs")]), false),
            Decision::Ask {
                rule: Rule::Default
            }
        );
    }

    #[test]
    fn a_dot_inside_a_path_is_removed() {
        // `src/./a.rs` is the same file as `src/a.rs`, so both are
        // judged as the same text; a literal pattern tells them apart.
        let policy = Policy::parse(
            "[[rules]]\ntool = \"write_file\"\npath = \"/home/me/project/src/a.rs\"\ndecision = \"deny\"",
        )
        .expect("a good file")
        .with_working_directory("/home/me/project");
        assert_eq!(
            policy.decide(&call("write_file", &[("path", "src/./a.rs")]), false),
            Decision::Deny {
                reason: String::from("denied by rule 1")
            }
        );
    }

    #[test]
    fn a_path_pattern_sees_the_dots_resolved() {
        let policy = Policy::parse(
            "[[rules]]\ntool = \"write_file\"\npath = \"/home/me/project/**\"\ndecision = \"deny\"",
        )
        .expect("a good file")
        .with_working_directory("/home/me/project/sub");
        // `..` walks out of `sub`, and lands back in the project.
        assert_eq!(
            policy.decide(&call("write_file", &[("path", "../other")]), false),
            Decision::Deny {
                reason: String::from("denied by rule 1")
            }
        );
        // Two steps out leave the project.
        assert_eq!(
            policy.decide(&call("write_file", &[("path", "../../secret")]), false),
            Decision::Ask {
                rule: Rule::Default
            }
        );
        // A call without a path argument is not named by the pattern.
        assert_eq!(
            policy.decide(&call("write_file", &[]), false),
            Decision::Ask {
                rule: Rule::Default
            }
        );
    }

    #[test]
    fn an_exact_tool_name_does_not_name_a_tool_that_starts_with_it() {
        // `shell` is an exact name: a tool called `shellbox` is not
        // named by it, and the star is there for that.
        let policy =
            Policy::parse("[[rules]]\ntool = \"shell\"\ndecision = \"deny\"").expect("a good file");
        assert_eq!(
            policy.decide(&call("shellbox", &[]), false),
            Decision::Ask {
                rule: Rule::Default
            }
        );
    }

    #[test]
    fn a_dot_dot_beyond_the_start_of_a_relative_path_stays() {
        // With `proj` the working directory, `../../x` walks out of it
        // and stops there: `../x`, not `x`.
        let policy =
            Policy::parse("[[rules]]\ntool = \"write_file\"\npath = \"../x\"\ndecision = \"deny\"")
                .expect("a good file")
                .with_working_directory("proj");
        assert_eq!(
            policy.decide(&call("write_file", &[("path", "../../x")]), false),
            Decision::Deny {
                reason: String::from("denied by rule 1")
            }
        );
    }

    #[test]
    fn a_rule_with_both_patterns_needs_both_to_match() {
        // Both patterns at once sit on an MCP tool: `shell` refuses a
        // path, the file tools refuse a command.
        let policy = Policy::parse(
            "[[rules]]\ntool = \"mcp__run__exec\"\ncommand = \"cargo *\"\npath = \"/etc/**\"\ndecision = \"deny\"",
        )
        .expect("a good file")
        .with_working_directory("/home/me");
        // Both match: the rule decides.
        assert_eq!(
            policy.decide(
                &call(
                    "mcp__run__exec",
                    &[("command", "cargo test"), ("path", "/etc/hosts")]
                ),
                false
            ),
            Decision::Deny {
                reason: String::from("denied by rule 1")
            }
        );
        // The command matches, the path does not.
        assert_eq!(
            policy.decide(
                &call(
                    "mcp__run__exec",
                    &[("command", "cargo test"), ("path", "src/a.rs")]
                ),
                false
            ),
            Decision::Ask {
                rule: Rule::Default
            }
        );
        // The path matches, the command does not.
        assert_eq!(
            policy.decide(
                &call(
                    "mcp__run__exec",
                    &[("command", "git status"), ("path", "/etc/hosts")]
                ),
                false
            ),
            Decision::Ask {
                rule: Rule::Default
            }
        );
    }

    #[test]
    fn an_argument_that_is_not_a_string_never_matches_a_pattern_rule() {
        // A number where the command belongs is not a command, and a
        // list where the path belongs is not a path: the pattern rules
        // cannot name such a call, and the default applies.
        let policy = Policy::parse(
            "[[rules]]\ntool = \"shell\"\ncommand = \"**\"\ndecision = \"deny\"\n\n[[rules]]\ntool = \"write_file\"\npath = \"**\"\ndecision = \"deny\"",
        )
        .expect("a good file");
        let numbered = CallRequest {
            call: String::from("call-1"),
            tool: String::from("shell"),
            arguments: serde_json::json!({ "command": 7 })
                .as_object()
                .expect("an object")
                .clone(),
        };
        assert_eq!(
            policy.decide(&numbered, false),
            Decision::Ask {
                rule: Rule::Default
            }
        );
        let listed = CallRequest {
            call: String::from("call-1"),
            tool: String::from("write_file"),
            arguments: serde_json::json!({ "path": ["/etc/hosts"] })
                .as_object()
                .expect("an object")
                .clone(),
        };
        assert_eq!(
            policy.decide(&listed, false),
            Decision::Ask {
                rule: Rule::Default
            }
        );
    }

    #[test]
    fn a_bare_star_names_every_tool_and_a_mid_star_name_does_not_load() {
        // `*` alone: every tool is named, the built-ins included.
        let policy =
            Policy::parse("[[rules]]\ntool = \"*\"\ndecision = \"deny\"").expect("a good file");
        for tool in ["shell", "read_file", "mcp__github__pulls"] {
            assert_eq!(
                policy.decide(&call(tool, &[]), false),
                Decision::Deny {
                    reason: String::from("denied by rule 1")
                },
                "`{tool}` is named by the bare star"
            );
        }
        // A star in the middle of a name is refused when the file is
        // read: the rule does not load.
        assert!(Policy::parse("[[rules]]\ntool = \"a*b\"\ndecision = \"deny\"").is_err());
    }

    #[test]
    fn the_trait_hands_the_core_the_rule_that_matched() {
        let policy = Policy::parse(
            "[[rules]]\ntool = \"shell\"\ncommand = \"cargo *\"\ndecision = \"allow\"",
        )
        .expect("a good file");
        assert_eq!(
            ready(CorePolicy::decide(
                &policy,
                &call("shell", &[("command", "cargo test")]),
                false,
            )),
            Some(Decision::Allow {
                allowed_by: AllowedBy::Rule
            })
        );
    }

    #[test]
    fn the_trait_hands_none_when_no_rule_matched() {
        let policy = Policy::parse("").expect("the empty text");
        assert_eq!(
            ready(CorePolicy::decide(&policy, &call("shell", &[]), false)),
            None
        );
        assert_eq!(
            ready(CorePolicy::decide(&policy, &call("read_file", &[]), true)),
            None
        );
    }

    /// A link that is removed when the test ends, a panic included.
    #[cfg(unix)]
    struct LinkGuard {
        path: std::path::PathBuf,
    }

    #[cfg(unix)]
    impl Drop for LinkGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    #[test]
    #[cfg(unix)]
    fn the_real_path_of_a_link_is_the_file_behind_it() {
        // The link is made beside the test binary, in the directory
        // cargo built it in, pointing at the binary itself: nothing
        // else shows a link being followed.
        let binary = std::env::current_exe().expect("the test binary's path");
        let link = binary.with_file_name(format!("omatik-policy-real-{}", std::process::id()));
        std::os::unix::fs::symlink(&binary, &link).expect("a link beside the test binary");
        let _guard = LinkGuard { path: link.clone() };
        let real = std::fs::canonicalize(&binary).expect("the binary is real");
        assert_eq!(
            real_path_text(link.to_str().expect("a text path"), "/"),
            Some(real.to_str().expect("a text path").to_owned())
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_missing_file_in_an_existing_folder_judges_the_folder_s_real_path() {
        // Nothing is made: the file is not there yet, and the folder
        // it would be in is the binary's own directory.
        let binary = std::env::current_exe().expect("the test binary's path");
        let folder = binary.parent().expect("the directory cargo built it in");
        let name = format!("omatik-policy-missing-{}", std::process::id());
        let missing = folder.join(&name);
        let real_folder = std::fs::canonicalize(folder).expect("the folder is real");
        assert_eq!(
            real_path_text(missing.to_str().expect("a text path"), "/"),
            Some(format!(
                "{}/{}",
                real_folder.to_str().expect("a text path"),
                name
            ))
        );
    }

    /// A link whose target is not valid UTF-8 cannot be followed: it is
    /// judged by its own name in its folder, and where it leads is not
    /// looked at.
    #[test]
    #[cfg(unix)]
    fn a_link_whose_target_is_not_utf8_is_judged_by_its_own_name() {
        // The link's target is bytes that are not UTF-8, and it leads
        // into the folder the rules deny. Such a name cannot be a file
        // or a folder on this disk, so the link's target is not there.
        // `followed_link` reads a target as UTF-8 or not at all, so this
        // one is cut away like a name that is not there: the real path
        // is the working directory's, with the link's own name on it.
        let dir = TestDir::new();
        let policy = dangling_round(&dir);
        use std::os::unix::ffi::OsStrExt as _;
        let target = std::path::PathBuf::from(std::ffi::OsStr::from_bytes(b"../out7/vi\xffctim"));
        let odd = dir.file("wd7").join("odd");
        std::os::unix::fs::symlink(&target, &odd).expect("the link is made");
        let real_wd =
            std::fs::canonicalize(dir.file("wd7")).expect("the working directory is real");
        assert_eq!(
            real_path_text(odd.to_str().expect("a text path"), "/"),
            Some(format!("{}/odd", real_wd.to_str().expect("a text path"))),
            "the real path of the working directory, with the link's own name on it"
        );
        assert_eq!(
            policy.decide(&call("write_file", &[("path", "odd")]), false),
            Decision::Allow {
                allowed_by: AllowedBy::Rule
            },
            "judged by the rule of the working directory, as a link whose target is not there"
        );
    }

    /// The round of a link: a working directory, a folder outside it
    /// holding a deeper folder, and the working directory's link
    /// pointing at that deeper folder — so a `..` from behind the link
    /// lands in the denied folder, and a folder made behind the link
    /// lands there too. The rules allow the working directory and deny
    /// the folder outside it. The directory is removed when the value
    /// drops, a panic included.
    #[cfg(unix)]
    fn link_round() -> (TestDir, Policy) {
        let dir = TestDir::new();
        let wd = dir.file("wd");
        std::fs::create_dir(&wd).expect("the working directory is made");
        let outside = dir.file("outside");
        std::fs::create_dir(&outside).expect("the folder outside is made");
        let deep = outside.join("deep");
        std::fs::create_dir(&deep).expect("the deeper folder is made");
        std::os::unix::fs::symlink(&deep, wd.join("l")).expect("the link is made");
        let policy = Policy::parse(
            "[[rules]]\ntool = \"write_file\"\npath = \"**/wd/**\"\ndecision = \"allow\"\n\n[[rules]]\ntool = \"write_file\"\npath = \"**/outside/**\"\ndecision = \"deny\"",
        )
        .expect("a good file")
        .with_working_directory(wd.to_str().expect("a text path"));
        (dir, policy)
    }

    #[test]
    #[cfg(unix)]
    fn a_link_followed_by_a_dot_dot_is_judged_by_where_it_leads() {
        // `l/../victim` is `wd/victim` on paper, but the disk follows
        // the link first: the file that opens is in the denied folder.
        let (_dir, policy) = link_round();
        assert_eq!(
            policy.decide(&call("write_file", &[("path", "l/../victim")]), false),
            Decision::Deny {
                reason: String::from("denied by rule 2")
            }
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_new_folder_behind_a_link_is_judged_by_the_deepest_folder_that_is_there() {
        // `l/new/victim`, with `new` not there yet: the deepest folder
        // of the path that the disk can read is behind the link, so
        // the judgment is made there, and the call is denied.
        let (_dir, policy) = link_round();
        assert_eq!(
            policy.decide(&call("write_file", &[("path", "l/new/victim")]), false),
            Decision::Deny {
                reason: String::from("denied by rule 2")
            }
        );
    }

    /// The round of a link whose target is not there yet: a working
    /// directory `wd7`, and a folder `out7` beside it that the rules
    /// deny, with nothing made inside `out7`. The folder is not named
    /// `out`, because that is the name of a folder cargo puts build
    /// files in, and a rule of `out7` must not match one.
    #[cfg(unix)]
    fn dangling_round(dir: &TestDir) -> Policy {
        let wd = dir.file("wd7");
        std::fs::create_dir(&wd).expect("the working directory is made");
        let out = dir.file("out7");
        std::fs::create_dir(&out).expect("the folder beside it is made");
        Policy::parse(
            "[[rules]]\ntool = \"write_file\"\npath = \"**/wd7/**\"\ndecision = \"allow\"\n\n[[rules]]\ntool = \"write_file\"\npath = \"**/out7/**\"\ndecision = \"deny\"",
        )
        .expect("a good file")
        .with_working_directory(wd.to_str().expect("a text path"))
    }

    #[test]
    #[cfg(unix)]
    fn a_link_to_a_file_not_there_yet_in_a_denied_folder_is_denied() {
        // The link's target is missing, so `canonicalize` cannot read
        // the link: judged on the link's own name alone, the call is
        // allowed — and `write_file` opens with `create(true)`, so the
        // write would create the file in the denied folder. Judged by
        // where the link points, it is denied.
        let dir = TestDir::new();
        let policy = dangling_round(&dir);
        std::os::unix::fs::symlink(
            dir.file("out7").join("victim"),
            dir.file("wd7").join("dangling"),
        )
        .expect("the link is made");
        assert_eq!(
            policy.decide(&call("write_file", &[("path", "dangling")]), false),
            Decision::Deny {
                reason: String::from("denied by rule 2")
            }
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_relative_link_to_a_file_not_there_yet_in_a_denied_folder_is_denied() {
        // The same, with the target spelled `..` out of the working
        // directory: a relative target is joined onto the link's own
        // folder, and the lookup starts over on the new text.
        let dir = TestDir::new();
        let policy = dangling_round(&dir);
        std::os::unix::fs::symlink("../out7/victim", dir.file("wd7").join("dangling"))
            .expect("the link is made");
        assert_eq!(
            policy.decide(&call("write_file", &[("path", "dangling")]), false),
            Decision::Deny {
                reason: String::from("denied by rule 2")
            }
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_link_to_a_file_not_there_yet_inside_the_working_directory_is_allowed() {
        // The lookup follows the link and judges the name behind it,
        // which the allow names too: the call stays allowed.
        let dir = TestDir::new();
        let policy = dangling_round(&dir);
        std::os::unix::fs::symlink("newfile", dir.file("wd7").join("dangling"))
            .expect("the link is made");
        assert_eq!(
            policy.decide(&call("write_file", &[("path", "dangling")]), false),
            Decision::Allow {
                allowed_by: AllowedBy::Rule
            }
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_link_behind_a_link_to_a_denied_folder_is_denied() {
        // `dangling` points at `second`, and `second` at the denied
        // folder: the lookup follows one link and runs again on the
        // new text, so the link behind it is read too.
        let dir = TestDir::new();
        let policy = dangling_round(&dir);
        std::os::unix::fs::symlink("second", dir.file("wd7").join("dangling"))
            .expect("the first link is made");
        std::os::unix::fs::symlink("../out7/victim", dir.file("wd7").join("second"))
            .expect("the second link is made");
        assert_eq!(
            policy.decide(&call("write_file", &[("path", "dangling")]), false),
            Decision::Deny {
                reason: String::from("denied by rule 2")
            }
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_link_that_points_at_itself_is_judged_once_on_its_own_name() {
        // The lookup follows the link, meets the same text again, and
        // stops at the cap of links: the answer is none, and the call
        // is judged once, on the text as given.
        let dir = TestDir::new();
        let policy = dangling_round(&dir);
        std::os::unix::fs::symlink("loop", dir.file("wd7").join("loop")).expect("the link is made");
        assert_eq!(
            policy.decide(&call("write_file", &[("path", "loop")]), false),
            Decision::Allow {
                allowed_by: AllowedBy::Rule
            }
        );
    }

    /// The round of a chain of links: the working directory `wd7` of
    /// `dangling_round` with `count` links in it, `link1` to `linkN`,
    /// each pointing at the next by a relative target and the last at a
    /// file in the folder the rules deny, `out7`. The file is not there
    /// yet, so no link of the chain can be read by the disk, and the
    /// lookup has to follow the chain link by link to learn where it
    /// ends. The links are made from the last one back, each pointing
    /// at the link made before it.
    #[cfg(unix)]
    fn link_chain(dir: &TestDir, count: usize) -> Policy {
        let policy = dangling_round(dir);
        let wd = dir.file("wd7");
        let mut target = String::from("../out7/victim");
        for number in (1..=count).rev() {
            let name = format!("link{number}");
            std::os::unix::fs::symlink(&target, wd.join(&name)).expect("the link is made");
            target = name;
        }
        policy
    }

    /// The real path the lookup reads behind the first link of the
    /// chain that `link_chain` made in `dir`.
    #[cfg(unix)]
    fn real_path_of_the_chain(dir: &TestDir) -> Option<String> {
        let head = dir.file("wd7").join("link1");
        real_path_text(head.to_str().expect("a text path"), "/")
    }

    #[test]
    #[cfg(unix)]
    fn a_chain_of_40_links_is_followed_to_its_end_and_the_call_is_denied_there() {
        // Forty links are inside the cap: the lookup follows the chain to
        // the last link, reads the denied folder behind it, and judges the
        // call there.
        let dir = TestDir::new();
        let policy = link_chain(&dir, 40);
        let denied = std::fs::canonicalize(dir.file("out7")).expect("the folder outside is real");
        assert_eq!(
            real_path_of_the_chain(&dir),
            Some(format!("{}/victim", denied.to_str().expect("a text path"))),
            "the real path is the file behind the last link"
        );
        assert_eq!(
            policy.decide(&call("write_file", &[("path", "link1")]), false),
            Decision::Deny {
                reason: String::from("denied by rule 2")
            }
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_chain_of_41_links_stops_at_the_cap_and_the_call_is_judged_once_on_the_text_as_given() {
        // One link more than the cap: the lookup follows the last link
        // and stops there, so the real path is none, and the call is
        // judged once, on the text as given — the first link's own name
        // in the working directory, which the rules allow.
        let dir = TestDir::new();
        let policy = link_chain(&dir, 41);
        assert_eq!(
            real_path_of_the_chain(&dir),
            None,
            "the real path is not read past the cap"
        );
        assert_eq!(
            policy.decide(&call("write_file", &[("path", "link1")]), false),
            Decision::Allow {
                allowed_by: AllowedBy::Rule
            }
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_working_directory_reached_through_a_link_is_judged_by_both_spellings() {
        // The working directory is a link: a call in it is judged on
        // both spellings, so an allow written under the link's name
        // alone asks, an allow under the real path alone asks, both
        // allow, and a deny under either spelling denies.
        let dir = TestDir::new();
        let real = dir.file("real-wd");
        std::fs::create_dir(&real).expect("the real working directory is made");
        let link = dir.file("wd-link");
        std::os::unix::fs::symlink(&real, &link).expect("the link is made");
        let wd = link.to_str().expect("a text path");
        let parse = |text: &str| {
            Policy::parse(text)
                .expect("a good file")
                .with_working_directory(wd)
        };
        let call_victim = call("write_file", &[("path", "new/victim")]);
        assert_eq!(
            parse(
                "[[rules]]\ntool = \"write_file\"\npath = \"**/wd-link/**\"\ndecision = \"allow\""
            )
            .decide(&call_victim, false),
            Decision::Ask {
                rule: Rule::Default
            },
            "an allow under the link's name alone asks"
        );
        assert_eq!(
            parse(
                "[[rules]]\ntool = \"write_file\"\npath = \"**/real-wd/**\"\ndecision = \"allow\""
            )
            .decide(&call_victim, false),
            Decision::Ask {
                rule: Rule::Default
            },
            "an allow under the real path alone asks"
        );
        assert_eq!(
            parse(
                "[[rules]]\ntool = \"write_file\"\npath = \"**/wd-link/**\"\ndecision = \"allow\"\n\n[[rules]]\ntool = \"write_file\"\npath = \"**/real-wd/**\"\ndecision = \"allow\""
            )
            .decide(&call_victim, false),
            Decision::Allow {
                allowed_by: AllowedBy::Rule
            },
            "both spellings allowed allow"
        );
        for denied in ["**/wd-link/**", "**/real-wd/**"] {
            let text = format!(
                "[[rules]]\ntool = \"write_file\"\npath = \"**/wd-link/**\"\ndecision = \"allow\"\n\n[[rules]]\ntool = \"write_file\"\npath = \"**/real-wd/**\"\ndecision = \"allow\"\n\n[[rules]]\ntool = \"write_file\"\npath = \"{denied}\"\ndecision = \"deny\""
            );
            assert_eq!(
                parse(&text).decide(&call_victim, false),
                Decision::Deny {
                    reason: String::from("denied by rule 3")
                },
                "a deny under {denied} denies"
            );
        }
    }

    #[test]
    fn a_deny_on_a_name_not_there_yet_holds_for_one_spelling_only() {
        // The deny is written with `é` as one character and the call
        // spells it `e` plus the mark, with the folder not there yet:
        // the folder would be made in the call's spelling, so the deny
        // holds for the one spelling it is written in. This pins a
        // written limit, not a wish: closing it needs a Unicode
        // normalization, a new dependency that is the owner's call and
        // is not made here.
        let policy = Policy::parse(
            "[[rules]]\ntool = \"write_file\"\npath = \"**/wd/**\"\ndecision = \"allow\"\n\n[[rules]]\ntool = \"write_file\"\npath = \"**/caf\u{e9}/**\"\ndecision = \"deny\"",
        )
        .expect("a good file")
        .with_working_directory("/wd");
        assert_eq!(
            policy.decide(
                &call("write_file", &[("path", "cafe\u{301}/victim")]),
                false
            ),
            Decision::Allow {
                allowed_by: AllowedBy::Rule
            },
            "the deny written in one spelling does not match the call's other spelling"
        );
    }

    #[test]
    fn a_nul_in_a_path_ends_the_lookup_and_judges_once() {
        // A text that holds a NUL is not valid as a path: the lookup
        // ends at once, and the call is judged once, on the text as
        // given.
        assert_eq!(real_path_text("/wd/with\0nul", "/"), None);
        let policy = Policy::parse(
            "[[rules]]\ntool = \"write_file\"\npath = \"**/wd/**\"\ndecision = \"allow\"",
        )
        .expect("a good file")
        .with_working_directory("/wd");
        let request = call("write_file", &[("path", "a\0b")]);
        assert_eq!(
            judged_path_texts(&request, "/wd"),
            vec![Some(String::from("/wd/a\0b"))],
            "one text only: the text as given"
        );
        assert_eq!(
            policy.decide(&request, false),
            Decision::Allow {
                allowed_by: AllowedBy::Rule
            }
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_text_too_long_to_open_is_not_looked_up() {
        // A text longer than 4,096 bytes cannot be opened: Linux
        // stops at 4,096 bytes and macOS at 1,024, so nothing can land
        // through one, and the lookup ends before it starts. The same
        // link with a short rest still gives the real path.
        let dir = TestDir::new();
        let wd = dir.file("wd5");
        std::fs::create_dir(&wd).expect("the working directory is made");
        let out = dir.file("out5");
        std::fs::create_dir(&out).expect("the folder beside it is made");
        std::os::unix::fs::symlink(&out, wd.join("l")).expect("the link is made");
        let base = wd.to_str().expect("a text path");
        let long = format!("l/{}", "a".repeat(5_000));
        assert_eq!(real_path_text(&long, base), None);
        let real_out = std::fs::canonicalize(&out).expect("the folder is real");
        assert_eq!(
            real_path_text("l/victim", base),
            Some(format!(
                "{}/victim",
                real_out.to_str().expect("a text path")
            ))
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_path_with_no_link_in_its_way_is_still_allowed() {
        // A folder under the working directory that no link goes
        // through is judged where it is: the allow matches it.
        let (_dir, policy) = link_round();
        assert_eq!(
            policy.decide(&call("write_file", &[("path", "new/victim")]), false),
            Decision::Allow {
                allowed_by: AllowedBy::Rule
            }
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_link_to_a_folder_inside_the_working_directory_changes_nothing() {
        // A link whose real path stays inside the working directory
        // gives a real path the allow names too: the call is allowed,
        // and no judgment asks.
        let (dir, policy) = link_round();
        let inside = dir.file("wd").join("inside");
        std::fs::create_dir(&inside).expect("the folder inside is made");
        std::os::unix::fs::symlink(&inside, dir.file("wd").join("inner"))
            .expect("the inner link is made");
        assert_eq!(
            policy.decide(&call("write_file", &[("path", "inner/victim")]), false),
            Decision::Allow {
                allowed_by: AllowedBy::Rule
            }
        );
    }

    #[test]
    #[cfg(unix)]
    fn two_missing_levels_are_judged_by_the_deepest_folder_that_is_there() {
        // Nothing is made, and the file is two levels below a folder
        // that is there: the deepest folder of the path that the disk
        // can read is judged, with the two missing parts joined on.
        // Two missing levels no longer give none.
        let binary = std::env::current_exe().expect("the test binary's path");
        let folder = binary.parent().expect("the directory cargo built it in");
        let missing = folder.join(format!(
            "omatik-policy-missing-folder-{}/inside",
            std::process::id()
        ));
        let real_folder = std::fs::canonicalize(folder).expect("the folder is real");
        assert_eq!(
            real_path_text(missing.to_str().expect("a text path"), "/"),
            Some(format!(
                "{}/omatik-policy-missing-folder-{}/inside",
                real_folder.to_str().expect("a text path"),
                std::process::id()
            ))
        );
    }

    #[test]
    fn a_rule_that_cannot_match_the_arguments_does_not_decide() {
        // A rule narrowed by `path` on an MCP tool whose calls carry no
        // path argument never matches one, whatever the pattern says.
        let policy = Policy::parse(
            "[[rules]]\ntool = \"mcp__github__*\"\ndecision = \"ask\"\n\n[[rules]]\ntool = \"mcp__github__pulls\"\npath = \"**\"\ndecision = \"deny\"",
        )
        .expect("a good file");
        // The plain rule matches; the narrowed one cannot.
        assert_eq!(
            policy.decide(&call("mcp__github__pulls", &[]), false),
            Decision::Ask {
                rule: Rule::Number(1)
            }
        );
        // With a path argument the narrowed rule matches too, and the
        // strictest word wins.
        assert_eq!(
            policy.decide(&call("mcp__github__pulls", &[("path", "docs/x.md")]), false),
            Decision::Deny {
                reason: String::from("denied by rule 2")
            }
        );
    }
}
