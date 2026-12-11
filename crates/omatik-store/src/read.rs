//! Reading a run back: one run's events, in order, and the lines the core
//! reads.
//!
//! Every line read from disk is untrusted input: a file can be cut short
//! or edited by anyone who has its permissions.

#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use omatik_core::conversation::{Message, from_events};
use omatik_core::event::{Event, Kind, RunStatus};
use omatik_core::run::RunId;

use crate::paths::session_path;
use crate::{SessionStore, StoreError};

/// The longest line a reader takes. `Event::read` sets no bound on the
/// length of a line, and a file can hold one of any size, so a reader
/// refuses a longer one instead of trying to hold it.
const LINE_CAP: usize = 16 * 1024 * 1024;

/// How many bytes a line is read in, one piece at a time, so a line of
/// any size never has to be held whole: when a line over the cap is
/// refused, about the cap plus two pieces is held — the gathered bytes
/// can run one piece past the cap before the check finds them, and the
/// piece buffer holds one more — never the whole line, whose body past
/// that was only scanned.
const PIECE: usize = 64 * 1024;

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
            if !entry
                .file_type()
                .map_err(|source| StoreError::Io {
                    path: sessions.clone(),
                    source,
                })?
                .is_file()
            {
                // An entry that is not a regular file is not one of the
                // store's: a directory, a link, anything else with a
                // run's name is never opened, and a link is not followed.
                continue;
            }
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
            if let Some(summary) = self.summary_of(run)? {
                runs.push(summary);
            }
        }
        runs.sort_by_key(|run| run.started_at);
        Ok(runs)
    }

    /// One run, as its file's first and last complete lines show it.
    /// None when the file holds no complete line: a zero-byte file, or
    /// one whose only bytes are a half line, is not a run — a reader
    /// drops an incomplete last line and says nothing, and an empty file
    /// reads as no events, so the listing skips it. A last complete line
    /// that is not UTF-8 is not an error here: no final event is known
    /// for the run, and it is listed as incomplete.
    ///
    /// # Errors
    /// When the file cannot be read, its first complete line is not UTF-8
    /// or is not a `run.started`, or a complete line of it is longer than
    /// the cap a reader takes.
    fn summary_of(&self, run: &str) -> Result<Option<RunSummary>, StoreError> {
        let path = session_path(&self.root, run)?;
        let mut file = File::open(&path).map_err(|source| StoreError::Io {
            path: path.clone(),
            source,
        })?;
        let Some(first) = first_complete_line(&mut file, &path, run)? else {
            return Ok(None);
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
        let status = match last {
            LastLine::Text(line) => match Event::read(&line) {
                Ok(event) => match event.kind() {
                    Kind::RunCompleted(completed) => SummaryStatus::Ended(completed.status),
                    _ => SummaryStatus::Incomplete,
                },
                // The last complete line cannot be read as an event: no
                // final event is known for the run.
                Err(_) => SummaryStatus::Incomplete,
            },
            // The last complete line is not UTF-8: no final event is
            // known for the run either, and one damaged file does not
            // hide the others from the listing.
            LastLine::NotUtf8 => SummaryStatus::Incomplete,
        };
        Ok(Some(RunSummary {
            id: run.to_owned(),
            started_at: first_event.at(),
            cwd: started.cwd.clone(),
            model: started.model.clone(),
            status,
        }))
    }
}

/// The file's last complete line, as a listing sees it: the text it
/// holds, or the news that its bytes are not UTF-8. A run whose last
/// line is not UTF-8 is listed as incomplete, not hidden; the other
/// troubles of a last line stay errors.
enum LastLine {
    Text(String),
    NotUtf8,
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
    let mut reader = LineReader::new(file);
    reader.next_line(path, run, 1)
}

/// A line reader: it reads from its reader in pieces of [`PIECE`] and
/// hands out one complete line at a time. The bytes of a piece that no
/// line has used yet are kept between calls, so nothing read is lost.
struct LineReader<'reader, R: Read> {
    reader: &'reader mut R,
    piece: Vec<u8>,
    /// Where the bytes no line has used yet start in the piece.
    from: usize,
    /// Where they end.
    to: usize,
    /// Under test only: the largest number of bytes the line being read
    /// has held at once, across every call so far.
    #[cfg(test)]
    line_bytes_held: usize,
}

impl<'reader, R: Read> LineReader<'reader, R> {
    fn new(reader: &'reader mut R) -> Self {
        Self {
            reader,
            piece: vec![0u8; PIECE],
            from: 0,
            to: 0,
            #[cfg(test)]
            line_bytes_held: 0,
        }
    }

    /// Records, under test only, how many bytes the line being read now
    /// holds.
    #[cfg(test)]
    fn note_line_held(&mut self, held: usize) {
        self.line_bytes_held = self.line_bytes_held.max(held);
    }

