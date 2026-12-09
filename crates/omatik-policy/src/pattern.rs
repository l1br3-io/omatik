//! The pattern matcher: `*`, `**` and `?` against the whole text.
//!
//! A pattern is matched against the whole text, and it is
//! case-sensitive. `*` is any characters except `/`. `**` is any
//! characters, `/` included. `?` is one character. Anything else is
//! itself, and `[` has no special meaning.
//!
//! The match walks the pattern one token at a time and keeps the
//! prefix lengths of the text the pattern read so far matches. There
//! is no recursion, the work is bounded by the product of the two
//! lengths, and the memory by a few rows of the text's length: the
//! text is the model's (`command`, `path`), and the match runs inside
//! the synchronous `decide`, where nothing can cancel it.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

/// Whether the whole `text` matches the whole `pattern`.
pub fn matches(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    matches_from(&pattern, &text)
}

/// Whether the whole `text` matches the whole `pattern`, one token at
/// a time.
///
/// `matched` holds, in order, every prefix length of the text the
/// pattern read so far matches. A literal or `?` moves each one a step
/// on; a `*` widens it up to the next `/`; a `**` widens it to the end
/// of the text. Every token costs at most one pass over those lengths,
/// so the whole match is bounded by the product of the two lengths,
/// and the call stack never grows with either.
fn matches_from(pattern: &[char], text: &[char]) -> bool {
    let length = text.len();
    let limit = limit_before_slash(text);
    let mut matched: Vec<usize> = vec![0];
    let mut chars = pattern.iter().copied().peekable();
    while let Some(c) = chars.next() {
        if matched.is_empty() {
            // Nothing matches any more, and no token can bring it back.
            return false;
        }
        match c {
            '*' => {
                if chars.peek() == Some(&'*') {
                    // Two or more stars in a row are one `**`.
                    while chars.peek() == Some(&'*') {
                        chars.next();
                    }
                    let first = matched.first().copied().unwrap_or(length);
                    matched = (first..=length).collect();
                } else {
                    matched = star_reach(&matched, &limit);
                }
            }
            '?' => matched = one_step_on(matched, text, None),
            c => matched = one_step_on(matched, text, Some(c)),
        }
    }
    matched.last() == Some(&length)
}

/// The prefix lengths one character further on: the ones that have a
/// character to step onto, and, for a literal, only the ones whose
/// character is the same.
fn one_step_on(matched: Vec<usize>, text: &[char], literal: Option<char>) -> Vec<usize> {
    matched
        .into_iter()
        .filter(|&k| {
            let at = text.get(k).copied();
            at.is_some() && literal.is_none_or(|want| at == Some(want))
        })
        .map(|k| k.saturating_add(1))
        .collect()
}

/// The prefix lengths a single `*` reaches: from every matched length,
/// every length up to the next `/`, since the stretch a `*` may eat
/// holds no `/`. The lengths come out in order, without repeats.
fn star_reach(matched: &[usize], limit: &[usize]) -> Vec<usize> {
    let mut reached: Vec<usize> = Vec::new();
    // Every length below `beyond` is already in `reached`.
    let mut beyond = 0;
    for &k in matched {
        let top = limit.get(k).copied().unwrap_or(k);
        for position in beyond.max(k)..=top {
            reached.push(position);
        }
        beyond = beyond.max(top.saturating_add(1));
    }
    reached
}

