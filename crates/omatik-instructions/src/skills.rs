//! The skills of the directories the walk looks at: one line each,
//! with the skill's name, its description and its path. A skill is
//! listed, not read: only the top of its file, the front matter, is
//! looked at, and the model reads the file itself with `read_file`
//! when it needs it.
//!
//! Every file here was dropped in by a person or by another tool, so
//! none of it is trusted: there is no indexing on its lines, and at
//! most the first 64 KiB and one byte more leave the disk, the extra
//! byte there to know that the file was cut, with only the lines
//! before the second marker decoded, so a body that is not UTF-8 is
//! never read.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::path::{Path, PathBuf};

use crate::agents_md::take;
use crate::find;

/// The skills of the directories, in the order the directories come
/// in, one line each: `- <name>: <description> (<path>)`, the paths
/// sorted within one directory. The name and the description come from
/// the front matter at the top of the file, between two `---` lines;
/// with no front matter, or with none of the two lines in it, the
/// skill is listed with the name of its directory and no description,
/// and so is a file that cannot be read, and a link at the last step
/// of the path whose target is gone. A skill whose link leads outside
/// the range is not listed, the same as a skill above the root. A
/// `.agents/skills` folder whose entries cannot be listed adds
/// nothing, like a directory with no such folder.
pub fn list(directories: &[PathBuf]) -> Vec<String> {
    let mut skills: Vec<String> = Vec::new();
    for directory in directories {
        let skills_dir = directory.join(".agents").join("skills");
        let entries = match std::fs::read_dir(&skills_dir) {
            Ok(entries) => entries,
            // No `.agents/skills` here: no skills in this directory.
            Err(_) => continue,
        };
        // The order the system hands the entries back in is not fixed,
        // so the names are sorted: the same tree reads the same every
        // run.
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect();
        paths.sort();
        for path in paths {
            let file = path.join("SKILL.md");
            // A link at the last step of the path whose target is gone
            // is a file that cannot be read, before the range check:
            // its real path cannot be had, and the outside is not true
            // of it.
            if std::fs::symlink_metadata(&file)
                .map(|entry| entry.file_type().is_symlink())
                .unwrap_or(false)
                && std::fs::canonicalize(&file).is_err()
            {
                skills.push(line_of_unreadable(&path, &file));
                continue;
            }
            if !file.is_file() {
                continue;
            }
            if !find::contains(directories, &file) {
                continue;
            }
            skills.push(line_of(&path, &file));
        }
    }
    skills
}

/// One skill's line: its name and description from its front matter,
/// its directory's name when the front matter gives none, and the path
/// the model reads the file at.
fn line_of(directory: &Path, file: &Path) -> String {
    let (name, description) = match std::fs::File::open(file).and_then(|mut file| take(&mut file)) {
        Ok(bytes) => front_matter(&bytes)
            .map(|text| named(&text))
            .unwrap_or((None, None)),
        // A file that cannot be read is listed the same way: the
        // name of its directory, no description.
        Err(_) => (None, None),
    };
    line_from(directory, name, description, file)
}

/// The same line for a file that cannot be read: the folder's name,
/// no description.
fn line_of_unreadable(directory: &Path, file: &Path) -> String {
    line_from(directory, None, None, file)
}

