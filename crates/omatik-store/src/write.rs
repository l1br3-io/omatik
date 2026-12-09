//! Writing a run: appending, flushing, syncing, file modes.

use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;

use omatik_core::event::{Event, Kind};

use crate::SessionStore;
use crate::StoreError;
use crate::paths::session_path;

impl SessionStore {
    /// Appends one event to its run's file, as one line. The file is
    /// created when it is missing, with mode `0600`: only its owner reads
    /// it. Every line is written straight through to the operating system
    /// (an unbuffered file has nothing to flush), so a line is on disk
    /// once its write answers. When the event is a run's last one, the
    /// file is synced to disk.
    ///
    /// # Errors
    /// When the event cannot be written as a line, its run id is not one,
    /// or its file cannot be opened or written. A write that fails is
    /// never ignored: the core stops the run there.
    pub(crate) fn append(&self, event: &Event) -> Result<(), StoreError> {
        let mut line = event.to_line()?.into_bytes();
        line.push(b'\n');
        let path = session_path(&self.root, event.run())?;
        // The new file is created exclusively first: a link planted where
        // a run's file would be is never followed, and a first-in-first-
        // out file is never opened to wait for a reader. Only a file
        // that exists and is regular, by its own type, is appended to.
        let mut file = match OpenOptions::new()
            .create_new(true)
            .append(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let entry = std::fs::symlink_metadata(&path).map_err(|source| {
                    StoreError::Io {
                        path: path.clone(),
                        source,
                    }
                })?;
                if !entry.is_file() {
                    return Err(StoreError::NotARegularFile { path });
                }
                OpenOptions::new()
                    .append(true)
                    .mode(0o600)
                    .open(&path)
                    .map_err(|source| StoreError::Io {
                        path: path.clone(),
                        source,
                    })?
            }
            Err(error) => {
                return Err(StoreError::Io {
                    path,
                    source: error,
                });
            }
        };
        // One write per line: in append mode the whole line lands at the
        // end of the file, whatever else writes beside it.
        file.write_all(&line).map_err(|source| StoreError::Io {
            path: path.clone(),
            source,
        })?;
        if matches!(event.kind(), Kind::RunCompleted(_)) {
            file.sync_all().map_err(|source| StoreError::Io {
                path: path.clone(),
                source,
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use omatik_core::event::{EXAMPLE_RUN, Event, Kind, Prompt, Role};

    use crate::testdir::TestDir;
    use crate::{SessionStore, StoreError};

    /// The example run of the events module, as typed events.
    fn example_events() -> Vec<Event> {
        EXAMPLE_RUN
            .lines()
            .map(Event::read)
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// Three events of one fresh run id.
    fn other_events(run: &str) -> Vec<Event> {
        (1..=3)
            .map(|seq| {
                Event::new(
                    run,
                    seq,
                    1_765_300_000_000 + seq,
                    Kind::Prompt(Prompt {
                        role: Role::User,
                        text: format!("turn {seq}"),
                    }),
                )
            })
            .collect()
    }

    #[test]
    fn the_example_run_written_event_by_event_is_those_ten_lines_byte_for_byte() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let events = example_events();
        let run = events.first().unwrap().run().to_owned();
        for event in &events {
            store.append(event).unwrap();
        }
        let path = dir.path().join("sessions").join(format!("{run}.jsonl"));
        assert_eq!(fs::read_to_string(path).unwrap(), EXAMPLE_RUN);
    }

    #[test]
    fn a_new_file_has_mode_0600_and_each_line_is_on_disk_after_its_event() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let events = example_events();
        let run = events.first().unwrap().run().to_owned();
        let path = dir.path().join("sessions").join(format!("{run}.jsonl"));
        for (index, event) in events.iter().enumerate() {
            store.append(event).unwrap();
            // The file is read back while the run is still open: every
            // line written so far is on disk, the new one last.
            let on_disk = fs::read_to_string(&path).unwrap();
            let lines: Vec<&str> = on_disk.lines().collect();
            assert_eq!(lines.len(), index + 1);
            assert_eq!(lines.last().unwrap(), &event.to_line().unwrap());
        }
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn two_stores_writing_two_runs_never_mix_a_line() {
        let dir = TestDir::new();
        let first = SessionStore::open(dir.path()).unwrap();
        let second = SessionStore::open(dir.path()).unwrap();
        let first_events = example_events();
        let first_run = first_events.first().unwrap().run().to_owned();
        let second_run = "a".repeat(32);
        let second_events = other_events(&second_run);
        // The two runs' writes interleave, as two omatik processes' would.
        for index in 0..first_events.len().max(second_events.len()) {
            if let Some(event) = first_events.get(index) {
                first.append(event).unwrap();
            }
            if let Some(event) = second_events.get(index) {
                second.append(event).unwrap();
            }
        }
        let first_file = fs::read_to_string(
            dir.path()
                .join("sessions")
                .join(format!("{first_run}.jsonl")),
        )
        .unwrap();
        assert_eq!(first_file, EXAMPLE_RUN);
        let second_file = fs::read_to_string(
            dir.path()
                .join("sessions")
                .join(format!("{second_run}.jsonl")),
        )
        .unwrap();
        let lines: Vec<&str> = second_file.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines.iter().all(|line| line.contains(&second_run)));
    }

    #[test]
    fn a_write_to_a_path_that_is_not_a_regular_file_is_refused_without_opening_it() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let events = example_events();
        let run = events.first().unwrap().run().to_owned();
        // The run's file is a directory: it is refused, never opened.
        fs::create_dir_all(dir.path().join("sessions").join(format!("{run}.jsonl"))).unwrap();
        let error = store.append(events.first().unwrap()).unwrap_err();
        assert!(matches!(error, StoreError::NotARegularFile { .. }));
    }

    #[test]
    fn an_event_whose_run_id_is_not_one_is_an_error() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let event = Event::new(
            "not-a-run-id",
            1,
            0,
            Kind::Prompt(Prompt {
                role: Role::User,
                text: "hello".to_owned(),
            }),
        );
        let error = store.append(&event).unwrap_err();
        assert!(matches!(error, StoreError::BadRunId { .. }));
    }
}
