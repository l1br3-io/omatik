//! The temporary directory of a test.
//!
//! Built only for tests: the module sits behind `#[cfg(test)]` in
//! `lib.rs`. A test's files are made in a fresh directory that is
//! removed when the value drops, so no test sees another test's files.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// A fresh temporary directory, removed when the value drops.
///
/// It is made in the directory that holds the test binary: the parent
/// of what `current_exe()` gives. That directory is cargo's, made for
/// the files of the build, whatever the target directory is called,
/// and `cargo clean` takes it away with the rest. The test binary
/// usually sits in the workspace's `target/`, under `debug/deps`,
/// unless cargo's target directory is set somewhere else. No variable
/// of the machine is read.
pub struct TestDir {
    path: PathBuf,
}

impl TestDir {
    /// Makes the directory.
    ///
    /// # Panics
    ///
    /// When the test binary's path is not known, or has no parent
    /// directory, the helper says so.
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
/// `current_exe()` gives. Two test binaries of one crate running at
/// once sit in one such directory, and a directory name carries the
/// process id, so their names stay apart; the atomic counter keeps the
/// threads of one binary apart, and neither the process id nor the
/// counter reads a variable of the machine.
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
    binary_dir().join(format!("omatik-policy-{}-{unique}", std::process::id()))
}

/// Makes the directory at `first`, or, when a name is taken already,
/// at the next candidate the given source offers, and returns the path
/// that was made. A run that was killed leaves its directory behind,
/// and a later process that draws the same process id would share it;
/// so a name that exists is never used.
fn take_free_dir(first: PathBuf, mut next: impl FnMut() -> PathBuf) -> PathBuf {
    let tries = 1_000;
    let mut candidate = first;
    for _ in 0..tries {
        match std::fs::create_dir(&candidate) {
            Ok(()) => return candidate,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => candidate = next(),
            Err(error) => {
                panic!("a fresh temporary directory is not made at {candidate:?}: {error}")
            }
        }
    }
    panic!("{tries} names for a fresh temporary directory were taken already");
}