/// One skill's line from a name and a description: the folder's name
/// stands in when the name is none.
fn line_from(
    directory: &Path,
    name: Option<String>,
    description: Option<String>,
    file: &Path,
) -> String {
    let name = name.unwrap_or_else(|| {
        directory
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    match description {
        Some(description) => format!("- {name}: {description} ({})", file.display()),
        None => format!("- {name} ({})", file.display()),
    }
}

/// The text between the first `---` line of the head of the file and
/// the next, or none when the head holds no second one, or when a line
/// between them is not UTF-8. At most the first 64 KiB and one byte
/// more of a file are read from disk, the extra byte there to know
/// that the file was cut, and only the lines before the second marker
/// are decoded: a body that is not UTF-8 is never read.
fn front_matter(bytes: &[u8]) -> Option<String> {
    let marker = |line: &[u8]| line.trim_ascii() == b"---";
    let mut lines = bytes.split(|byte| *byte == b'\n');
    if !lines.next().is_some_and(&marker) {
        return None;
    }
    let mut text = String::new();
    for line in lines {
        if marker(line) {
            return Some(text);
        }
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(std::str::from_utf8(line).ok()?);
    }
    // The first marker had no second one: there is no front matter.
    None
}

/// The name and the description in a front matter text: the values of
/// its `name:` and `description:` lines, the first of each. A value
/// that is a block (`>` or `|`, with or without a `-` or a `+` after
/// it) is the lines that follow it, up to the first line that is
/// neither blank nor indented, whatever it holds, or to the end of the
/// front matter: each trimmed, the empty ones dropped, joined with one
/// space. A value inside one pair of double quotes or one pair of
/// single quotes is taken without them. A value that is empty after
/// all that is no value.
fn named(text: &str) -> (Option<String>, Option<String>) {
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    // Peekable, because a block must look at the line it stops at
    // without eating it: that line is whatever comes next, and the
    // walk reads it as what it is.
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        if name.is_none()
            && let Some(value) = line.strip_prefix("name:")
        {
            name = value_at(value, &mut lines);
        } else if description.is_none()
            && let Some(value) = line.strip_prefix("description:")
        {
            description = value_at(value, &mut lines);
        }
        if name.is_some() && description.is_some() {
            break;
        }
    }
    (name, description)
}

/// The value a front-matter line carries: a block marker opens the
/// lines that follow it, and anything else is the line's own value.
/// The one function both keys go through, so `name:` takes the same
/// shapes `description:` does.
fn value_at<'a, I: Iterator<Item = &'a str>>(
    value: &str,
    lines: &mut std::iter::Peekable<I>,
) -> Option<String> {
    match is_block_marker(value.trim()) {
        true => block(lines),
        false => value_of(value),
    }
}

/// The value of one front-matter line, or none when there is no value:
/// the text trimmed, one pair of quotes taken off when the text between
/// them holds no quote of its own kind, and an empty remainder left out.
fn value_of(value: &str) -> Option<String> {
    let value = value.trim();
    let quoted = value.len() >= 2
        && ((value.starts_with('"') && value.ends_with('"') && no_quote_inside(value, '"'))
            || (value.starts_with('\'') && value.ends_with('\'') && no_quote_inside(value, '\'')));
    let taken = match quoted {
        true => value.get(1..value.len().saturating_sub(1)).unwrap_or(""),
        false => value,
    };
    let taken = taken.trim();
    match taken.is_empty() {
        true => None,
        false => Some(taken.to_owned()),
    }
}

/// Whether the text between the first and the last character of
/// `value` holds no quote of its own kind: one pair around text, and
/// nothing else.
fn no_quote_inside(value: &str, quote: char) -> bool {
    value
        .get(1..value.len().saturating_sub(1))
        .is_some_and(|inner| !inner.contains(quote))
}

/// Whether a value opens a block: `>` or `|`, with or without a `-` or
/// a `+` after it.
fn is_block_marker(value: &str) -> bool {
    matches!(value, ">" | ">-" | ">+" | "|" | "|-" | "|+")
}

/// The lines that follow a block marker, up to the first line that is
/// neither blank nor indented, whatever it holds, or to the end of the
/// front matter: each trimmed, the empty ones dropped, joined with one
/// space. No description when the block holds no line. The line the
/// block stops at is only peeked at, not eaten: the walk reads it as
/// what it is.
fn block<'a, I: Iterator<Item = &'a str>>(lines: &mut std::iter::Peekable<I>) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    while let Some(line) = lines.peek() {
        let trimmed = line.trim();
        if !line.starts_with(' ') && !line.starts_with('\t') && !trimmed.is_empty() {
            break;
        }
        if !trimmed.is_empty() {
            parts.push(trimmed);
        }
        lines.next();
    }
    match parts.is_empty() {
        true => None,
        false => Some(parts.join(" ")),
    }
}

