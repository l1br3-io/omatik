//! Reading a run back: one run's events, in order, and the lines the core
//! reads.
//!
//! Every line read from disk is untrusted input: a file can be cut short
//! or edited by anyone who has its permissions.

#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use omatik_core::event::{Event, Kind, RunStatus};
use omatik_core::run::RunId;

use crate::paths::session_path;
use crate::{SessionStore, StoreError};

/// The longest line a reader takes. `Event::read` sets no bound on the
/// length of a line, and a file can hold one of any size, so a reader
/// refuses a longer one instead of trying to hold it.
const LINE_CAP: usize = 16 * 1024 * 1024;

/// How many bytes the last-line reader looks at one go, from the end of
/// the file backwards, so a long run's body is never read.
const WINDOW: usize = 8 * 1024;

/// One stored run, as its first and last lines show it. A listing reads
/// two lines per file, however long the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSummary {
    /// The run's id.
    pub id: String,
    /// When the run started, in milliseconds since the epoch.
    pub started_at: u64,
    /// The working directory the run started in.
    pub cwd: String,
    /// The model the run talks to.
    pub model: String,
    /// How the run stands.
    pub status: SummaryStatus,
}

/// How a stored run stands, as its file shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummaryStatus {
    /// The run wrote its final event; this is its status.
    Ended(RunStatus),
    /// The run has no final event: it was killed.
    Incomplete,
}

impl SessionStore {
    /// The newest run that started in `cwd`, by the `at` of its
    /// `run.started`. Runs of other directories do not count.
    ///
    /// # Errors
    /// When the sessions directory cannot be read, or a session file
    /// cannot be summarized.
    pub fn latest(&self, cwd: &str) -> Result<Option<RunSummary>, StoreError> {
        Ok(self
            .list()?
            .into_iter()
            .filter(|run| run.cwd == cwd)
            .max_by_key(|run| run.started_at))
    }

    /// Every run in the store, oldest first. A run with no final event is
    /// listed as incomplete. There is no index file: a listing reads the
    /// first and the last line of each session.
    ///
    /// # Errors
    /// When the sessions directory cannot be read, or a session file
    /// cannot be summarized.
    pub fn list(&self) -> Result<Vec<RunSummary>, StoreError> {
        let sessions = self.root.join("sessions");
        let mut runs = Vec::new();
        for entry in std::fs::read_dir(&sessions).map_err(|source| StoreError::Io {
            path: sessions.clone(),
            source,
        })? {
            let entry = entry.map_err(|source| StoreError::Io {
                path: sessions.clone(),
                source,
            })?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                // A name that is not text is not one of the store's.
                continue;
            };
            let Some(run) = name.strip_suffix(".jsonl") else {
                continue;
            };
            if RunId::from_text(run).is_none() {
                continue;
            }
            runs.push(self.summary_of(run)?);
        }
        runs.sort_by_key(|run| run.started_at);
        Ok(runs)
    }

    /// One run, as its file's first and last complete lines show it.
    ///
    /// # Errors
    /// When the file cannot be read, or holds no `run.started`.
    fn summary_of(&self, run: &str) -> Result<RunSummary, StoreError> {
        let path = session_path(&self.root, run)?;
        let mut file = File::open(&path).map_err(|source| StoreError::Io {
            path: path.clone(),
            source,
        })?;
        let Some(first) = first_complete_line(&mut file, &path, run)? else {
            return Err(StoreError::BadLine {
                run: run.to_owned(),
                line: 1,
                reason: "the session holds no complete line".to_owned(),
            });
        };
        let last =
            last_complete_line(&mut file, &path, run)?.ok_or_else(|| StoreError::BadLine {
                run: run.to_owned(),
                line: 1,
                reason: "the session holds no complete line".to_owned(),
            })?;
        let first_event = Event::read(&first).map_err(|source| StoreError::BadLine {
            run: run.to_owned(),
            line: 1,
            reason: source.to_string(),
        })?;
        let Kind::RunStarted(started) = first_event.kind() else {
            return Err(StoreError::BadLine {
                run: run.to_owned(),
                line: 1,
                reason: "the first line is not a run.started".to_owned(),
            });
        };
        let status = match Event::read(&last) {
            Ok(event) => match event.kind() {
                Kind::RunCompleted(completed) => SummaryStatus::Ended(completed.status),
                _ => SummaryStatus::Incomplete,
            },
            // The last complete line cannot be read: no final event is
            // known for the run.
            Err(_) => SummaryStatus::Incomplete,
        };
        Ok(RunSummary {
            id: run.to_owned(),
            started_at: first_event.at(),
            cwd: started.cwd.clone(),
            model: started.model.clone(),
            status,
        })
    }
}

