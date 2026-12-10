//! The directories `AGENTS.md` files and skills are looked for in:
//! from the root of the repository the working directory is in, down
//! to the working directory itself.
//!
//! The root is found by walking upward and taking the first directory
//! that holds a `.git` entry, a file or a directory (a worktree and a
//! submodule keep a file). Any `.git` entry stops the walk, whatever
//! it is and whether its target is there: a link whose target is gone
//! still says that a repository starts here. A `.git` above that one
//! is not looked past, and no `git` command is run
//! (SPEC-instructions.md, "What is read, in order"). With no `.git`
//! anywhere above, the working directory is the root.

use std::path::{Path, PathBuf};

/// The directories to look in, the top one first: from the first
/// ancestor of `working` that holds a `.git` entry down to `working`
/// itself. With no `.git` in any ancestor, `working` alone.
pub fn directories(working: &Path) -> Vec<PathBuf> {
    range(
        &working
            .ancestors()
            .map(Path::to_path_buf)
            .collect::<Vec<_>>(),
    )
}

/// The range of the walk, given the directories to walk over, the
/// working directory first: from the first of them that holds a `.git`
/// entry down to the last, the top one first. With no `.git` in the
/// list, the first one alone.
///
/// The public function walks the real ancestors of the working
/// directory and hands the list to this one. A test hands its own list
/// in, so that the case with no `.git` anywhere is tested even though
/// the test directories of this crate sit inside a checkout that has a
/// `.git` above them: no disk under this checkout can show that case.
fn range(ancestors: &[PathBuf]) -> Vec<PathBuf> {
    // The directories walked over so far, the working directory first.
    // The walk stops at the first `.git` entry it meets, and that
    // directory, the root, ends up last on the list: reversing gives
    // the top one first.
    let mut walked: Vec<PathBuf> = Vec::new();
    for directory in ancestors {
        walked.push(directory.clone());
        // Any `.git` entry stops the walk, whatever it is and whether
        // its target is there: `symlink_metadata` asks about the entry
        // itself, so a link whose target is gone is one too. Only "not
        // found" lets the walk go up; any other error ends it at this
        // directory, because the boundary is there to keep what is
        // above out, and where a directory cannot be looked into,
        // "what is above" cannot be told apart.
        match directory.join(".git").symlink_metadata() {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => {
                walked.reverse();
                return walked;
            }
        }
    }
    // No `.git` in the list: the working directory alone.
    match ancestors.first() {
        Some(working) => vec![working.clone()],
        None => Vec::new(),
    }
}

/// Whether `path` is inside the range, as the disk has it: the real
/// path of the file, what `canonicalize` gives, is under the real
/// path of any directory of the range. Any directory, not only the
/// two ends: a link can sit in the middle of the range, and the
/// middle's real path is under neither end's, while the files behind
/// it are the range's own. A real path that cannot be read (a link
/// whose target is gone) is outside.
///
/// This is where the check lives because this module knows the range;
/// the two readers call this one function. The two agree for a path
/// that exists and is UTF-8; the policy's lookup also covers a path
/// that does not fully exist, which this function is never handed.
/// Whole paths only come here, and each is judged by its real path, a
/// name that is not UTF-8 included: the skills reader hands every
/// entry of a `.agents/skills` folder over as it is named, and on a
/// system that allows such a name, such a path is judged the same way.
/// The policy's lookup, the other way round, finds no rule for a real
/// path that is not UTF-8.
pub fn contains(directories: &[PathBuf], path: &Path) -> bool {
    let real = match std::fs::canonicalize(path) {
        Ok(real) => real,
        Err(_) => return false,
    };
    directories.iter().any(|edge| {
        std::fs::canonicalize(edge)
            .map(|edge| real.starts_with(edge))
            .unwrap_or(false)
    })
}

#[cfg(test)]
mod tests {
    use super::{directories, range};
    use crate::testdir::TestDir;
    use std::path::PathBuf;

    /// Makes `root`, `root/mid` and `root/mid/leaf` under a fresh
    /// directory, and hands the three paths back, the top one first.
    fn levels(dir: &TestDir, root: &str) -> (PathBuf, PathBuf, PathBuf) {
        let top = dir.file(root);
        let mid = top.join("mid");
        let leaf = mid.join("leaf");
        std::fs::create_dir_all(&leaf).expect("the test's directories are made");
        (top, mid, leaf)
    }

    /// No `.git` in the directories walked over: one directory, the
    /// working directory, though a file sits in the one above it. The
    /// rule is asked of the list-taking function, for the reason its
    /// comment gives: no disk under this checkout can show the case.
    #[test]
    fn no_git_anywhere_gives_the_working_directory_alone() {
        let dir = TestDir::new();
        let (top, mid, leaf) = levels(&dir, "plain");
        std::fs::write(top.join("notes.md"), "a file, but no .git\n")
            .expect("the file above is written");
        let found = range(&[leaf.clone(), mid, top]);
        assert_eq!(found, vec![leaf], "the working directory alone: {found:?}");
    }