#[cfg(test)]
mod tests {
    use super::list;
    use crate::agents_md::CAP;
    use crate::find;
    use crate::testdir::{TestDir, a_range_with_a_middle_link};
    use std::path::{Path, PathBuf};

    /// Writes one skill: the directory `.agents/skills/<name>/` under
    /// `root`, its `SKILL.md` with the given bytes.
    fn skill(root: &Path, name: &str, file: &[u8]) -> PathBuf {
        let directory = root.join(".agents").join("skills").join(name);
        std::fs::create_dir_all(&directory).expect("the skill's directory is made");
        let file_path = directory.join("SKILL.md");
        std::fs::write(&file_path, file).expect("the skill's file is written");
        file_path
    }

    /// A front matter with the given name and description.
    fn front_matter_text(name: &str, description: &str) -> String {
        format!("---\nname: {name}\ndescription: {description}\n---\n\nbody\n")
    }

    /// Two skills are listed with name, description and path, sorted
    /// by name; one with no front matter is listed with no
    /// description, under its directory's name.
    #[test]
    fn two_skills_are_listed_and_one_without_front_matter_has_no_description() {
        let dir = TestDir::new();
        let root = dir.file("root");
        let alpha = skill(
            &root,
            "alpha",
            front_matter_text("alpha", "the first skill.").as_bytes(),
        );
        let beta = skill(&root, "beta", b"# A skill with no front matter\n");
        let found = list(&[root]);
        assert_eq!(
            found,
            vec![
                format!("- alpha: the first skill. ({})", alpha.display()),
                format!("- beta ({})", beta.display()),
            ],
            "one line each: {found:?}"
        );
    }

    /// A skill above the root of the walk is not listed; one under it,
    /// in a directory above the working directory, is.
    #[test]
    fn a_skill_above_the_root_is_not_listed_and_one_under_it_is() {
        let dir = TestDir::new();
        let above = dir.file("above");
        let root = above.join("root");
        let working = root.join("project");
        std::fs::create_dir_all(&working).expect("the test's directories are made");
        std::fs::write(root.join(".git"), "gitdir: elsewhere\n").expect("the .git file is written");
        let inside = skill(
            &root,
            "inside",
            front_matter_text("inside", "the skill under the root.").as_bytes(),
        );
        skill(
            &above,
            "outside",
            front_matter_text("outside", "the skill above the root.").as_bytes(),
        );

        let found = list(&find::directories(&working));
        assert_eq!(
            found,
            vec![format!(
                "- inside: the skill under the root. ({})",
                inside.display()
            )],
            "only the one under the root: {found:?}"
        );
    }

    /// A skill whose body is not UTF-8 is still listed with its name
    /// and description: only the front matter is decoded.
    #[test]
    fn a_skill_whose_body_is_not_utf8_is_still_listed() {
        let dir = TestDir::new();
        let root = dir.file("root");
        let mut file = front_matter_text("broken", "the body is not text.").into_bytes();
        file.extend_from_slice(&[0xFF, 0xFE]);
        let path = skill(&root, "broken", &file);
        let found = list(&[root]);
        assert_eq!(
            found,
            vec![format!(
                "- broken: the body is not text. ({})",
                path.display()
            )],
            "the body was never read: {found:?}"
        );
    }

    /// A front matter that holds a line that is not UTF-8: the skill
    /// is listed under its folder's name with no description.
    #[test]
    fn a_front_matter_line_that_is_not_utf8_leaves_no_description() {
        let dir = TestDir::new();
        let root = dir.file("root");
        let mut file = b"---\nname: broken\n".to_vec();
        file.extend_from_slice(&[0xFF]);
        file.extend_from_slice(b"\ndescription: after the bad line\n---\n\nbody\n");
        let path = skill(&root, "broken", &file);
        let found = list(&[root]);
        assert_eq!(
            found,
            vec![format!("- broken ({})", path.display())],
            "the folder's name, no description: {found:?}"
        );
    }

