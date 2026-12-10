//! The `AGENTS.md` files of the directories the walk looks at, each
//! behind a header line `# From: <path>`, the top one first.
//!
//! Every file here was dropped in by a person or by another tool, so
//! none of it is trusted: there is no indexing on its lines, and text
//! that is not UTF-8 is skipped with a line in the header.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::io::Read;
use std::path::{Path, PathBuf};

use crate::find;

/// The most taken from one file: 64 KiB (SPEC-instructions.md, P24).
pub const CAP: usize = 65_536;

/// The line under the header of a cut file.
const CUT_NOTE: &str = "Cut at 64 KiB; the rest is left out.";

/// The line in the place of the text of a file that is not UTF-8.
const NOT_UTF8_NOTE: &str = "Not UTF-8; the file is skipped.";

/// The line in the place of the text of a file that cannot be read.
const UNREADABLE_NOTE: &str = "The file could not be read; it is skipped.";

/// The line in the place of the text of a file whose link leads
/// outside the range.
const OUTSIDE_NOTE: &str = "A link to a file outside the range; the file is skipped.";

/// The `AGENTS.md` files of the directories, in the order the
/// directories come in, one piece each: the header line, then the
/// text. A file over [`CAP`] is cut there, and a line under its header
/// says so; a file that is not UTF-8 is skipped, and a line in the
/// place of its text says so; a file that cannot be read is skipped
/// the same way, and so is a link at the last step of the path whose
/// target is gone; a file whose link leads outside the range is not
/// read, and a line in the place of its text says so. A directory in
/// the file's name whose contents cannot be looked into gives no
/// piece at all: it is no file, and nothing is said about it.
pub fn read(directories: &[PathBuf]) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    for directory in directories {
        let path = directory.join("AGENTS.md");
        // A link at the last step of the path whose target is gone is
        // a file that cannot be read, before the range check: its real
        // path cannot be had, and the outside is not true of it. A
        // link whose target is a directory, and a directory with the
        // file's name, are skipped as ever.
        if std::fs::symlink_metadata(&path)
            .map(|entry| entry.file_type().is_symlink())
            .unwrap_or(false)
            && std::fs::canonicalize(&path).is_err()
        {
            files.push(piece(&path, Some(UNREADABLE_NOTE), None));
            continue;
        }
        if !path.is_file() {
            continue;
        }
        if !find::contains(directories, &path) {
            files.push(piece(&path, Some(OUTSIDE_NOTE), None));
            continue;
        }
        let bytes = match std::fs::File::open(&path).and_then(|mut file| take(&mut file)) {
            Ok(bytes) => bytes,
            Err(_) => {
                files.push(piece(&path, Some(UNREADABLE_NOTE), None));
                continue;
            }
        };
        match text_of(&bytes) {
            Some((text, cut)) => {
                let note = cut.then_some(CUT_NOTE);
                files.push(piece(&path, note, Some(text)));
            }
            None => files.push(piece(&path, Some(NOT_UTF8_NOTE), None)),
        }
    }
    files
}

/// One file's piece: the header, then the note under it when there is
/// one, then the text when there is any. The text stands as the file
/// holds it, newline and all; the note is followed by a newline only
/// when a text follows it.
fn piece(path: &Path, note: Option<&str>, text: Option<&str>) -> String {
    let mut out = format!("# From: {}\n", path.display());
    if let Some(note) = note {
        out.push_str(note);
        if text.is_some() {
            out.push('\n');
        }
    }
    if let Some(text) = text {
        out.push_str(text);
    }
    out
}

/// At most the head of a file: [`CAP`] and one byte more, the extra
/// byte there to know that there is more. The whole file is never
/// asked of the disk.
///
/// # Errors
/// When the reader fails.
pub(crate) fn take(reader: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let mut head = Vec::new();
    let limit = (CAP as u64).saturating_add(1);
    reader.take(limit).read_to_end(&mut head)?;
    Ok(head)
}

