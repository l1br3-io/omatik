//! The temporary directory of a test, and the loop that runs one
//! future.
//!
//! Built only for tests: the module sits behind `#[cfg(test)]` in
//! `lib.rs`. A test's files are made in a fresh directory that is
//! removed when the value drops, so no test sees another test's files.
//!
//! A copy of the helper in `crates/omatik-tools/src/testdir.rs`, there
//! first, kept here as `crates/omatik-hooks/src/testdir.rs` keeps it:
//! this crate depends on no other adapter (SPEC-mcp.md, "Testing
//! Strategy"), so a test here carries its own. A test's directories
//! are made beside the test binary, and no variable of the machine is
//! read for one; no test calls `std::env::temp_dir()`.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// A fresh temporary directory, removed when the value drops.
///
/// # Panics
///
/// When the test binary's path is not known; when it has no parent
/// directory; when a directory cannot be created for another reason
/// than its name being taken already; or when a thousand names are
/// taken already.
pub struct TestDir {
    path: PathBuf,
}

impl TestDir {
    /// Makes the directory.
    pub fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let path = take_free_dir(next_candidate(&COUNTER), || next_candidate(&COUNTER));
        Self { path }
    }

    /// The directory itself.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A path inside the directory.
    pub fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    /// Writes one text file inside the directory.
    pub fn write(&self, name: &str, content: &str) -> PathBuf {
        let path = self.file(name);
        std::fs::write(&path, content).expect("the test file is written");
        path
    }
}

impl Default for TestDir {
    fn default() -> Self {
        Self::new()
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
    binary_dir().join(format!("omatik-mcp-{}-{unique}", std::process::id()))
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
    panic!("{tries} names for a fresh temporary directory were taken already");
}

/// Runs one future to its end. The crate has no runtime of its own; a
/// test brings a current-thread one up for the call.
pub fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the test runtime builds")
        .block_on(future)
}

/// Ends the process by the pid it was given, when it drops: a test
/// that starts a sleeper and reads its pid from the server's own log
/// file makes one of these before its first assert, so a failing
/// assert leaves no sleeper behind. A pid comes from what the fake
/// server wrote, never from the text of `ps`.
pub struct EndByPid(pub i32);

impl Drop for EndByPid {
    fn drop(&mut self) {
        // SAFETY: ending this test's own leftover sleep by its pid;
        // SIGKILL writes nothing.
        unsafe {
            libc::kill(self.0, libc::SIGKILL);
        }
    }
}

/// Ends the process group of the pid it was given, when it drops: a
/// test that starts a server of its own leads it in a group (the
/// server is spawned with `process_group(0)`), and the group's number
/// is the server's pid. Everything the server started dies with it, a
/// failing assert included, even where the test never learned the
/// sleeper's own pid. The pid comes from the spawn, never from the
/// text of `ps`.
pub struct EndByGroup(pub i32);

impl Drop for EndByGroup {
    fn drop(&mut self) {
        // The server leads the group, so the group's number is its
        // pid; a negative pid names the group.
        let group = self.0.wrapping_neg();
        // SAFETY: ending this test's own server group by its number;
        // SIGKILL writes nothing.
        unsafe {
            libc::kill(group, libc::SIGKILL);
        }
    }
}