/// The file's first complete line. None when the file holds no complete
/// line. A first complete line longer than [`LINE_CAP`] is refused with
/// its number, which is 1.
fn first_complete_line(
    file: &mut File,
    path: &Path,
    run: &str,
) -> Result<Option<String>, StoreError> {
    file.seek(SeekFrom::Start(0))
        .map_err(|source| StoreError::Io {
            path: path.to_owned(),
            source,
        })?;
    let mut reader = BufReader::new(&mut *file);
    let mut bytes = Vec::new();
    let read = reader
        .read_until(b'\n', &mut bytes)
        .map_err(|source| StoreError::Io {
            path: path.to_owned(),
            source,
        })?;
    if read == 0 {
        return Ok(None);
    }
    if bytes.last() != Some(&b'\n') {
        // Only a fragment: the file holds no complete line.
        return Ok(None);
    }
    bytes.pop();
    if bytes.len() > LINE_CAP {
        return Err(StoreError::LineTooLong {
            run: run.to_owned(),
            line: 1,
        });
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| StoreError::BadLine {
            run: run.to_owned(),
            line: 1,
            reason: "the line is not UTF-8".to_owned(),
        })
}

/// The file's last complete line: the bytes between its last two
/// newlines, or between its start and its only newline. The bytes after
/// the last newline are half a line and are dropped. None when the file
/// holds no complete line. Reading goes backwards from the end a window
/// at a time, so a long run's body is never read; a last complete line
/// longer than [`LINE_CAP`] is refused, and counting its number runs a
/// full pass over the file only for that error.
fn last_complete_line(
    file: &mut File,
    path: &Path,
    run: &str,
) -> Result<Option<String>, StoreError> {
    let len = usize::try_from(
        file.metadata()
            .map_err(|source| StoreError::Io {
                path: path.to_owned(),
                source,
            })?
            .len(),
    )
    .map_err(|_| StoreError::Io {
        path: path.to_owned(),
        source: std::io::Error::new(
            std::io::ErrorKind::FileTooLarge,
            "the file is too large to read",
        ),
    })?;
    let mut newlines: Vec<usize> = Vec::new();
    let mut window_end = len;
    while window_end > 0 && newlines.len() < 2 {
        let length = WINDOW.min(window_end);
        let window_start = window_end.saturating_sub(length);
        let mut window = vec![0u8; length];
        file.seek(SeekFrom::Start(u64::try_from(window_start).map_err(
            |_| StoreError::Io {
                path: path.to_owned(),
                source: std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "the file position does not fit",
                ),
            },
        )?))
        .map_err(|source| StoreError::Io {
            path: path.to_owned(),
            source,
        })?;
        file.read_exact(&mut window)
            .map_err(|source| StoreError::Io {
                path: path.to_owned(),
                source,
            })?;
        for (index, byte) in window.iter().enumerate().rev() {
            if *byte != b'\n' {
                continue;
            }
            let position = window_start
                .checked_add(index)
                .expect("the position is inside the file");
            newlines.push(position);
            if newlines.len() == 2 {
                break;
            }
        }
        window_end = window_start;
    }
    let Some(line_end) = newlines.first().copied() else {
        return Ok(None);
    };
    let line_start = match newlines.get(1) {
        Some(&previous) => previous
            .checked_add(1)
            .expect("the position inside the file is not the largest one"),
        None => 0,
    };
    let length = line_end
        .checked_sub(line_start)
        .expect("the last line starts before it ends");
    if length > LINE_CAP {
        let number = count_lines(file, path)?;
        return Err(StoreError::LineTooLong {
            run: run.to_owned(),
            line: number,
        });
    }
    let mut bytes = vec![0u8; length];
    file.seek(SeekFrom::Start(u64::try_from(line_start).map_err(
        |_| StoreError::Io {
            path: path.to_owned(),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "the file position does not fit",
            ),
        },
    )?))
    .map_err(|source| StoreError::Io {
        path: path.to_owned(),
        source,
    })?;
    file.read_exact(&mut bytes)
        .map_err(|source| StoreError::Io {
            path: path.to_owned(),
            source,
        })?;
    String::from_utf8(bytes).map(Some).map_err(|_| {
        // The last complete line cannot be read as text: count its
        // number with a full pass, only for this error.
        let number = count_lines(file, path).unwrap_or(0);
        StoreError::BadLine {
            run: run.to_owned(),
            line: number,
            reason: "the line is not UTF-8".to_owned(),
        }
    })
}