    /// A front matter whose `name:` holds nothing, or only empty
    /// quotes: an empty value is no value, and the folder's name
    /// stands in, as when the line is not there.
    #[test]
    fn an_empty_name_leaves_the_folder_s_name() {
        let dir = TestDir::new();
        let root = dir.file("root");
        let bare = skill(
            &root,
            "bare",
            b"---\nname:\ndescription: the bare one.\n---\n\nbody\n",
        );
        let empty_quotes = skill(
            &root,
            "empty-quotes",
            b"---\nname: \"\"\ndescription: the empty-quoted one.\n---\n\nbody\n",
        );
        let found = list(&[root]);
        assert_eq!(
            found,
            vec![
                format!("- bare: the bare one. ({})", bare.display()),
                format!(
                    "- empty-quotes: the empty-quoted one. ({})",
                    empty_quotes.display()
                ),
            ],
            "the folder's name stands in: {found:?}"
        );
    }

    /// A block under `name:`: the skill is listed under the line the
    /// block holds, the same rule a description takes.
    #[test]
    fn a_block_under_name_lists_the_skill_under_its_word() {
        let dir = TestDir::new();
        let root = dir.file("root");
        let path = skill(
            &root,
            "named",
            b"---\nname: >\n  the folded name\n---\n\nbody\n",
        );
        let found = list(&[root]);
        assert_eq!(
            found,
            vec![format!("- the folded name ({})", path.display())],
            "the block under the name: {found:?}"
        );
    }

    /// Quotes come off only as one pair around the text: a value whose
    /// inside holds a quote of its own kind is not one pair, and is
    /// listed as written.
    #[test]
    fn quotes_come_off_only_as_one_pair_around_the_text() {
        let dir = TestDir::new();
        let root = dir.file("root");
        let double = skill(
            &root,
            "double",
            b"---\nname: double\ndescription: \"a\" extra\"\n---\n\nbody\n",
        );
        let single = skill(
            &root,
            "single",
            b"---\nname: single\ndescription: 'it's'\n---\n\nbody\n",
        );
        let found = list(&[root]);
        assert_eq!(
            found,
            vec![
                format!("- double: \"a\" extra\" ({})", double.display()),
                format!("- single: 'it's' ({})", single.display()),
            ],
            "as written: {found:?}"
        );
    }

    /// A block does not eat the key line it stops at: a folded
    /// description followed by `name: greet` lists the skill under
    /// `greet`, with the description, not under its folder's name.
    #[test]
    fn a_block_leaves_the_key_line_after_it() {
        let dir = TestDir::new();
        let root = dir.file("root");
        let path = skill(
            &root,
            "misnamed",
            b"---\ndescription: >\n  The description of the skill.\nname: greet\n---\n\nbody\n",
        );
        let found = list(&[root]);
        assert_eq!(
            found,
            vec![format!(
                "- greet: The description of the skill. ({})",
                path.display()
            )],
            "the key line after the block is read: {found:?}"
        );
    }

    /// The same the other way round: a block under `name:` followed by
    /// a `description:` line lists both.
    #[test]
    fn a_block_under_name_leaves_the_description_line() {
        let dir = TestDir::new();
        let root = dir.file("root");
        let path = skill(
            &root,
            "kept",
            b"---\nname: >\n  the folded name\ndescription: the second.\n---\n\nbody\n",
        );
        let found = list(&[root]);
        assert_eq!(
            found,
            vec![format!(
                "- the folded name: the second. ({})",
                path.display()
            )],
            "the description line after the name block is read: {found:?}"
        );
    }