    /// The next complete line, without its newline. None when the reader
    /// ends before a newline: the bytes after the final newline are half
    /// a line, left by a crash, and are dropped whatever their length. A
    /// complete line longer than [`LINE_CAP`] is refused as line
    /// `number`; the refusal holds about the cap plus two pieces, and
    /// the rest of the line was only scanned, never held.
    fn next_line(
        &mut self,
        path: &Path,
        run: &str,
        number: u64,
    ) -> Result<Option<String>, StoreError> {
        let mut bytes: Vec<u8> = Vec::new();
        loop {
            if self.from == self.to {
                self.from = 0;
                let read = self
                    .reader
                    .read(&mut self.piece)
                    .map_err(|source| StoreError::Io {
                        path: path.to_owned(),
                        source,
                    })?;
                if read == 0 {
                    // The reader ends with no newline: everything gathered
                    // here is half a line and is dropped.
                    return Ok(None);
                }
                self.to = read;
            }
            let newline = self
                .piece
                .iter()
                .skip(self.from)
                .take(self.to.saturating_sub(self.from))
                .position(|byte| *byte == b'\n');
            if let Some(at) = newline {
                // The line is whole: everything before the newline.
                for byte in self.piece.iter().skip(self.from).take(at) {
                    bytes.push(*byte);
                }
                #[cfg(test)]
                self.note_line_held(bytes.len());
                self.from = self.from.saturating_add(at).saturating_add(1);
                if bytes.len() > LINE_CAP {
                    return Err(StoreError::LineTooLong {
                        run: run.to_owned(),
                        line: number,
                    });
                }
                return String::from_utf8(bytes)
                    .map(Some)
                    .map_err(|_| StoreError::BadLine {
                        run: run.to_owned(),
                        line: number,
                        reason: "the line is not UTF-8".to_owned(),
                    });
            }
            // No newline in the piece. Hold at most the cap plus one
            // byte: past that the line is certainly over the cap,
            // whatever follows.
            let span = self.to.saturating_sub(self.from);
            let room = (LINE_CAP + 1).saturating_sub(bytes.len());
            let keep = span.min(room);
            for byte in self.piece.iter().skip(self.from).take(keep) {
                bytes.push(*byte);
            }
            #[cfg(test)]
            self.note_line_held(bytes.len());
            self.from = self.from.saturating_add(keep);
            if bytes.len() > LINE_CAP && self.rest_holds_newline(path)? {
                // The line is whole and over the cap; the rest of it was
                // scanned, never held.
                return Err(StoreError::LineTooLong {
                    run: run.to_owned(),
                    line: number,
                });
            }
        }
    }

    /// Scans for a newline the piece's bytes no line has used yet, then
    /// every later piece, holding nothing: past the cap the line's body
    /// is not wanted, only whether a newline ever comes. True when a
    /// newline is found; false when the reader ends first, and the bytes
    /// are half a line to be dropped.
    fn rest_holds_newline(&mut self, path: &Path) -> Result<bool, StoreError> {
        if self
            .piece
            .iter()
            .skip(self.from)
            .take(self.to.saturating_sub(self.from))
            .any(|byte| *byte == b'\n')
        {
            return Ok(true);
        }
        self.from = self.to;
        loop {
            let read = self
                .reader
                .read(&mut self.piece)
                .map_err(|source| StoreError::Io {
                    path: path.to_owned(),
                    source,
                })?;
            if read == 0 {
                return Ok(false);
            }
            if self.piece.iter().take(read).any(|byte| *byte == b'\n') {
                return Ok(true);
            }
            self.from = read;
            self.to = read;
        }
    }
}

/// The file's last complete line: the bytes between its last two
/// newlines, or between its start and its only newline. The bytes after
/// the last newline are half a line and are dropped. None when the file
/// holds no complete line. Reading goes backwards from the end a window
/// at a time, so a long run's body is never read; a last complete line
/// longer than [`LINE_CAP`] is refused, and one that is not UTF-8 comes
/// back as [`LastLine::NotUtf8`], so a listing can show the run instead
/// of failing. Counting the too-long line's number runs a full pass
/// over the file.
fn last_complete_line(
    file: &mut File,
    path: &Path,
    run: &str,
) -> Result<Option<LastLine>, StoreError> {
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
    let line = match String::from_utf8(bytes) {
        Ok(line) => LastLine::Text(line),
        Err(_) => {
            // The last complete line is not UTF-8: the listing shows
            // the run instead of failing, so this is not an error and
            // carries no line number.
            LastLine::NotUtf8
        }
    };
    Ok(Some(line))
}

