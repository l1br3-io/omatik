//! Whether a command is simple enough for a `command` rule to look at.
//!
//! A command is simple when it contains none of these: `;` `&` `|` a
//! backtick, `$(`, `<`, `>`, or a line break. A command with one of them
//! never matches a `command` rule, so `allow "git *"` does not allow
//! `git status; rm -rf /`; such a call falls to a rule without a
//! pattern, or to the default.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

/// Whether the command is simple enough for a `command` rule to look at.
pub fn is_simple(command: &str) -> bool {
    // A carriage return is a line break, the same as `\n`.
    !command.contains([';', '&', '|', '`', '<', '>', '\n', '\r']) && !command.contains("$(")
}

#[cfg(test)]
mod tests {
    use super::is_simple;

    #[test]
    fn each_of_the_eight_makes_a_real_command_not_simple() {
        let commands = [
            "git status; rm -rf /",
            "echo hi & echo bye",
            "cat file | grep x",
            "echo `whoami`",
            "echo $(date)",
            "sort < list.txt",
            "cargo test > out.txt",
            "cargo test\nmore",
            // A carriage return is a line break too.
            "echo a\rb",
        ];
        for command in commands {
            assert!(!is_simple(command), "`{command}` is not simple");
        }
    }

    #[test]
    fn plain_commands_are_simple() {
        assert!(is_simple("cargo test --lib"));
        // Quotes and spaces.
        assert!(is_simple("echo \"hello world\""));
        assert!(is_simple("git commit -m \"a message, with commas\""));
    }

    #[test]
    fn a_mark_met_inside_quotes_still_makes_the_command_not_simple() {
        // The rule reads the text, not what a shell would quote: a `;`
        // in the text means the command never matches a `command` rule.
        assert!(!is_simple("echo \"a;b\""));
    }
}
