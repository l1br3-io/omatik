//! The pattern matcher: `*`, `**` and `?` against the whole text.
//!
//! A pattern is matched against the whole text, and it is
//! case-sensitive. `*` is any characters except `/`. `**` is any
//! characters, `/` included. `?` is one character. Anything else is
//! itself, and `[` has no special meaning.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

/// Whether the whole `text` matches the whole `pattern`.
pub fn matches(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    matches_from(&pattern, &text)
}

/// Whether the whole `text` matches the whole `pattern`, one character
/// step at a time.
fn matches_from(pattern: &[char], text: &[char]) -> bool {
    let Some((&head, rest)) = pattern.split_first() else {
        // The pattern is over: it matches when the text is over too.
        return text.is_empty();
    };
    match head {
        // `?` is one character.
        '?' => {
            let Some((_, text_rest)) = text.split_first() else {
                return false;
            };
            matches_from(rest, text_rest)
        }
        // One star is `*`; two or more in a row are `**`.
        '*' => {
            let stars = pattern.iter().take_while(|&&c| c == '*').count();
            let after = pattern.get(stars..).unwrap_or(&[]);
            // What the star may eat: everything for `**`, and for `*`
            // only the characters before a `/`.
            let limit = if stars == 1 {
                text.iter().take_while(|&&c| c != '/').count()
            } else {
                text.len()
            };
            (0..=limit).any(|take| matches_from(after, text.get(take..).unwrap_or(&[])))
        }
        // Anything else is itself.
        c => {
            let Some((first, text_rest)) = text.split_first() else {
                return false;
            };
            first == &c && matches_from(rest, text_rest)
        }
    }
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
            // `**`: any characters, `/` included; none is also a match.
            ("**", "a/b/c", true),
            ("**", "", true),
            ("src/**", "src/x", true),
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
}
