//! The temporary directory of a test: fresh, unique, and removed when the
//! test ends. Built only for tests; nothing in the released crate uses it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// A fresh temporary directory that is removed when dropped.
pub(crate) struct TestDir {
    path: PathBuf,
}

/// Counts the temporary directories this process has handed out, so two
/// tests never share one.
static NEXT: AtomicU64 = AtomicU64::new(0);

impl TestDir {
    /// A fresh directory under the system's temporary directory, named
    /// after this process and a counter.
    pub(crate) fn new() -> Self {
        let ordinal = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "omatik-store-test-{}-{ordinal}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("a temporary directory can be created");
        Self { path }
    }

    /// The directory's path.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        // A directory that cannot be removed is left for the owner of the
        // machine's temporary directory; a test never panics in drop.
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::TestDir;

    #[test]
    fn a_test_directory_is_fresh_unique_and_removed_when_dropped() {
        let first = TestDir::new();
        let second = TestDir::new();
        assert_ne!(first.path(), second.path());
        assert!(first.path().is_dir());
        let path = first.path().to_owned();
        drop(first);
        assert!(!path.exists());
    }
}