/// The file's complete lines, counted: one per newline. The bytes after
/// the final newline are half a line and are not counted.
fn count_lines(file: &mut File, path: &Path) -> Result<u64, StoreError> {
    file.seek(SeekFrom::Start(0))
        .map_err(|source| StoreError::Io {
            path: path.to_owned(),
            source,
        })?;
    let mut reader = BufReader::new(&mut *file);
    let mut count: u64 = 0;
    loop {
        let mut bytes = Vec::new();
        let read = reader
            .read_until(b'\n', &mut bytes)
            .map_err(|source| StoreError::Io {
                path: path.to_owned(),
                source,
            })?;
        if read == 0 {
            return Ok(count);
        }
        if bytes.last() == Some(&b'\n') {
            count = count.saturating_add(1);
        }
    }
}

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
    use omatik_core::event::{EXAMPLE_RUN, Event, Kind, RunCompleted, RunStarted, RunStatus};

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

    /// A `run.started` event of a run that began in `cwd`.
    fn started(run: &str, at: u64, cwd: &str) -> Event {
        Event::new(
            run,
            1,
            at,
            Kind::RunStarted(RunStarted {
                cwd: cwd.to_owned(),
                model: "qwen3:8b".to_owned(),
                resumed: None,
            }),
        )
    }

    /// A `run.completed` event that ends a run well.
    fn completed(run: &str, seq: u64, at: u64) -> Event {
        Event::new(
            run,
            seq,
            at,
            Kind::RunCompleted(RunCompleted {
                status: RunStatus::Completed,
                reason: None,
                turns: 1,
                calls: 0,
                denied: 0,
                input: 0,
                output: 0,
                cost_micros: None,
            }),
        )
    }

    #[test]
    fn of_three_runs_in_two_directories_latest_gives_the_newest_of_the_one_asked_for() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run_a = "1".repeat(32);
        let run_b = "2".repeat(32);
        let run_c = "3".repeat(32);
        store.append(&started(&run_a, 100, "/home/me/app")).unwrap();
        store.append(&started(&run_b, 300, "/home/me/app")).unwrap();
        // The newest run of all, but in the other directory.
        store
            .append(&started(&run_c, 400, "/home/me/other"))
            .unwrap();
        let latest = store.latest("/home/me/app").unwrap().unwrap();
        assert_eq!(latest.id, run_b);
        assert!(store.latest("/nowhere").unwrap().is_none());
    }

    #[test]
    fn a_run_without_run_completed_is_listed_as_incomplete_and_one_with_it_carries_its_status() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run_ended = "4".repeat(32);
        let run_killed = "5".repeat(32);
        store
            .append(&started(&run_ended, 10, "/home/me/app"))
            .unwrap();
        store.append(&completed(&run_ended, 2, 20)).unwrap();
        store
            .append(&started(&run_killed, 30, "/home/me/app"))
            .unwrap();
        let runs = store.list().unwrap();
        assert_eq!(runs.len(), 2);
        let ended = runs.iter().find(|run| run.id == run_ended).unwrap();
        assert_eq!(
            ended.status,
            crate::read::SummaryStatus::Ended(RunStatus::Completed)
        );
        assert_eq!(ended.started_at, 10);
        assert_eq!(ended.cwd, "/home/me/app");
        assert_eq!(ended.model, "qwen3:8b");
        let killed = runs.iter().find(|run| run.id == run_killed).unwrap();
        assert_eq!(killed.status, crate::read::SummaryStatus::Incomplete);
    }

    #[test]
    fn a_listing_reads_two_lines_per_file_however_long_the_run() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run = "6".repeat(32);
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(session_file(&dir, &run))
            .unwrap();
        // The run's first line, then a line that cannot be read in the
        // middle, then many events, then the last line. A listing that
        // reads the whole file would have to fail on the middle one.
        file.write_all(
            format!("{}\n", started(&run, 10, "/home/me/app").to_line().unwrap()).as_bytes(),
        )
        .unwrap();
        file.write_all(b"not json\n").unwrap();
        let middle = example_events()
            .into_iter()
            .skip(2)
            .take(7)
            .collect::<Vec<_>>();
        for event in &middle {
            file.write_all(event.to_line().unwrap().as_bytes()).unwrap();
            file.write_all(b"\n").unwrap();
        }
        file.write_all(completed(&run, 20, 30).to_line().unwrap().as_bytes())
            .unwrap();
        file.write_all(b"\n").unwrap();
        let runs = store.list().unwrap();
        assert_eq!(runs.len(), 1);
        let summary = runs.first().unwrap();
        assert_eq!(summary.id, run);
        assert_eq!(summary.started_at, 10);
        assert_eq!(summary.cwd, "/home/me/app");
        assert_eq!(
            summary.status,
            crate::read::SummaryStatus::Ended(RunStatus::Completed)
        );
        // The middle line really is unreadable, for the record.
        let error = store.read(&run).unwrap_err();
        assert!(matches!(error, StoreError::BadLine { line: 2, .. }));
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