/// The text of `bytes`, and whether the cap cut it, or none when the
/// bytes are not UTF-8. A cut that tears a character apart at the edge
/// leaves the torn bytes out with the rest; a whole file that ends in
/// an incomplete sequence is not UTF-8, the same as any other.
fn text_of(bytes: &[u8]) -> Option<(&str, bool)> {
    let cut = bytes.len() > CAP;
    let mut taken = if cut { CAP } else { bytes.len() };
    loop {
        let (head, _) = bytes.split_at(taken);
        match std::str::from_utf8(head) {
            Ok(text) => return Some((text, cut)),
            Err(error) => match error.error_len() {
                // An incomplete sequence at the end of the taken
                // bytes: only a cut can leave one there, and the torn
                // bytes go out with the rest. The step back strictly
                // shortens the head, so the loop ends.
                None if cut => taken = error.valid_up_to(),
                _ => return None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CAP, CUT_NOTE, NOT_UTF8_NOTE, UNREADABLE_NOTE, read, take};
    use crate::find;
    use crate::testdir::{TestDir, a_range_with_a_middle_link};
    use std::io::Read;
    use std::path::Path;

    /// The directory that holds the one `AGENTS.md` of the test.
    fn beside(agents: &Path) -> Vec<std::path::PathBuf> {
        vec![
            agents
                .parent()
                .expect("the file sits in a directory")
                .to_path_buf(),
        ]
    }

    /// The `AGENTS.md` of a root and one below it, and the `.git` of
    /// the root, so the walk of the working directory below stops
    /// there: the two pieces come back, the top one first, each with
    /// its header and path.
    #[test]
    fn a_root_and_one_below_read_the_top_one_first() {
        let dir = TestDir::new();
        let root = dir.file("root");
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).expect("the test's directories are made");
        std::fs::write(root.join(".git"), "gitdir: elsewhere\n").expect("the .git file is written");
        let root_agents = root.join("AGENTS.md");
        let sub_agents = sub.join("AGENTS.md");
        std::fs::write(&root_agents, "the root's text\n").expect("the root file is written");
        std::fs::write(&sub_agents, "the sub's text\n").expect("the sub file is written");

        let found = read(&find::directories(&sub));
        assert_eq!(
            found,
            vec![
                format!("# From: {}\nthe root's text\n", root_agents.display()),
                format!("# From: {}\nthe sub's text\n", sub_agents.display()),
            ],
            "the top one first, each with its header: {found:?}"
        );
    }

    /// A file over the cap is cut at it, and a line under the header
    /// says so; a file of exactly the cap is not cut.
    #[test]
    fn a_file_over_the_cap_is_cut_and_a_line_says_so() {
        let dir = TestDir::new();
        let agents = dir.file("AGENTS.md");
        std::fs::write(&agents, "a".repeat(CAP + 1)).expect("the over-cap file is written");
        let found = read(&beside(&agents));
        assert_eq!(
            found,
            vec![format!(
                "# From: {}\n{CUT_NOTE}\n{}",
                agents.display(),
                "a".repeat(CAP)
            )],
            "the cap's worth, behind the note: {found:?}"
        );

        // A file of exactly the cap is not cut, and carries no note.
        std::fs::write(&agents, "a".repeat(CAP)).expect("the at-cap file is written");
        let found = read(&beside(&agents));
        assert_eq!(
            found,
            vec![format!("# From: {}\n{}", agents.display(), "a".repeat(CAP))],
            "the whole file, no note: {found:?}"
        );
    }

    /// A cut that tears a character apart at the edge leaves the torn
    /// bytes out, and the rest of the cap's worth is still text: a
    /// three-byte character whose first byte sits at the cap's edge.
    #[test]
    fn a_cut_that_tears_a_character_leaves_the_torn_bytes_out() {
        let dir = TestDir::new();
        let agents = dir.file("AGENTS.md");
        // The cap's edge minus one byte, then a three-byte character:
        // the cut keeps its first byte, which is no character of its
        // own, so that byte goes out with the rest.
        let mut whole = "a".repeat(CAP - 1);
        whole.push('口');
        assert_eq!(whole.len(), CAP + 2, "the file is over the cap");
        std::fs::write(&agents, &whole).expect("the torn file is written");
        let found = read(&beside(&agents));
        assert_eq!(
            found,
            vec![format!(
                "# From: {}\n{CUT_NOTE}\n{}",
                agents.display(),
                "a".repeat(CAP - 1)
            )],
            "the torn byte is out, the text before it stands: {found:?}"
        );
    }

    /// The same tear with a four-byte character: the cut keeps its
    /// first two bytes, which are no character of their own, so they
    /// go out with the rest.
    #[test]
    fn a_cut_that_tears_a_four_byte_character_leaves_the_torn_bytes_out() {
        let dir = TestDir::new();
        let agents = dir.file("AGENTS.md");
        let mut whole = "a".repeat(CAP - 2);
        whole.push('\u{1F600}');
        assert_eq!(whole.len(), CAP + 2, "the file is over the cap");
        std::fs::write(&agents, &whole).expect("the torn file is written");
        let found = read(&beside(&agents));
        assert_eq!(
            found,
            vec![format!(
                "# From: {}\n{CUT_NOTE}\n{}",
                agents.display(),
                "a".repeat(CAP - 2)
            )],
            "the torn bytes are out, the text before them stands: {found:?}"
        );
    }

    /// A file that is not UTF-8 is skipped, and a line in the place of
    /// its text says so: the header and the note, and no text.
    #[test]
    fn a_file_that_is_not_utf8_is_skipped_and_a_line_says_so() {
        let dir = TestDir::new();
        let agents = dir.file("AGENTS.md");
        std::fs::write(&agents, [0xFF, 0xFE, b'a']).expect("the file is written");
        let found = read(&beside(&agents));
        assert_eq!(
            found,
            vec![format!("# From: {}\n{NOT_UTF8_NOTE}", agents.display())],
            "the note in the place of the text: {found:?}"
        );
    }

    /// The middle's own `AGENTS.md` is read, with its text: its real
    /// path is under the real path of the middle, a directory of the
    /// range, whatever the two ends' real paths say.
    #[test]
    fn an_agents_md_in_a_middle_directory_behind_a_link_is_read() {
        let dir = TestDir::new();
        let (directories, middle) = a_range_with_a_middle_link(&dir);
        let agents = middle.join("AGENTS.md");
        std::fs::write(&agents, "the middle's text\n").expect("the middle file is written");
        let found = read(&directories);
        assert_eq!(
            found,
            vec![format!("# From: {}\nthe middle's text\n", agents.display())],
            "a file of the range is read: {found:?}"
        );
    }

    /// A link from the middle to a file that is under no real path of
    /// the range is refused: the header and the outside line.
    #[test]
    fn an_agents_md_behind_a_middle_link_out_of_the_range_is_refused() {
        let dir = TestDir::new();
        let (directories, middle) = a_range_with_a_middle_link(&dir);
        let secret = dir.file("secret.txt");
        std::fs::write(&secret, "the secret's text\n").expect("the file above is written");
        let agents = middle.join("AGENTS.md");
        std::os::unix::fs::symlink(&secret, &agents).expect("the link is made");

        let found = read(&directories);
        assert_eq!(
            found,
            vec![format!(
                "# From: {}\n{}",
                agents.display(),
                super::OUTSIDE_NOTE
            )],
            "the link out is refused: {found:?}"
        );
    }

    /// An `AGENTS.md` at the root that is a link to a file above the
    /// root: the header and the outside line, and no word of the
    /// target's text.
    #[test]
    fn an_agents_md_that_is_a_link_out_of_the_range_is_not_read() {
        let dir = TestDir::new();
        let root = dir.file("root");
        std::fs::create_dir_all(&root).expect("the root is made");
        let secret = dir.file("secret.txt");
        std::fs::write(&secret, "the secret's text\n").expect("the file above is written");
        let agents = root.join("AGENTS.md");
        std::os::unix::fs::symlink(&secret, &agents).expect("the link is made");

        let found = read(&[root]);
        assert_eq!(
            found,
            vec![format!(
                "# From: {}\n{}",
                agents.display(),
                super::OUTSIDE_NOTE
            )],
            "the target's text is not read: {found:?}"
        );
    }

    /// An `AGENTS.md` that is a link to a file in its own directory is
    /// read, with its text: the check refuses the links that leave the
    /// range, not the links that stay in it.
    #[test]
    fn an_agents_md_that_is_a_link_inside_the_range_is_read() {
        let dir = TestDir::new();
        let root = dir.file("root");
        std::fs::create_dir_all(&root).expect("the root is made");
        let real = root.join("real.md");
        std::fs::write(&real, "the real text\n").expect("the file is written");
        let agents = root.join("AGENTS.md");
        std::os::unix::fs::symlink(&real, &agents).expect("the link is made");

        let found = read(&[root]);
        assert_eq!(
            found,
            vec![format!("# From: {}\nthe real text\n", agents.display())],
            "the link inside is read: {found:?}"
        );
    }

    /// A reader that counts the bytes asked of it, and fails once more
    /// than the head were asked: the head is the cap's worth and one
    /// byte, and the rest of the file is never asked of the disk.
    struct Counting {
        inner: std::io::Cursor<Vec<u8>>,
        asked: usize,
    }

    impl Read for Counting {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.asked = self.asked.saturating_add(buf.len());
            if self.asked > CAP + 1 {
                panic!(
                    "more than the head was asked of the reader: {} bytes",
                    self.asked
                );
            }
            Read::read(&mut self.inner, buf)
        }
    }

    /// A reader over three times the cap: the head comes back whole,
    /// the cap's worth and one byte more, and the reader was never
    /// asked for the rest.
    #[test]
    fn the_head_is_read_and_not_the_whole_file() {
        let big = vec![b'a'; CAP * 3];
        let mut reader = Counting {
            inner: std::io::Cursor::new(big.clone()),
            asked: 0,
        };
        let head = take(&mut reader).expect("the head is read");
        assert_eq!(head.len(), CAP + 1, "the cap's worth and one more");
        assert_eq!(
            head,
            big.get(..CAP + 1)
                .expect("the file is longer than the cap")
                .to_vec(),
            "the head is the file's own head"
        );
    }

    /// The cap is the spec's number, 64 KiB (SPEC-instructions.md,
    /// P24): one assertion, so the constant cannot drift a byte either
    /// way while the tests that build their expectations out of it
    /// stay green.
    #[test]
    fn the_cap_is_64_kib() {
        assert_eq!(CAP, 65_536);
    }

    /// An `AGENTS.md` that is a link whose target is gone is a file
    /// that cannot be read: the header and the unreadable note, not
    /// silence.
    #[test]
    fn an_agents_md_whose_link_target_is_gone_is_unreadable() {
        let dir = TestDir::new();
        let root = dir.file("root");
        std::fs::create_dir_all(&root).expect("the root is made");
        let agents = root.join("AGENTS.md");
        std::os::unix::fs::symlink(dir.file("nowhere"), &agents).expect("the link is made");

        let found = read(&[root]);
        assert_eq!(
            found,
            vec![format!("# From: {}\n{UNREADABLE_NOTE}", agents.display())],
            "the note in the place of the text: {found:?}"
        );
    }

    /// The shapes that are skipped, as they ever were: a link whose
    /// target is a directory, and a directory with the file's name.
    #[test]
    fn a_directory_in_the_file_s_name_is_skipped() {
        let dir = TestDir::new();
        let other = dir.file("other-dir");
        std::fs::create_dir_all(&other).expect("the other directory is made");
        let root = dir.file("root");
        std::fs::create_dir_all(&root).expect("the root is made");
        std::os::unix::fs::symlink(&other, root.join("AGENTS.md"))
            .expect("the link to the directory is made");
        std::fs::create_dir(dir.file("root-b")).expect("the second root is made");
        std::fs::create_dir(dir.file("root-b").join("AGENTS.md"))
            .expect("the directory with the file's name is made");

        assert!(read(&[root]).is_empty(), "a link to a directory is skipped");
        assert!(
            read(&[dir.file("root-b")]).is_empty(),
            "a directory with the file's name is skipped"
        );
    }

    /// A file that cannot be read is skipped with a line: the header
    /// and the note. The mode is restored when the test ends, success
    /// or failure; when the test can read the file anyway (the process
    /// runs as root), it says so and passes: that is not a failure.
    #[test]
    fn a_file_that_cannot_be_read_is_skipped_with_a_line() {
        use std::os::unix::fs::PermissionsExt;

        /// Restores the mode when the test ends.
        struct ModeBack(std::path::PathBuf);

        impl Drop for ModeBack {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o644));
            }
        }

        let dir = TestDir::new();
        let agents = dir.file("AGENTS.md");
        std::fs::write(&agents, "the text\n").expect("the file is written");
        let mut permissions = std::fs::metadata(&agents)
            .expect("the file is there")
            .permissions();
        permissions.set_mode(0o0);
        std::fs::set_permissions(&agents, permissions).expect("the mode is set");
        let _mode_back = ModeBack(agents.clone());
        if std::fs::File::open(&agents).is_ok() {
            // The test can read the file anyway: the process runs as
            // root, and a mode of 0 keeps nothing from it.
            println!("the file is readable anyway; the process runs as root");
            return;
        }
        let found = read(&beside(&agents));
        assert_eq!(
            found,
            vec![format!("# From: {}\n{UNREADABLE_NOTE}", agents.display())],
            "the note in the place of the text: {found:?}"
        );
    }
}
