//! The temporary directory of a test, and the loop that runs one future.
//!
//! Built only for tests: the module sits behind `#[cfg(test)]` in
//! `lib.rs`. A test's files are made in a fresh directory that is
//! removed when the value drops, so no test sees another test's files.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// A fresh temporary directory, removed when the value drops.
///
/// It is made under the workspace's `target` directory, found from the
/// test binary's own path, so no test reads a variable of the machine
/// (`tasks/tools.md`, task tl-1; the owner's ruling of 2026-12-10).
pub struct TestDir {
    path: PathBuf,
}

impl TestDir {
    /// Makes the directory.
    ///
    /// # Panics
    ///
    /// When the test binary's path has no ancestor named `target`, the
    /// test is not running from a built tree, and the helper says so.
    pub fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("omatik-tools-{}-{unique}", std::process::id());
        let path = target_dir().join(name);
        std::fs::create_dir_all(&path).expect("a fresh temporary directory is created");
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

/// The `target` directory that holds the test binary: the nearest
/// ancestor of its own path named `target`. Two test binaries of one
/// crate running at once sit under the same `target`, and a directory
/// name carries the process id, so their names stay apart; the atomic
/// counter keeps the threads of one binary apart, and neither the
/// process id nor the counter reads a variable of the machine.
fn target_dir() -> PathBuf {
    let exe = std::env::current_exe().expect("the test binary's path is known");
    exe.ancestors()
        .find(|ancestor| ancestor.file_name() == Some(OsStr::new("target")))
        .expect(
            "the tests make their files under the workspace's target directory, \
             and the test binary's path has no ancestor named target",
        )
        .to_path_buf()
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

#[cfg(test)]
mod tests {
    use super::TestDir;

    /// A `TestDir`'s path lies under the `target` directory that holds
    /// the test binary, whatever way the finder takes.
    #[test]
    fn a_test_dir_lies_under_the_target_of_the_test_binary() {
        let exe = std::env::current_exe().expect("the test binary's path is known");
        let target = exe
            .ancestors()
            .find(|ancestor| ancestor.file_name() == Some(std::ffi::OsStr::new("target")))
            .expect("the test binary sits under a target directory")
            .to_path_buf();
        let dir = TestDir::new();
        assert!(
            dir.path().starts_with(&target),
            "the test directory {:?} is not under the target directory {:?}",
            dir.path(),
            target
        );
    }
}