    /// A folded description (`>` with indented lines under it), a
    /// quoted one, and a literal block (`|`): each is listed with the
    /// description a person would read, the lines of a block joined
    /// with one space, the quotes gone.
    #[test]
    fn a_folded_or_quoted_description_is_taken_as_a_person_reads_it() {
        let dir = TestDir::new();
        let root = dir.file("root");
        let folded = skill(
            &root,
            "folded",
            b"---\nname: folded\ndescription: >\n  The first line of it.\n  The second \
             line.\n---\n\nbody\n",
        );
        let literal = skill(
            &root,
            "literal",
            b"---\nname: literal\ndescription: |\n  The literal one.\n  Its second \
             line.\n---\n\nbody\n",
        );
        let quoted = skill(
            &root,
            "quoted",
            b"---\nname: quoted\ndescription: \"The quoted one.\"\n---\n\nbody\n",
        );
        let found = list(&[root]);
        assert_eq!(
            found,
            vec![
                format!(
                    "- folded: The first line of it. The second line. ({})",
                    folded.display()
                ),
                format!(
                    "- literal: The literal one. Its second line. ({})",
                    literal.display()
                ),
                format!("- quoted: The quoted one. ({})", quoted.display()),
            ],
            "each as a person reads it: {found:?}"
        );
    }

    /// A skill directory with no `SKILL.md` in it lists nothing, and
    /// so does a directory with no skills in it at all.
    #[test]
    fn nothing_to_list_where_no_skill_file_is() {
        let dir = TestDir::new();
        let root = dir.file("root");
        std::fs::create_dir_all(root.join(".agents").join("skills").join("empty"))
            .expect("the skill directory without its file is made");
        let found = list(&[root]);
        assert_eq!(found, Vec::<String>::new(), "nothing to list: {found:?}");
    }

    /// A skill folder that is a link to a folder above the root, with
    /// a `SKILL.md` in it, is not listed.
    #[test]
    fn a_skill_folder_that_is_a_link_out_of_the_range_is_not_listed() {
        let dir = TestDir::new();
        let root = dir.file("root");
        std::fs::create_dir_all(root.join(".agents").join("skills"))
            .expect("the skills directory is made");
        let outside = dir.file("outside").join("greet");
        std::fs::create_dir_all(&outside).expect("the folder above is made");
        std::fs::write(
            outside.join("SKILL.md"),
            front_matter_text("greet", "the skill above the root."),
        )
        .expect("the skill's file is written");
        std::os::unix::fs::symlink(&outside, root.join(".agents").join("skills").join("greet"))
            .expect("the link is made");

        let found = list(&[root]);
        assert_eq!(
            found,
            Vec::<String>::new(),
            "the link out is not listed: {found:?}"
        );
    }

    /// A `SKILL.md` that is a link to a file above the root is not
    /// listed.
    #[test]
    fn a_skill_file_that_is_a_link_out_of_the_range_is_not_listed() {
        let dir = TestDir::new();
        let outside = dir.file("outside");
        std::fs::create_dir_all(&outside).expect("the directory above is made");
        let skill_file = outside.join("skill.md");
        std::fs::write(
            &skill_file,
            front_matter_text("greet", "the file above the root."),
        )
        .expect("the file above is written");
        let greet = dir
            .file("root")
            .join(".agents")
            .join("skills")
            .join("greet");
        std::fs::create_dir_all(&greet).expect("the skill's directory is made");
        std::os::unix::fs::symlink(&skill_file, greet.join("SKILL.md")).expect("the link is made");

        let found = list(&[dir.file("root")]);
        assert_eq!(
            found,
            Vec::<String>::new(),
            "the link out is not listed: {found:?}"
        );
    }

    /// A skill in the middle, behind the link, is listed: its real
    /// path is under the real path of the middle, a directory of the
    /// range.
    #[test]
    fn a_skill_in_a_middle_directory_behind_a_link_is_listed() {
        let dir = TestDir::new();
        let (directories, middle) = a_range_with_a_middle_link(&dir);
        let skill_dir = middle.join(".agents").join("skills").join("greet");
        std::fs::create_dir_all(&skill_dir).expect("the skill's directory is made");
        let skill_file = skill_dir.join("SKILL.md");
        std::fs::write(
            &skill_file,
            "---\nname: greet\ndescription: the middle's skill.\n---\n\nbody\n",
        )
        .expect("the skill's file is written");

        let found = list(&directories);
        assert_eq!(
            found,
            vec![format!(
                "- greet: the middle's skill. ({})",
                skill_file.display()
            )],
            "a skill of the range is listed: {found:?}"
        );
    }