/// For every prefix length, the largest length whose stretch from it
/// holds no `/`: the first `/` at or after the position, or the end of
/// the text.
fn limit_before_slash(text: &[char]) -> Vec<usize> {
    let length = text.len();
    let mut limit: Vec<usize> = Vec::with_capacity(length.saturating_add(1));
    limit.push(length);
    for (position, &c) in text.iter().enumerate().rev() {
        if c == '/' {
            limit.push(position);
        } else {
            limit.push(limit.last().copied().unwrap_or(length));
        }
    }
    limit.reverse();
    limit
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn the_examples_of_the_spec_and_one_row_per_rule() {
        let cases: &[(&str, &str, bool)] = &[
            // The three examples of the spec.
            ("src/**", "src/a/b.rs", true),
            ("src/*", "src/a.rs", true),
            ("src/*", "src/a/b.rs", false),
            ("cargo test*", "cargo test --lib", true),
            // `*`: any characters, but never a `/`.
            ("*", "read_file", true),
            ("*", "a/b", false),
            ("*.rs", "main.rs", true),
            ("*.rs", "src/main.rs", false),
            // A `*` eats up to the next `/`, the character before it
            // included: three segments need three pieces, two do not.
            ("*/*/*.rs", "a/b/c.rs", true),
            ("*/*/*.rs", "a/b.rs", false),
            // `**`: any characters, `/` included; none is also a match.
            ("**", "a/b/c", true),
            ("**", "", true),
            ("src/**", "src/x", true),
            // A `**` widens from every length matched so far, not only
            // from the longest one: a rule shaped like the page's
            // `**/src/**` names a path several folders deep.
            ("*aa**a", "aaa", true),
            ("**/x", "q/x", true),
            ("**/src/**", "/work/proj/src/a/b.rs", true),
            // `?`: one character, whatever it is.
            ("read_f?le", "read_file", true),
            ("read_f?le", "read_ffile", false),
            ("read_f?le", "read_fle", false),
            ("read_f?le", "read_f/le", true),
            // Anything else is itself; `[` has no special meaning.
            ("[abc]", "[abc]", true),
            ("[abc]", "a", false),
            ("a.b", "a.b", true),
            ("a.b", "axb", false),
        ];
        for &(pattern, text, want) in cases {
            assert_eq!(
                matches(pattern, text),
                want,
                "pattern `{pattern}` against `{text}`"
            );
        }
    }

    #[test]
    fn the_empty_side_of_a_match() {
        let cases: &[(&str, &str, bool)] = &[
            ("", "", true),
            ("", "x", false),
            ("*", "", true),
            ("?", "", false),
        ];
        for &(pattern, text, want) in cases {
            assert_eq!(
                matches(pattern, text),
                want,
                "pattern `{pattern}` against `{text}`"
            );
        }
    }

    #[test]
    fn a_pattern_must_match_the_whole_text() {
        // Not the tail of the text.
        assert!(!matches("test", "cargo test"));
        // Not the head of the text either.
        assert!(!matches("cargo test", "cargo test --lib"));
    }

    #[test]
    fn the_match_is_case_sensitive() {
        assert!(!matches("Cargo", "cargo"));
        assert!(!matches("CARGO TEST*", "cargo test --lib"));
    }

    #[test]
    fn a_literal_bracket_matches_a_bracket_and_nothing_else() {
        assert!(matches("[", "["));
        assert!(matches("a[b", "a[b"));
        assert!(!matches("[", "b"));
        assert!(!matches("[", "]"));
    }

    #[test]
    fn one_character_means_one_character_not_one_byte() {
        assert!(matches("?", "é"));
        assert!(matches("é?", "éé"));
        assert!(!matches("é?", "éeé"));
    }

    #[test]
    fn several_stars_on_a_long_text_finish_at_once() {
        // The old matcher tried every split at every star and took 53
        // seconds on the first line: the pattern cannot match, and the
        // answer must come at once, because the match runs inside the
        // synchronous `decide`, where nothing can cancel it.
        let text: String = "a".repeat(2_000) + "b";
        assert!(!matches("*a*a*a", &text));
        // The same length, ending in the letter the pattern asks for.
        let text: String = "a".repeat(2_001);
        assert!(matches("*a*a*a", &text));
    }

    #[test]
    fn nine_stars_against_forty_characters_finish_at_once() {
        // Forty characters that keep every literal of `*a*a*a*a*a*a*a*a*a`
        // matching until the last one: the old recursive matcher
        // (commit 2c43a55) retried every split of this text and, in
        // the debug build these tests run in, had not answered within
        // ten seconds; the release build took about two. The answer
        // must come at once, because the match runs inside the
        // synchronous `decide`, where nothing can cancel it.
        let text = format!("{}b", "a".repeat(39));
        assert!(!matches("*a*a*a*a*a*a*a*a*a", &text));
    }

    #[test]
    fn a_literal_pattern_of_a_hundred_thousand_characters_is_one_pass() {
        // A literal run must not cost one row per character: against
        // the old matcher these two lines took minutes, and the text
        // comes from the model.
        let pattern: String = "a".repeat(100_000);
        assert!(matches(&pattern, &"a".repeat(100_000)));
        assert!(!matches(&pattern, &("a".repeat(99_999) + "b")));
    }

    #[test]
    fn a_two_star_pattern_against_a_long_text_finishes_at_once() {
        // A two-`**` pattern that fails only after every split of a
        // 128 KB text: the old recursive matcher (commit 2c43a55)
        // retried every split pair and had not answered within ten
        // seconds, in a release build as in a debug one. The answer
        // must come at once, because the match runs inside the
        // synchronous `decide`, where nothing can cancel it.
        let text = format!("{}z", "a".repeat(128 * 1024));
        assert!(!matches("**a**b", &text));
    }
}
