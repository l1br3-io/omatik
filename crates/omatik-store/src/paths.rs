//! Where runs live: the store's root directory, its `sessions/` directory
//! under it, and the default place when nothing is handed in.

use std::fs::DirBuilder;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use omatik_core::run::RunId;

use crate::StoreError;

/// The default place runs are kept, from a lookup that is handed in:
/// `OMATIK_HOME` when the lookup has it, else `.omatik` under `HOME`
/// when the lookup has `HOME`. A value that is empty counts as not
/// set, so an empty `OMATIK_HOME` falls through to `HOME`, and an
/// empty `HOME` is no home. The lookup is handed in so this crate
/// never reads the environment itself; `cli` reads `OMATIK_HOME` and
/// passes the directory on.
///
/// # Errors
/// When the lookup has neither `OMATIK_HOME` nor `HOME`, or both are
/// empty.
pub fn default_dir(lookup: impl Fn(&str) -> Option<String>) -> Result<PathBuf, StoreError> {
    let lookup = |name: &str| lookup(name).filter(|value| !value.is_empty());
    match lookup("OMATIK_HOME") {
        Some(home) => Ok(PathBuf::from(home)),
        None => lookup("HOME")
            .map(|home| PathBuf::from(home).join(".omatik"))
            .ok_or(StoreError::NoHomeDirectory),
    }
}

/// Creates `path` when it is missing, with mode `0700`; a `path` that is
/// there already is left alone, its mode and all. Two stores opening the
/// same new root at once both succeed: the create is tried first, and a
/// directory that appeared in between counts as done. Anything else
/// there is an error that names it.
pub(crate) fn ensure_dir(path: &Path) -> Result<(), StoreError> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            match std::fs::metadata(path) {
                Ok(metadata) if metadata.is_dir() => Ok(()),
                Ok(_) => Err(StoreError::NotADirectory {
                    path: path.to_owned(),
                }),
                Err(source) => Err(StoreError::Io {
                    path: path.to_owned(),
                    source,
                }),
            }
        }
        Err(source) => Err(StoreError::Io {
            path: path.to_owned(),
            source,
        }),
    }
}

/// The file one run is kept in: `sessions/<run id>.jsonl` under the
/// store's root. A run id that is not 32 lower-case hex characters is
/// refused, so a run id can never become a path that leaves `sessions/`.
///
/// # Errors
/// When `run` is not a run id.
pub(crate) fn session_path(root: &Path, run: &str) -> Result<PathBuf, StoreError> {
    let id = RunId::from_text(run).ok_or_else(|| StoreError::BadRunId {
        run: run.to_owned(),
    })?;
    Ok(root.join("sessions").join(format!("{id}.jsonl")))
}

#[cfg(test)]
mod tests {
    use crate::testdir::TestDir;
    use crate::{SessionStore, StoreError};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::thread;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_missing_directory_is_created_with_sessions_under_it_mode_0700() {
        let dir = TestDir::new();
        let root = dir.path().join("omatik");
        SessionStore::open(&root).unwrap();
        assert_eq!(mode(&root), 0o700);
        assert_eq!(mode(&root.join("sessions")), 0o700);
    }

    #[test]
    fn an_existing_directory_keeps_its_sessions_created_with_mode_0700() {
        let dir = TestDir::new();
        let root = dir.path().join("omatik");
        std::fs::create_dir(&root).unwrap();
        SessionStore::open(&root).unwrap();
        assert_eq!(mode(&root.join("sessions")), 0o700);
    }

    #[test]
    fn the_default_place_is_omatik_home_when_the_lookup_has_it() {
        let place = crate::paths::default_dir(|name| match name {
            "OMATIK_HOME" => Some("/data/omatik".to_owned()),
            _ => None,
        })
        .unwrap();
        assert_eq!(place, PathBuf::from("/data/omatik"));
    }

    #[test]
    fn the_default_place_is_omatik_under_home_when_omatik_home_is_not_set() {
        let place = crate::paths::default_dir(|name| match name {
            "HOME" => Some("/home/me".to_owned()),
            _ => None,
        })
        .unwrap();
        assert_eq!(place, PathBuf::from("/home/me").join(".omatik"));
    }

    #[test]
    fn the_default_place_is_an_error_when_neither_is_set() {
        let error = crate::paths::default_dir(|_| None).unwrap_err();
        assert!(matches!(error, StoreError::NoHomeDirectory));
    }

    #[test]
    fn an_empty_omatik_home_counts_as_not_set_and_omatik_under_home_is_taken() {
        let place = crate::paths::default_dir(|name| match name {
            "OMATIK_HOME" => Some(String::new()),
            "HOME" => Some("/home/me".to_owned()),
            _ => None,
        })
        .unwrap();
        assert_eq!(place, PathBuf::from("/home/me").join(".omatik"));
    }

    #[test]
    fn an_empty_home_on_its_own_is_no_home_directory() {
        let error = crate::paths::default_dir(|name| match name {
            "OMATIK_HOME" => Some(String::new()),
            "HOME" => Some(String::new()),
            _ => None,
        })
        .unwrap_err();
        assert!(matches!(error, StoreError::NoHomeDirectory));
    }

    #[test]
    fn sixteen_stores_opening_one_new_root_at_once_all_succeed() {
        let dir = TestDir::new();
        let root = dir.path().join("omatik");
        for _ in 0..4 {
            // Every round races on a root that does not exist yet: the
            // last one is removed before the next round starts.
            std::fs::remove_dir_all(&root).ok();
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(16));
            let openers: Vec<_> = (0..16)
                .map(|_| {
                    let root = root.clone();
                    let barrier = barrier.clone();
                    thread::spawn(move || {
                        let _ = barrier.wait();
                        SessionStore::open(&root).map(|_store| ())
                    })
                })
                .collect();
            for opener in openers {
                opener.join().unwrap().unwrap();
            }
        }
    }

    #[test]
    fn a_path_that_exists_and_is_a_file_is_an_error_that_names_it() {
        let dir = TestDir::new();
        let file = dir.path().join("a-file");
        std::fs::write(&file, b"x").unwrap();
        let error = SessionStore::open(&file).unwrap_err();
        assert!(matches!(error, StoreError::NotADirectory { .. }));
        assert!(error.to_string().contains("a-file"));
    }
}