    /// A `SKILL.md` behind the middle's link that leads to a file
    /// under no real path of the range is not listed.
    #[test]
    fn a_skill_behind_a_middle_link_out_of_the_range_is_not_listed() {
        let dir = TestDir::new();
        let (directories, middle) = a_range_with_a_middle_link(&dir);
        let secret = dir.file("secret.md");
        std::fs::write(&secret, "the secret's text\n").expect("the file above is written");
        let skill_dir = middle.join(".agents").join("skills").join("greet");
        std::fs::create_dir_all(&skill_dir).expect("the skill's directory is made");
        let skill_file = skill_dir.join("SKILL.md");
        std::os::unix::fs::symlink(&secret, &skill_file).expect("the link is made");

        let found = list(&directories);
        assert_eq!(
            found,
            Vec::<String>::new(),
            "the link out is not listed: {found:?}"
        );
    }

    /// A `SKILL.md` that is a link whose target is gone is a file that
    /// cannot be read: listed under its folder's name, no description.
    #[test]
    fn a_skill_file_whose_link_target_is_gone_is_still_listed() {
        let dir = TestDir::new();
        let root = dir.file("root");
        let greet = root.join(".agents").join("skills").join("greet");
        std::fs::create_dir_all(&greet).expect("the skill's directory is made");
        let skill_file = greet.join("SKILL.md");
        std::os::unix::fs::symlink(dir.file("nowhere"), &skill_file).expect("the link is made");

        let found = list(&[root]);
        assert_eq!(
            found,
            vec![format!("- greet ({})", skill_file.display())],
            "the folder's name, no description: {found:?}"
        );
    }

    /// A skill folder that is a link whose target is gone is still not
    /// listed: the file behind it cannot be asked about.
    #[test]
    fn a_skill_folder_whose_link_target_is_gone_is_not_listed() {
        let dir = TestDir::new();
        let root = dir.file("root");
        std::fs::create_dir_all(root.join(".agents").join("skills"))
            .expect("the skills directory is made");
        std::os::unix::fs::symlink(
            dir.file("nowhere"),
            root.join(".agents").join("skills").join("greet"),
        )
        .expect("the link is made");

        let found = list(&[root]);
        assert_eq!(
            found,
            Vec::<String>::new(),
            "the broken folder is not listed: {found:?}"
        );
    }

    /// A front matter that runs past the cap before its closing marker
    /// is not used: the head holds no second marker, and the skill is
    /// listed with its folder's name and no description.
    #[test]
    fn a_front_matter_past_the_cap_is_not_used() {
        let dir = TestDir::new();
        let root = dir.file("root");
        let mut file = b"---\nname: given\ndescription: ".to_vec();
        file.extend_from_slice(&[b'a'; CAP]);
        file.extend_from_slice(b"\n---\n\nbody\n");
        let path = skill(&root, "past", &file);

        let found = list(&[root]);
        assert_eq!(
            found,
            vec![format!("- past ({})", path.display())],
            "the folder's name, no description: {found:?}"
        );
    }

    /// The edge the extra byte holds: a front matter whose closing
    /// marker ends on the last byte of the head is found, and the
    /// skill is listed with its description.
    #[test]
    fn a_closing_marker_on_the_extra_byte_is_found() {
        let dir = TestDir::new();
        let root = dir.file("root");
        let mut file = b"---\nname: edge\ndescription: the edge one.\n".to_vec();
        let filler = CAP + 1 - file.len() - 4;
        file.extend_from_slice(&vec![b'a'; filler]);
        file.extend_from_slice(b"\n---");
        assert_eq!(file.len(), CAP + 1, "the marker ends on the extra byte");
        let path = skill(&root, "edge", &file);

        let found = list(&[root]);
        assert_eq!(
            found,
            vec![format!("- edge: the edge one. ({})", path.display())],
            "the marker within the head: {found:?}"
        );
    }
}
