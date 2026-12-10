//! The temporary directory of a test.
//!
//! Built only for tests: the module sits behind `#[cfg(test)]` in
//! `lib.rs`. A test's files are made in a fresh directory that is
//! removed when the value drops, so no test sees another test's files.
//!
//! Copied from `crates/omatik-policy/src/testdir.rs`, the copy the last
//! review improved. The spec gives this crate no dependency on another
//! adapter, so the helper is a copy here, not a call: a test's
//! directories are made beside the test binary, and no variable of the
//! machine is read.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// A fresh temporary directory, removed when the value drops.
///
/// It is made in the directory that holds the test binary: the parent
/// of what `current_exe()` gives, the directory cargo built the test
/// binary in, under the workspace's `target/` unless the target
/// directory is set somewhere else. That directory is cargo's, made
/// for the files of the build, and `cargo clean` takes it away with
/// the rest. No variable of the machine is read.
pub struct TestDir {
    path: PathBuf,
}

impl TestDir {
    /// Makes the directory.
    ///
    /// # Panics
    ///
    /// When the test binary's path is not known; when it has no parent
    /// directory; when a directory cannot be created for another
    /// reason than its name being taken already; or when a thousand
    /// names are taken already, the helper says so.
    pub fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let path = take_free_dir(next_candidate(&COUNTER), || next_candidate(&COUNTER));
        Self { path }
    }

    /// A path inside the directory.
    pub fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        // A directory that cannot be removed is not a test failure; the
        // next run makes a fresh one under a new name.
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// The directory that holds the test binary: the parent of what
/// `current_exe()` gives. Two test binaries of one crate
/// running at once sit in one such directory, and a directory name
/// carries the process id, so their names stay apart; the atomic
/// counter keeps the threads of one binary apart, and neither the
/// process id nor the counter reads a variable of the machine.
fn binary_dir() -> PathBuf {
    let exe = std::env::current_exe().expect("the test binary's path is known");
    exe.parent()
        .expect("the test binary's directory is known")
        .to_path_buf()
}

/// The next candidate path for a fresh temporary directory: the
/// directory that holds the test binary, a name that carries the
/// process id and the next value of the counter.
fn next_candidate(counter: &AtomicU64) -> PathBuf {
    let unique = counter.fetch_add(1, Ordering::Relaxed);
    binary_dir().join(format!(
        "omatik-instructions-{}-{unique}",
        std::process::id()
    ))
}

/// Makes the directory at `first`, or, when a name is taken already,
/// at the next candidate the given source offers, and returns the path
/// that was made. A run that was killed leaves its directory behind,
/// and a later process that draws the same process id would share it;
/// so a name that exists is never used.
fn take_free_dir(first: PathBuf, mut next: impl FnMut() -> PathBuf) -> PathBuf {
    let tries = 1_000;
    let mut candidate = first.clone();
    for _ in 0..tries {
        match std::fs::create_dir(&candidate) {
            Ok(()) => return candidate,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => candidate = next(),
            Err(error) => panic!(
                "a fresh temporary directory is created at {}: {error}",
                candidate.display()
            ),
        }
    }
    // Every candidate sits in one folder, so the first name's folder is
    // the folder the thousand names were tried in.
    let folder = first
        .parent()
        .map(|folder| folder.display().to_string())
        .unwrap_or_else(|| "a folder with no name of its own".to_owned());
    panic!("{tries} names for a fresh temporary directory in {folder} were taken already");
}

/// A tree with a link in the middle of the range: the root with its
/// `.git`, the middle directory behind a link to a folder outside the
/// root, and the working directory under the link. The range of the
/// walk hands itself back with the middle's path, top first, for the
/// tests of `AGENTS.md` files and of skills both.
pub(crate) fn a_range_with_a_middle_link(
    dir: &TestDir,
) -> (Vec<std::path::PathBuf>, std::path::PathBuf) {
    let root = dir.file("root");
    std::fs::create_dir_all(&root).expect("the root is made");
    std::fs::write(root.join(".git"), "gitdir: elsewhere\n").expect("the .git file is written");
    let elsewhere = dir.file("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("the folder the link names is made");
    let middle = root.join("between");
    std::os::unix::fs::symlink(&elsewhere, &middle).expect("the link is made");
    let working = middle.join("working");
    std::fs::create_dir_all(&working).expect("the working directory is made");
    (crate::find::directories(&working), middle)
}

#[cfg(test)]
mod tests {
    use super::{TestDir, binary_dir, take_free_dir};
    use std::sync::atomic::{AtomicU64, Ordering};

    /// A first candidate that exists already is passed over: the taker
    /// asks for the next candidate and makes the directory there.
    #[test]
    fn a_taken_first_candidate_is_passed_over_for_the_next_one() {
        /// Removes its directory when the test unwinds past it.
        struct RemoveDirOnDrop(std::path::PathBuf);
        impl Drop for RemoveDirOnDrop {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let beside = binary_dir();
        let name = |n: u64| {
            beside.join(format!(
                "omatik-instructions-taken-{}-{n}",
                std::process::id()
            ))
        };
        let first = name(NEXT.fetch_add(1, Ordering::Relaxed));
        std::fs::create_dir(&first).expect("the test's own directory is made");
        let second = name(NEXT.fetch_add(1, Ordering::Relaxed));
        // Two guards, one per directory, made before the first
        // assertion: a test that unwinds leaves no directory behind.
        let _first = RemoveDirOnDrop(first.clone());
        let _second = RemoveDirOnDrop(second.clone());
        let made = take_free_dir(first.clone(), || second.clone());
        assert_eq!(
            made, second,
            "the directory was made at the taken name {:?}",
            made
        );
    }

    /// A `TestDir` is made in the directory that holds the test
    /// binary, whatever cargo calls its target directory.
    #[test]
    fn a_test_dir_is_made_beside_the_test_binary() {
        let dir = TestDir::new();
        let exe = std::env::current_exe().expect("the test binary's path is known");
        let beside = exe.parent().expect("the test binary's directory is known");
        // A path inside the directory names the directory itself as
        // its parent, and the directory's parent is beside the binary.
        let inside = dir.file("probe");
        let inside = inside
            .parent()
            .expect("the parent of a path inside the directory");
        assert_eq!(
            inside.parent(),
            Some(beside),
            "the test directory {:?} is not made beside the test binary at {:?}",
            inside,
            beside
        );
    }

    /// A create error that is not a taken name panics with the path
    /// it tried: a candidate inside a file cannot be made, and the
    /// panic names it.
    #[test]
    #[should_panic(expected = "omatik-instructions-blocked-0")]
    fn a_create_error_that_is_not_a_taken_name_names_the_path_it_tried() {
        /// Removes its file when the test unwinds past it.
        struct RemoveOnDrop(std::path::PathBuf);
        impl Drop for RemoveOnDrop {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let beside = binary_dir();
        let file = beside.join(format!(
            "omatik-instructions-not-a-dir-{}",
            std::process::id()
        ));
        std::fs::write(&file, "").expect("the test's own file is written");
        let _guard = RemoveOnDrop(file.clone());
        let candidate = file.join("omatik-instructions-blocked-0");
        take_free_dir(candidate.clone(), || candidate.clone());
    }
}