/// The file's complete lines, counted: one per newline, in pieces of
/// [`PIECE`] that hold nothing of any line. The bytes after the final
/// newline are half a line and are not counted. The writer counts with
/// it too, to name a half line it refuses an append behind.
pub(crate) fn count_lines(file: &mut File, path: &Path) -> Result<u64, StoreError> {
    file.seek(SeekFrom::Start(0))
        .map_err(|source| StoreError::Io {
            path: path.to_owned(),
            source,
        })?;
    let mut piece = vec![0u8; PIECE];
    let mut count: u64 = 0;
    loop {
        let read = file.read(&mut piece).map_err(|source| StoreError::Io {
            path: path.to_owned(),
            source,
        })?;
        if read == 0 {
            return Ok(count);
        }
        let newlines = piece
            .iter()
            .take(read)
            .filter(|byte| **byte == b'\n')
            .count();
        count = count.saturating_add(
            u64::try_from(newlines).expect("a piece holds fewer newlines than a u64 counts"),
        );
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
    /// When the run has no file, a path exists there and is not a
    /// regular file, or a line cannot be read from it.
    pub(crate) fn read_lines(&self, run: &str) -> Result<Vec<String>, StoreError> {
        let path = session_path(&self.root, run)?;
        // Refuse without opening: opening a first-in-first-out file
        // waits for a writer, and opening a link would read another
        // run's file. The link's own type is looked at, never its target.
        let entry = std::fs::symlink_metadata(&path).map_err(|source| StoreError::Io {
            path: path.clone(),
            source,
        })?;
        if !entry.is_file() {
            return Err(StoreError::NotARegularFile { path: path.clone() });
        }
        let mut file = File::open(&path).map_err(|source| StoreError::Io {
            path: path.clone(),
            source,
        })?;
        let mut lines = Vec::new();
        let mut number: u64 = 0;
        let mut reader = LineReader::new(&mut file);
        while let Some(line) = reader.next_line(&path, run, number.saturating_add(1))? {
            number = number.saturating_add(1);
            lines.push(line);
        }
        Ok(lines)
    }

    /// The line of runs a resumed run continues, oldest first, read
    /// back into one conversation: the walk `omatik run --resume`
    /// does. The id is checked before the store reads anything; each
    /// run's events go through the core's `from_events` on their own,
    /// so a call with no result sits where that run ended; the line is
    /// followed through `run.started.resumed`; a run met twice, or one
    /// the store no longer has, ends the walk without a word; and the
    /// run the caller named must be readable. The run's own id comes
    /// back with the conversation, for the `run.started` of the run
    /// that continues it.
    ///
    /// First written as `resume_from` in `crates/omatik/src/run.rs`,
    /// private to the `omatik` crate, which covered it end to end
    /// only. This crate is the one copy (question 71 of
    /// `SPEC-serve.md`): the `serve` library needs the walk, and a
    /// dependency on `omatik` is a cycle. `omatik run` and the chat
    /// session call it from here, and the binary's copy is gone. Each
    /// caller maps the error to its own shape; the texts are this
    /// crate's.
    ///
    /// # Errors
    /// `StoreError::NotARunId` when the text is not a run id;
    /// the store's own error when the run the caller named cannot be
    /// read; `StoreError::UnreadableConversation` when a run of the
    /// line is there and still cannot be read back into a
    /// conversation.
    pub fn resume_from(&self, resume: &str) -> Result<(RunId, Vec<Message>), StoreError> {
        // The run id is checked before the store reads: what keeps the
        // run safe is plain in the order, and no text outside
        // `sessions/` is opened for a text that was never a run id.
        let id = RunId::from_text(resume).ok_or_else(|| StoreError::NotARunId {
            resume: resume.to_owned(),
        })?;
        // Each run's events are read through `from_events` on their
        // own, so the message it gives a call with no result sits
        // where that run ended, right after the call, and not after
        // the later runs.
        let mut pieces: Vec<Vec<Message>> = Vec::new();
        let mut seen: std::collections::HashSet<RunId> = std::collections::HashSet::new();
        let mut current = Some(id.clone());
        let mut named = true;
        while let Some(one) = current {
            if !seen.insert(one.clone()) {
                // A run met twice is a line someone edited into a
                // loop: the walk stops before that run is read again.
                break;
            }
            let events = match self.read(one.as_str()) {
                Ok(events) => events,
                Err(error) => {
                    // The run the caller named must be readable: a
                    // run that cannot be found is an error here. A run
                    // further back that the store no longer has ends
                    // the walk there.
                    if named {
                        return Err(error);
                    }
                    break;
                }
            };
            let resumed = events.iter().find_map(|event| match event.kind() {
                Kind::RunStarted(started) => started.resumed.clone(),
                _ => None,
            });
            let conversation =
                from_events(&events).map_err(|source| StoreError::UnreadableConversation {
                    run: one.as_str().to_owned(),
                    source,
                })?;
            pieces.push(conversation);
            // Only a text that is a run id is followed; anything else
            // ends the line.
            current = resumed.as_deref().and_then(RunId::from_text);
            named = false;
        }
        // The pieces were collected newest first, so the oldest run's
        // messages go into the conversation first.
        let mut conversation = Vec::new();
        for piece in pieces.into_iter().rev() {
            conversation.extend(piece);
        }
        Ok((id, conversation))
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
    use omatik_core::conversation::{Message, Part};
    use omatik_core::event::{
        EXAMPLE_RUN, Event, Kind, MessageCompleted, Prompt, Role, RunCompleted, RunStarted,
        RunStatus,
    };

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
    fn a_line_over_the_cap_is_refused_while_about_the_cap_plus_two_pieces_are_held() {
        use std::collections::VecDeque;
        use std::path::Path;

        /// A reader that yields a line of more than the cap with no
        /// newline in it, then the newline.
        struct OverTheCap {
            left: VecDeque<u8>,
        }
        impl std::io::Read for OverTheCap {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let mut given: usize = 0;
                for slot in buf.iter_mut() {
                    let Some(byte) = self.left.pop_front() else {
                        break;
                    };
                    *slot = byte;
                    given = given.saturating_add(1);
                }
                Ok(given)
            }
        }
        // Several pieces past the cap, so a reader that held the whole
        // line would hold far more than the cap plus two pieces, and the
        // recorded size can only stay under that bound if the reader
        // really stopped holding the line's body.
        let mut payload = VecDeque::new();
        payload.extend(std::iter::repeat_n(b'x', super::LINE_CAP + 4 * 1024 * 1024));
        payload.push_back(b'\n');
        let mut reader = OverTheCap { left: payload };
        let run = "e".repeat(32);
        let mut lines = super::LineReader::new(&mut reader);
        let error = lines.next_line(Path::new("nowhere"), &run, 1).unwrap_err();
        assert!(matches!(error, StoreError::LineTooLong { line: 1, .. }));
        assert!(
            lines.line_bytes_held <= super::LINE_CAP + 2 * super::PIECE,
            "the refusal came with {} bytes of the line held, more than about the cap plus two pieces",
            lines.line_bytes_held
        );
    }

    #[test]
    fn a_valid_line_longer_than_one_piece_is_read_back_whole() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run = "1".repeat(32);
        // A prompt of about 100 KiB: its line spans more than one piece,
        // and every other long line in this suite is a refused one.
        let long_text = "x".repeat(100 * 1024);
        let long = Event::new(
            &run,
            1,
            10,
            Kind::Prompt(Prompt {
                role: Role::User,
                text: long_text,
            }),
        );
        store.append(&long).unwrap();
        // A second line behind the long one: what a reader keeps of a
        // piece between calls shows itself here.
        let short = completed(&run, 2, 20);
        store.append(&short).unwrap();
        let events = store.read(&run).unwrap();
        assert_eq!(events, vec![long, short]);
    }

    #[test]
    fn a_half_line_longer_than_the_cap_at_the_end_is_dropped_without_a_word() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let events = example_events();
        let run = events.first().unwrap().run().to_owned();
        store.append(events.first().unwrap()).unwrap();
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(session_file(&dir, &run))
            .unwrap();
        // More than the cap, with no newline: half a line, dropped
        // whatever its length.
        file.write_all("x".repeat(16 * 1024 * 1024 + 1).as_bytes())
            .unwrap();
        assert_eq!(store.read(&run).unwrap().len(), 1);
    }

    #[test]
    fn a_first_line_longer_than_the_cap_is_refused_when_a_listing_summarizes_it() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run = "f".repeat(32);
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(session_file(&dir, &run))
            .unwrap();
        file.write_all("x".repeat(16 * 1024 * 1024 + 1).as_bytes())
            .unwrap();
        file.write_all(b"\n").unwrap();
        file.write_all(
            started(&run, 10, "/home/me/app")
                .to_line()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
        file.write_all(b"\n").unwrap();
        let error = store.list().unwrap_err();
        assert!(matches!(error, StoreError::LineTooLong { line: 1, .. }));
    }

    #[test]
    fn a_first_complete_line_that_is_not_utf8_makes_the_listing_fail_naming_line_1() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run = "3".repeat(32);
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(session_file(&dir, &run))
            .unwrap();
        // The first complete line is not UTF-8; the last one is good, so
        // the failure can only come from the first line. Pinned: today
        // this fails the whole listing at line 1; whether it should is
        // the owner's decision.
        file.write_all(&[0xff, 0xfe]).unwrap();
        file.write_all(b"\n").unwrap();
        file.write_all(
            started(&run, 10, "/home/me/app")
                .to_line()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
        file.write_all(b"\n").unwrap();
        let error = store.list().unwrap_err();
        assert!(
            matches!(error, StoreError::BadLine { line: 1, .. }),
            "the listing gave {error}"
        );
        assert!(
            error.to_string().contains("not UTF-8"),
            "the listing gave {error}"
        );
    }

    #[test]
    fn a_last_complete_line_that_is_not_utf8_lists_the_run_as_incomplete() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run_whole = "1".repeat(32);
        let run_damaged = "2".repeat(32);
        store
            .append(&started(&run_whole, 100, "/home/me/app"))
            .unwrap();
        store.append(&completed(&run_whole, 2, 110)).unwrap();
        store
            .append(&started(&run_damaged, 200, "/home/me/app"))
            .unwrap();
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(session_file(&dir, &run_damaged))
            .unwrap();
        // The damaged run's last complete line is not UTF-8.
        file.write_all(&[0xff, 0xfe]).unwrap();
        file.write_all(b"\n").unwrap();
        // One damaged file does not hide the other runs: both are
        // listed, the damaged one as incomplete.
        let runs = store.list().unwrap();
        assert_eq!(runs.len(), 2);
        let whole = runs.iter().find(|run| run.id == run_whole).unwrap();
        assert_eq!(
            whole.status,
            crate::read::SummaryStatus::Ended(RunStatus::Completed)
        );
        let damaged = runs.iter().find(|run| run.id == run_damaged).unwrap();
        assert_eq!(damaged.status, crate::read::SummaryStatus::Incomplete);
        // `latest` is built on `list`: the damaged run started last, so
        // it is named as the latest, and reading it fails with its line.
        let latest = store.latest("/home/me/app").unwrap().unwrap();
        assert_eq!(latest.id, run_damaged);
        let error = store.read(&run_damaged).unwrap_err();
        assert!(
            matches!(error, StoreError::BadLine { line: 2, .. }),
            "the read gave {error}"
        );
        assert!(
            error.to_string().contains("not UTF-8"),
            "the read gave {error}"
        );
    }

    /// Reading a run whose last complete line is not UTF-8 fails and
    /// names the line. The listing's kindness with a last line does not
    /// touch the read.
    #[test]
    fn reading_a_run_whose_last_complete_line_is_not_utf8_names_the_line() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run = "4".repeat(32);
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(session_file(&dir, &run))
            .unwrap();
        file.write_all(
            started(&run, 10, "/home/me/app")
                .to_line()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
        file.write_all(b"\n").unwrap();
        file.write_all(&[0xff, 0xfe]).unwrap();
        file.write_all(b"\n").unwrap();
        let error = store.read(&run).unwrap_err();
        assert!(
            matches!(error, StoreError::BadLine { line: 2, .. }),
            "the read gave {error}"
        );
        assert!(
            error.to_string().contains("not UTF-8"),
            "the read gave {error}"
        );
    }

    #[test]
    fn a_last_complete_line_that_is_text_but_not_an_event_lists_the_run_as_incomplete() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run = "2".repeat(32);
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(session_file(&dir, &run))
            .unwrap();
        file.write_all(
            started(&run, 10, "/home/me/app")
                .to_line()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
        file.write_all(b"\n").unwrap();
        // The last complete line is text a reader can hold but not read
        // as an event. Pinned: today the run is listed as incomplete;
        // whether it should be an error is the owner's decision.
        file.write_all(b"not json\n").unwrap();
        let runs = store.list().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(
            runs.first().unwrap().status,
            crate::read::SummaryStatus::Incomplete
        );
    }

    #[test]
    fn a_file_with_no_complete_line_is_not_a_run_and_the_listing_skips_it() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run_earlier = "1".repeat(32);
        let run_later = "2".repeat(32);
        store
            .append(&started(&run_earlier, 100, "/home/me/app"))
            .unwrap();
        store
            .append(&started(&run_later, 200, "/home/me/app"))
            .unwrap();
        // A zero-byte file, and one holding half a line: neither is a run.
        fs::write(session_file(&dir, &"7".repeat(32)), "").unwrap();
        fs::write(session_file(&dir, &"8".repeat(32)), "{\"v\":1,\"run\"").unwrap();
        let runs = store.list().unwrap();
        assert_eq!(runs.len(), 2);
        assert!(
            runs.iter()
                .all(|run| run.id == run_earlier || run.id == run_later)
        );
        let latest = store.latest("/home/me/app").unwrap().unwrap();
        assert_eq!(latest.id, run_later);
    }

    #[test]
    fn with_no_good_run_the_listing_is_empty_and_latest_is_none() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        fs::write(session_file(&dir, &"9".repeat(32)), "").unwrap();
        fs::write(session_file(&dir, &"a".repeat(32)), "{\"v\":1").unwrap();
        assert_eq!(store.list().unwrap(), Vec::new());
        assert!(store.latest("/home/me/app").unwrap().is_none());
    }

    #[test]
    fn an_entry_that_is_not_a_regular_file_is_left_out_of_the_listing() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run_earlier = "1".repeat(32);
        let run_later = "2".repeat(32);
        store
            .append(&started(&run_earlier, 100, "/home/me/app"))
            .unwrap();
        store
            .append(&started(&run_later, 200, "/home/me/app"))
            .unwrap();
        // A directory with a run's name, and a link to another run's file.
        std::fs::create_dir(session_file(&dir, &"3".repeat(32))).unwrap();
        std::os::unix::fs::symlink(
            session_file(&dir, &run_earlier),
            session_file(&dir, &"4".repeat(32)),
        )
        .unwrap();
        let runs = store.list().unwrap();
        assert_eq!(runs.len(), 2);
        assert!(
            runs.iter()
                .all(|run| run.id == run_earlier || run.id == run_later)
        );
    }

    #[test]
    fn read_and_append_refuse_a_directory_with_a_runs_name() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run_dir = "3".repeat(32);
        std::fs::create_dir(session_file(&dir, &run_dir)).unwrap();
        let error = store.read(&run_dir).unwrap_err();
        assert!(
            matches!(error, StoreError::NotARegularFile { .. }),
            "read gave {error}"
        );
        let error = store
            .append(&started(&run_dir, 100, "/home/me/app"))
            .unwrap_err();
        assert!(
            matches!(error, StoreError::NotARegularFile { .. }),
            "append gave {error}"
        );
    }

    #[test]
    fn a_symbolic_link_with_a_runs_name_is_refused_and_its_target_keeps_its_bytes() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run_target = "1".repeat(32);
        let run_link = "2".repeat(32);
        store
            .append(&started(&run_target, 100, "/home/me/app"))
            .unwrap();
        store.append(&completed(&run_target, 2, 200)).unwrap();
        let target = session_file(&dir, &run_target);
        let before = fs::read(&target).unwrap();
        std::os::unix::fs::symlink(&target, session_file(&dir, &run_link)).unwrap();
        let error = store.read(&run_link).unwrap_err();
        assert!(
            matches!(error, StoreError::NotARegularFile { .. }),
            "read gave {error}"
        );
        let error = store
            .append(&started(&run_link, 300, "/home/me/app"))
            .unwrap_err();
        assert!(
            matches!(error, StoreError::NotARegularFile { .. }),
            "append gave {error}"
        );
        assert_eq!(fs::read(&target).unwrap(), before);
    }

    #[test]
    fn creating_a_runs_file_does_not_follow_a_link_planted_where_it_would_be() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run_target = "1".repeat(32);
        let run_new = "2".repeat(32);
        store
            .append(&started(&run_target, 100, "/home/me/app"))
            .unwrap();
        let target = session_file(&dir, &run_target);
        let before = fs::read(&target).unwrap();
        std::os::unix::fs::symlink(&target, session_file(&dir, &run_new)).unwrap();
        let error = store
            .append(&started(&run_new, 300, "/home/me/app"))
            .unwrap_err();
        assert!(
            matches!(error, StoreError::NotARegularFile { .. }),
            "append gave {error}"
        );
        assert_eq!(fs::read(&target).unwrap(), before);
    }

    #[test]
    fn a_first_in_first_out_file_with_a_runs_name_is_refused_without_being_opened() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run_good = "1".repeat(32);
        let run_fifo = "2".repeat(32);
        store
            .append(&started(&run_good, 100, "/home/me/app"))
            .unwrap();
        let fifo = session_file(&dir, &run_fifo);
        let fifo_is_here = match std::process::Command::new("mkfifo").arg(&fifo).status() {
            Ok(status) if status.success() => true,
            Ok(status) => panic!("mkfifo failed: {status}"),
            Err(error) => {
                // mkfifo is not on this machine; the skip is announced,
                // never silent.
                eprintln!("skipped: mkfifo is not available: {error}");
                false
            }
        };
        if !fifo_is_here {
            return;
        }
        let within = std::time::Duration::from_secs(5);
        // The listing answers at once, never opening the fifo.
        let (sender, receiver) = std::sync::mpsc::channel();
        let listing = store.clone();
        thread::spawn(move || {
            let _ = sender.send(listing.list().map(|runs| runs.len()));
        });
        match receiver.recv_timeout(within) {
            Ok(Ok(1)) => {}
            Ok(Ok(count)) => panic!("the listing gave {count} runs, not 1"),
            Ok(Err(error)) => panic!("the listing failed: {error}"),
            Err(_) => panic!("the listing did not answer within five seconds"),
        }
        // Reading refuses the fifo without opening it.
        let (sender, receiver) = std::sync::mpsc::channel();
        let reading = store.clone();
        let run_read = run_fifo.clone();
        thread::spawn(move || {
            let _ = sender.send(reading.read(&run_read).map(|events| events.len()));
        });
        match receiver.recv_timeout(within) {
            Ok(Err(error)) => {
                assert!(
                    matches!(error, StoreError::NotARegularFile { .. }),
                    "read gave {error}"
                )
            }
            Ok(Ok(_)) => panic!("the fifo was opened and read"),
            Err(_) => panic!("the read did not answer within five seconds"),
        }
        // Appending refuses the fifo without opening it.
        let (sender, receiver) = std::sync::mpsc::channel();
        let appending = store.clone();
        thread::spawn(move || {
            let _ = sender.send(appending.append(&started(&run_fifo, 200, "/home/me/app")));
        });
        match receiver.recv_timeout(within) {
            Ok(Err(error)) => assert!(
                matches!(error, StoreError::NotARegularFile { .. }),
                "append gave {error}"
            ),
            Ok(Ok(())) => panic!("the fifo was opened and written"),
            Err(_) => panic!("the append did not answer within five seconds"),
        }
    }

    #[test]
    fn the_listing_is_oldest_first_by_when_the_runs_started() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        // The files are written in the opposite order of their starts.
        let run_late = "1".repeat(32);
        let run_middle = "2".repeat(32);
        let run_early = "3".repeat(32);
        store
            .append(&started(&run_late, 300, "/home/me/app"))
            .unwrap();
        store
            .append(&started(&run_middle, 200, "/home/me/app"))
            .unwrap();
        store
            .append(&started(&run_early, 100, "/home/me/app"))
            .unwrap();
        let runs = store.list().unwrap();
        let ids: Vec<&str> = runs.iter().map(|run| run.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![run_early.as_str(), run_middle.as_str(), run_late.as_str()]
        );
    }

    #[test]
    fn a_name_that_is_not_a_run_id_is_not_a_run_in_the_listing() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run_good = "1".repeat(32);
        store
            .append(&started(&run_good, 100, "/home/me/app"))
            .unwrap();
        // An upper-case id, and a run id without the .jsonl suffix.
        fs::write(session_file(&dir, &"A".repeat(32)), "").unwrap();
        fs::write(dir.path().join("sessions").join("1".repeat(32)), "").unwrap();
        let runs = store.list().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs.first().unwrap().id, run_good);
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

    /// A user's `prompt` event.
    fn prompted(run: &str, seq: u64, at: u64, text: &str) -> Event {
        Event::new(
            run,
            seq,
            at,
            Kind::Prompt(Prompt {
                role: Role::User,
                text: text.to_owned(),
            }),
        )
    }

    /// A `message.completed` event of the model's text.
    fn message_completed(run: &str, seq: u64, at: u64, text: &str) -> Event {
        Event::new(
            run,
            seq,
            at,
            Kind::MessageCompleted(MessageCompleted {
                text: text.to_owned(),
            }),
        )
    }

    /// A `run.started` that names the run it continues.
    fn started_resuming(run: &str, at: u64, cwd: &str, resumed: Option<&str>) -> Event {
        Event::new(
            run,
            1,
            at,
            Kind::RunStarted(RunStarted {
                cwd: cwd.to_owned(),
                model: "qwen3:8b".to_owned(),
                resumed: resumed.map(str::to_owned),
            }),
        )
    }

    /// The user's prompt and the model's answer of one run, as the
    /// conversation read back holds them.
    fn a_run_of_two_messages(
        store: &SessionStore,
        run: &str,
        at: u64,
        prompt: &str,
        answer: &str,
        resumed: Option<&str>,
    ) {
        store
            .append(&started_resuming(run, at, "/home/me/app", resumed))
            .unwrap();
        store
            .append(&prompted(run, 2, at.saturating_add(1), prompt))
            .unwrap();
        store
            .append(&message_completed(run, 3, at.saturating_add(2), answer))
            .unwrap();
        store
            .append(&completed(run, 4, at.saturating_add(3)))
            .unwrap();
    }

    /// The line of two runs comes back oldest first: each run's
    /// messages in the order that run said them, the older run's
    /// before the newer's, and the id of the run the caller named.
    #[test]
    fn the_line_of_two_runs_comes_back_oldest_first_with_the_named_id() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run_old = "a".repeat(32);
        let run_new = "b".repeat(32);
        a_run_of_two_messages(
            &store,
            &run_old,
            10,
            "Fix the failing test",
            "It passes now.",
            None,
        );
        a_run_of_two_messages(
            &store,
            &run_new,
            20,
            "Run it once more",
            "Done.",
            Some(&run_old),
        );

        let (id, conversation) = store.resume_from(&run_new).unwrap();
        assert_eq!(id.as_str(), run_new);
        use omatik_core::conversation::Role as ConversationRole;
        let message = |role: ConversationRole, text: &str| Message {
            role,
            parts: vec![Part::Text {
                text: text.to_owned(),
            }],
        };
        // The older run's two messages first, then the newer run's
        // two, each in the order its run said them.
        assert_eq!(
            conversation,
            vec![
                message(ConversationRole::User, "Fix the failing test"),
                message(ConversationRole::Assistant, "It passes now."),
                message(ConversationRole::User, "Run it once more"),
                message(ConversationRole::Assistant, "Done."),
            ]
        );
    }

    /// A run met twice ends the walk: a line someone edited into a
    /// loop is read once, each run's messages once, and the walk does
    /// not come back.
    #[test]
    fn a_run_met_twice_ends_the_walk_and_each_run_is_read_once() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run_a = "c".repeat(32);
        let run_b = "d".repeat(32);
        // Each names the other as the run it continues: a line someone
        // edited into a loop.
        a_run_of_two_messages(&store, &run_a, 10, "one", "two", Some(&run_b));
        a_run_of_two_messages(&store, &run_b, 20, "three", "four", Some(&run_a));

        // A deadline: when the walk's stop at a run met twice is
        // undone, the walk loops for ever, and this test fails at the
        // bound instead of hanging.
        let (sender, receiver) = std::sync::mpsc::channel();
        let walk_store = store.clone();
        std::thread::spawn(move || {
            let outcome = walk_store.resume_from(&run_a);
            let _ = sender.send(outcome.map(|(_, conversation)| conversation));
        });
        let conversation = receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the walk ends inside the bound")
            .expect("the walk of two good runs answers");
        assert_eq!(
            conversation.len(),
            4,
            "two runs of two messages, each read once: {conversation:?}"
        );
    }

    /// A run further back that the store no longer has ends the walk
    /// without a word: what is there is still read back, and the id
    /// the caller named comes back all the same.
    #[test]
    fn a_run_of_the_line_that_is_gone_ends_the_walk_without_a_word() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run_gone = "e".repeat(32);
        let run_new = "f".repeat(32);
        a_run_of_two_messages(&store, &run_new, 20, "again", "Ok.", Some(&run_gone));

        let (id, conversation) = store.resume_from(&run_new).unwrap();
        assert_eq!(id.as_str(), run_new);
        assert_eq!(
            conversation.len(),
            2,
            "only the run that is there: {conversation:?}"
        );
    }

    /// The run the caller named must be readable: a text that is no
    /// run id is an error, and so is a run id the store has no file
    /// for. Neither is a walk that comes back empty.
    #[test]
    fn a_text_that_is_no_run_id_is_an_error_and_a_missing_named_run_is_one_too() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run = "1".repeat(32);
        a_run_of_two_messages(&store, &run, 10, "one", "two", None);

        let error = store.resume_from("no run id").unwrap_err();
        assert!(
            matches!(error, StoreError::NotARunId { .. }),
            "the text is no run id: {error}"
        );
        assert!(error.to_string().contains("not a run id"), "{error}");

        let run_missing = "2".repeat(32);
        let error = store.resume_from(&run_missing).unwrap_err();
        assert!(
            matches!(error, StoreError::Io { .. }),
            "the named run cannot be read: {error}"
        );
    }

    /// A run of the line that is there and still cannot be read back
    /// into a conversation is heard: a damaged store is an error that
    /// names the run, while a run of the line that is gone would have
    /// ended the walk without a word.
    #[test]
    fn a_run_that_is_there_and_holds_no_conversation_is_an_error() {
        let dir = TestDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let run_damaged = "7".repeat(32);
        let run_new = "8".repeat(32);
        // A run whose first line is a tool call: no message of the
        // model came before it, so the events hold no conversation
        // this build can read. The line is written as it stands in a
        // session file, the way a damaged store has it.
        let line = format!(
            "{{\"v\":1,\"run\":\"{run_damaged}\",\"seq\":1,\"at\":10,\
             \"kind\":\"tool.call\",\"call\":\"call_1\",\"tool\":\"shell\",\
             \"arguments\":{{\"command\":\"ls\"}}}}\n"
        );
        fs::write(session_file(&dir, &run_damaged), line).unwrap();
        a_run_of_two_messages(&store, &run_new, 20, "again", "Ok.", Some(&run_damaged));

        let error = store.resume_from(&run_new).unwrap_err();
        assert!(
            matches!(error, StoreError::UnreadableConversation { .. }),
            "a run that is there and holds no conversation: {error}"
        );
        assert!(
            error.to_string().contains(&run_damaged),
            "the error names the run: {error}"
        );
    }
}
