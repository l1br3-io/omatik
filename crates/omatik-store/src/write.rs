//! Writing a run: appending, flushing, syncing, file modes.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use omatik_core::event::{Event, Kind};

use crate::SessionStore;
use crate::StoreError;
use crate::paths::session_path;
use crate::read::count_lines;

impl SessionStore {
    /// Appends one event to its run's file, as one line. The file is
    /// created when it is missing, with mode `0600`: only its owner reads
    /// it. Every line is written straight through to the operating
    /// system (an unbuffered file has nothing to flush), so the
    /// operating system holds every line once its write answers; the
    /// file is on disk only when the run ends, which is when it is
    /// synced, and the `sessions/` folder is synced once more, right
    /// after the file is made, so the file's name is on disk from the
    /// first event on. A file that ends behind a half line takes
    /// nothing behind it.
    ///
    /// # Errors
    /// When the event cannot be written as a line, its run id is not one,
    /// its file cannot be opened or written, the folder cannot be synced
    /// when the file is made, or the file exists, is not empty, and ends
    /// behind a half line, which is refused with the half line's number.
    /// A write that fails is never ignored: the core stops the run there.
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
            Ok(file) => {
                // The folder is synced once per run, right after the
                // file is made, so its name is on disk from the first
                // event on. A failure of the sync is an error like any
                // other failure of a write.
                let folder = self.root.join("sessions");
                File::open(&folder)
                    .and_then(|handle| handle.sync_all())
                    .map_err(|source| StoreError::Io {
                        path: folder,
                        source,
                    })?;
                file
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let entry = std::fs::symlink_metadata(&path).map_err(|source| StoreError::Io {
                    path: path.clone(),
                    source,
                })?;
                if !entry.is_file() {
                    return Err(StoreError::NotARegularFile { path });
                }
                // The file is opened for reading as well as appending:
                // the look at its last byte reads through this handle.
                let mut file = OpenOptions::new()
                    .read(true)
                    .append(true)
                    .mode(0o600)
                    .open(&path)
                    .map_err(|source| StoreError::Io {
                        path: path.clone(),
                        source,
                    })?;
                refuse_behind_a_half_line(&mut file, &path, event.run())?;
                file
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

/// Refuses an append to a file that ends behind a half line: its last
/// byte is not a line break, so a line written behind it would leave
/// the half line in the middle of the file, and the run could not be
/// read from that line on. The file is left exactly as it was, and
/// nothing repairs it; the half line stays its last line, so the run
/// can still be read up to it. A file of no bytes has no last byte and
/// is appended to without a look. The look at the last byte is one
/// read of one byte; the half line's number is counted only for the
/// refusal, in pieces that hold nothing of any line, the way the
/// reader of a run counts.
fn refuse_behind_a_half_line(file: &mut File, path: &Path, run: &str) -> Result<(), StoreError> {
    let len = file
        .metadata()
        .map_err(|source| StoreError::Io {
            path: path.to_owned(),
            source,
        })?
        .len();
    if len == 0 {
        return Ok(());
    }
    let mut last = [0u8; 1];
    file.seek(SeekFrom::Start(len - 1))
        .map_err(|source| StoreError::Io {
            path: path.to_owned(),
            source,
        })?;
    file.read_exact(&mut last)
        .map_err(|source| StoreError::Io {
            path: path.to_owned(),
            source,
        })?;
    if last.first() == Some(&b'\n') {
        return Ok(());
    }
    let line = count_lines(file, path)?.saturating_add(1);
    Err(StoreError::HalfLine {
        run: run.to_owned(),
        line,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;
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
    fn a_new_file_has_mode_0600_and_each_line_can_be_read_back_after_its_event() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let events = example_events();
        let run = events.first().unwrap().run().to_owned();
        let path = dir.path().join("sessions").join(format!("{run}.jsonl"));
        for (index, event) in events.iter().enumerate() {
            store.append(event).unwrap();
            // The file is read back while the run is still open: every
            // line written so far can be read, the new one last.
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

    /// Nothing is appended behind a half line: the append is refused
    /// with the run and the line in the error, the file keeps its
    /// bytes, and the run still reads back as the events before the
    /// half line.
    #[test]
    fn an_append_behind_a_half_line_is_refused_and_the_file_keeps_its_bytes() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let events = example_events();
        let run = events.first().unwrap().run().to_owned();
        let path = dir.path().join("sessions").join(format!("{run}.jsonl"));
        store.append(events.first().unwrap()).unwrap();
        store.append(events.get(1).unwrap()).unwrap();
        // A crash left half a line at the end: bytes with no newline.
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"{\"v\":1,\"run\":").unwrap();
        drop(file);
        let before = fs::read(&path).unwrap();
        let error = store
            .append(events.get(2).unwrap())
            .expect_err("the append behind a half line succeeded");
        assert!(
            matches!(error, StoreError::HalfLine { line: 3, .. }),
            "the append gave {error}"
        );
        assert!(
            error.to_string().contains("line 3"),
            "the error was {error}"
        );
        assert_eq!(
            fs::read(&path).unwrap(),
            before,
            "the file changed behind the refusal"
        );
        assert_eq!(
            store.read(&run).unwrap(),
            events.iter().take(2).cloned().collect::<Vec<_>>()
        );
    }

    /// A file whose last byte is a line break takes another line
    /// behind it.
    #[test]
    fn a_file_that_ends_with_a_line_break_takes_another_line() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let events = example_events();
        let run = events.first().unwrap().run().to_owned();
        let path = dir.path().join("sessions").join(format!("{run}.jsonl"));
        store.append(events.first().unwrap()).unwrap();
        store.append(events.get(1).unwrap()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 2);
    }

    /// A file of no bytes has no last byte, so it takes a line without
    /// a look.
    #[test]
    fn a_file_of_no_bytes_takes_a_line_without_a_look() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run = "b".repeat(32);
        let path = dir.path().join("sessions").join(format!("{run}.jsonl"));
        fs::write(&path, "").unwrap();
        store.append(other_events(&run).first().unwrap()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 1);
    }
}
