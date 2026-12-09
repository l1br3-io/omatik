//! Reading a run back: one run's events, in order, and the lines the core
//! reads.
//!
//! Every line read from disk is untrusted input: a file can be cut short
//! or edited by anyone who has its permissions.

#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::fs::File;
use std::io::{BufRead, BufReader};

use omatik_core::event::Event;

use crate::paths::session_path;
use crate::{SessionStore, StoreError};

/// The longest line a reader takes. `Event::read` sets no bound on the
/// length of a line, and a file can hold one of any size, so a reader
/// refuses a longer one instead of trying to hold it.
const LINE_CAP: usize = 16 * 1024 * 1024;

impl SessionStore {
    /// One run's events, in order, as typed events. An unknown kind comes
    /// back as an unknown kind: nothing is lost. An incomplete last line,
    /// left by a crash, is dropped without a word.
    ///
    /// # Errors
    /// When the run has no file, or a complete line of it cannot be read.
    pub fn read(&self, run: &str) -> Result<Vec<Event>, StoreError> {
        let lines = self.read_lines(run)?;
        let mut events = Vec::with_capacity(lines.len());
        let mut number: u64 = 0;
        for line in &lines {
            number = number.saturating_add(1);
            let event = Event::read(line).map_err(|source| StoreError::BadLine {
                run: run.to_owned(),
                line: number,
                reason: source.to_string(),
            })?;
            events.push(event);
        }
        Ok(events)
    }

    /// The run's complete lines, in order. The bytes after the final
    /// newline — half a line, left by a crash — are dropped without a
    /// word.
    ///
    /// # Errors
    /// When the run has no file, or a line cannot be read from it.
    pub(crate) fn read_lines(&self, run: &str) -> Result<Vec<String>, StoreError> {
        let path = session_path(&self.root, run)?;
        let file = File::open(&path).map_err(|source| StoreError::Io {
            path: path.clone(),
            source,
        })?;
        let mut reader = BufReader::new(file);
        let mut lines = Vec::new();
        let mut number: u64 = 0;
        loop {
            let mut bytes = Vec::new();
            let read = reader
                .read_until(b'\n', &mut bytes)
                .map_err(|source| StoreError::Io {
                    path: path.clone(),
                    source,
                })?;
            if read == 0 {
                return Ok(lines);
            }
            if bytes.last() != Some(&b'\n') {
                // The bytes after the final newline are half a line, left
                // by a crash: dropped without a word.
                return Ok(lines);
            }
            bytes.pop();
            number = number.saturating_add(1);
            if bytes.len() > LINE_CAP {
                return Err(StoreError::LineTooLong {
                    run: run.to_owned(),
                    line: number,
                });
            }
            let text = String::from_utf8(bytes).map_err(|_| StoreError::BadLine {
                run: run.to_owned(),
                line: number,
                reason: "the line is not UTF-8".to_owned(),
            })?;
            lines.push(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::future::Future;
    use std::io::Write;
    use std::task::{Context, Poll, Waker};
    use std::thread;

    use omatik_core::adapter::Store;
    use omatik_core::event::{EXAMPLE_RUN, Event, Kind};

    use crate::testdir::TestDir;
    use crate::{SessionStore, StoreError};

    /// Runs one future to its end, with no runtime. Test support only,
    /// the same shape the core's fakes use; these futures are ready at
    /// once, so one poll answers.
    fn block_on<F: Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let waker = Waker::noop();
        let mut context = Context::from_waker(waker);
        loop {
            match future.as_mut().poll(&mut context) {
                Poll::Ready(value) => return value,
                Poll::Pending => thread::sleep(std::time::Duration::from_millis(1)),
            }
        }
    }

    /// The example run of the events module, as typed events.
    fn example_events() -> Vec<Event> {
        EXAMPLE_RUN
            .lines()
            .map(Event::read)
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn session_file(dir: &TestDir, run: &str) -> std::path::PathBuf {
        dir.path().join("sessions").join(format!("{run}.jsonl"))
    }

    #[test]
    fn a_run_written_and_read_back_is_equal_event_for_event() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let events = example_events();
        let run = events.first().unwrap().run().to_owned();
        for event in &events {
            store.append(event).unwrap();
        }
        assert_eq!(store.read(&run).unwrap(), events);
    }

    #[test]
    fn an_unknown_kind_comes_back_as_one() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run = "b".repeat(32);
        let line = format!(
            "{{\"v\":1,\"run\":\"{run}\",\"seq\":1,\"at\":7,\"kind\":\"from.a.newer.omatik\",\"whatever\":{{\"x\":1}}}}"
        );
        let event = Event::read(&line).unwrap();
        assert!(
            matches!(event.kind(), Kind::Unknown { kind, .. } if kind == "from.a.newer.omatik")
        );
        store.append(&event).unwrap();
        let read_back = store.read(&run).unwrap();
        assert_eq!(read_back.len(), 1);
        assert_eq!(read_back.first().unwrap(), &event);
    }

    #[test]
    fn a_half_line_at_the_end_is_dropped_and_the_events_before_it_all_come_back() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let events = example_events();
        let run = events.first().unwrap().run().to_owned();
        for event in &events {
            store.append(event).unwrap();
        }
        // A crash leaves half a line: bytes with no final newline.
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(session_file(&dir, &run))
            .unwrap();
        file.write_all(b"{\"v\":1,\"run\":").unwrap();
        assert_eq!(store.read(&run).unwrap(), events);
    }

    #[test]
    fn an_empty_file_reads_as_no_events() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run = "c".repeat(32);
        fs::write(session_file(&dir, &run), "").unwrap();
        assert_eq!(store.read(&run).unwrap(), Vec::new());
    }

    #[test]
    fn a_line_that_is_not_json_before_the_last_one_is_an_error_that_names_its_line_number() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let events = example_events();
        let run = events.first().unwrap().run().to_owned();
        for event in events.iter().take(2) {
            store.append(event).unwrap();
        }
        // A complete line that is not JSON, between the run's own lines.
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(session_file(&dir, &run))
            .unwrap();
        file.write_all(b"not json\n").unwrap();
        let error = store.read(&run).unwrap_err();
        assert!(matches!(error, StoreError::BadLine { line: 3, .. }));
        assert!(error.to_string().contains("line 3"));
    }

    #[test]
    fn a_run_that_does_not_exist_is_an_error() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run = "d".repeat(32);
        let error = store.read(&run).unwrap_err();
        assert!(matches!(error, StoreError::Io { .. }));
    }

    #[test]
    fn a_line_longer_than_16_mib_is_refused_with_its_line_number() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let events = example_events();
        let run = events.first().unwrap().run().to_owned();
        for event in events.iter().take(1) {
            store.append(event).unwrap();
        }
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(session_file(&dir, &run))
            .unwrap();
        let long_line = "x".repeat(16 * 1024 * 1024 + 1);
        file.write_all(long_line.as_bytes()).unwrap();
        file.write_all(b"\n").unwrap();
        let error = store.read(&run).unwrap_err();
        assert!(matches!(error, StoreError::LineTooLong { line: 2, .. }));
        assert!(error.to_string().contains("line 2"));
    }

    #[test]
    fn the_core_store_trait_saves_and_gives_the_lines_back() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let events = example_events();
        let run = events.first().unwrap().run().to_owned();
        block_on(Store::save(&store, events.first().unwrap())).unwrap();
        let lines = block_on(Store::lines(&store, &run)).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(
            lines.first().unwrap(),
            &events.first().unwrap().to_line().unwrap()
        );
    }
}