    /// A `.git` two directories up: three directories, the top one
    /// first, through the public function over real ancestors.
    #[test]
    fn a_git_two_directories_up_gives_three_directories_the_top_one_first() {
        let dir = TestDir::new();
        let (top, mid, leaf) = levels(&dir, "repo");
        std::fs::write(top.join(".git"), "gitdir: elsewhere\n").expect("the .git file is written");
        let found = directories(&leaf);
        assert_eq!(found, vec![top, mid, leaf], "the top one first: {found:?}");
    }

    /// A `.git` file counts as an entry, and so does a `.git`
    /// directory: each stops the walk at its own directory.
    #[test]
    fn a_git_file_and_a_git_directory_each_stop_the_walk() {
        let dir = TestDir::new();

        // A `.git` file, the kind a worktree or a submodule keeps.
        let (file_root, file_mid, file_leaf) = levels(&dir, "file-root");
        std::fs::write(file_root.join(".git"), "gitdir: elsewhere\n")
            .expect("the .git file is written");
        let found = directories(&file_leaf);
        assert_eq!(
            found,
            vec![file_root, file_mid, file_leaf],
            "the file stops the walk: {found:?}"
        );

        // A `.git` directory, the kind a checkout keeps.
        let (dir_root, dir_mid, dir_leaf) = levels(&dir, "dir-root");
        std::fs::create_dir(dir_root.join(".git")).expect("the .git directory is made");
        let found = directories(&dir_leaf);
        assert_eq!(
            found,
            vec![dir_root, dir_mid, dir_leaf],
            "the directory stops the walk: {found:?}"
        );
    }

    /// Two `.git` entries, one above the other: the lower one is the
    /// root, and the directories above it are not looked at.
    #[test]
    fn two_git_entries_the_lower_one_is_the_root() {
        let dir = TestDir::new();
        let (top, mid, leaf) = levels(&dir, "nested");
        std::fs::create_dir(top.join(".git")).expect("the upper .git is made");
        std::fs::write(mid.join(".git"), "gitdir: elsewhere\n").expect("the lower .git is written");
        let found = directories(&leaf);
        assert_eq!(
            found,
            vec![mid, leaf],
            "the lower one is the root: {found:?}"
        );
        assert!(
            !found.contains(&top),
            "the directories above the lower root are not looked at: {found:?}"
        );
    }

    /// An empty list of ancestors gives no directory: the walk of a
    /// working directory never hands one in, and the list-taking
    /// function says so rather than guessing.
    #[test]
    fn an_empty_list_gives_no_directory() {
        assert!(range(&[]).is_empty());
    }

    /// A `.git` that is a link whose target is gone still stops the
    /// walk: two directories up, with a `.git` above it, the walk stops
    /// at the broken link's directory, and the top one is not in the
    /// list. A `.git` entry says that a repository starts here even
    /// when it is broken, and the boundary is there to keep what is
    /// above out.
    #[test]
    fn a_git_link_whose_target_is_gone_still_stops_the_walk() {
        let dir = TestDir::new();
        let (top, mid, leaf) = levels(&dir, "broken");
        std::fs::create_dir(top.join(".git")).expect("the upper .git is made");
        std::os::unix::fs::symlink(dir.file("nowhere"), mid.join(".git"))
            .expect("the broken link is made");
        let found = directories(&leaf);
        assert_eq!(
            found,
            vec![mid, leaf],
            "the broken link is the root: {found:?}"
        );
    }

    /// A directory that cannot be asked about ends the walk: `mid` at
    /// mode 0, with a `.git` above it, and the range is the working
    /// directory alone, since its own `.git` cannot be asked about
    /// through `mid`. The boundary is there to keep what is above out,
    /// and where a directory cannot be looked into, "what is above"
    /// cannot be told apart. The mode is restored when the test ends,
    /// so the tree can be removed; when the process can look through
    /// the mode anyway (it runs as root), the test says so and passes.
    #[test]
    fn a_directory_that_cannot_be_asked_about_ends_the_walk() {
        use std::os::unix::fs::PermissionsExt;

        /// Restores the mode when the test ends.
        struct ModeBack(std::path::PathBuf);

        impl Drop for ModeBack {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }

        let dir = TestDir::new();
        let (top, mid, leaf) = levels(&dir, "locked");
        std::fs::create_dir(top.join(".git")).expect("the upper .git is made");
        let mut permissions = std::fs::metadata(&mid)
            .expect("the directory is there")
            .permissions();
        permissions.set_mode(0o0);
        std::fs::set_permissions(&mid, permissions).expect("the mode is set");
        let _mode_back = ModeBack(mid.clone());
        if std::fs::metadata(&leaf).is_ok() {
            // The process looks through the mode anyway: it runs as
            // root, and a mode of 0 keeps nothing from it.
            println!("the directory is readable anyway; the process runs as root");
            return;
        }
        let found = directories(&leaf);
        assert_eq!(found, vec![leaf], "the walk ends at `leaf`: {found:?}");
    }
}
