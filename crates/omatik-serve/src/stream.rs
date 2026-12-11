//! A run's events to server-sent events.
//!
//! One server-sent event per omatik event, and the event line
//! unchanged in `data`, so one format serves a script, a session
//! file, and a client on the network:
//!
//! ```text
//! id: 4
//! event: tool.call
//! data: {"v":1,"run":"…","seq":4,"at":…,"kind":"tool.call",…}
//! ```
//!
//! The `event:` field is taken from the line's own `kind` field, so
//! `data` and `event` can never disagree. A comment line goes out
//! while a run is quiet, so a proxy does not close the stream. And a
//! client that is slow or gone must not fail the run: the sink hands
//! each event to that run's stream, and takes a receiver that is gone
//! as "nobody is listening", never as an error. The store keeps the
//! run, and `/events` has the rest.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use omatik_core::adapter::Cancel;
use omatik_core::adapter::{AdapterError, BoxFut, EventSink};
use omatik_core::event::{Event, EventError};
use tokio::sync::mpsc;

use crate::Inner;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;

/// One server-sent event: the event's number as `id`, the kind as the
/// line itself spells it as `event`, and the line unchanged as `data`.
///
/// # Errors
/// When the event cannot be written as its line. No event of a known
/// kind today cannot; the shape keeps writing and reading uniform.
pub(crate) fn sse_text(event: &Event) -> Result<String, EventError> {
    let line = event.to_line()?;
    // The kind comes from the line itself, not from the event's type:
    // the core has no function that gives a kind its name, and this
    // way `data` and `event` can never disagree.
    let kind = serde_json::from_str::<serde_json::Value>(&line)
        .ok()
        .and_then(|value| {
            value
                .get("kind")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    Ok(format!(
        "id: {}\nevent: {}\ndata: {}\n\n",
        event.seq(),
        kind,
        line
    ))
}

/// The stream's sink of one run: it hands each event to that run's
/// stream. When the client is gone, the receiver is gone, and the
/// sink takes that as "nobody is listening" and answers `Ok`, never
/// an error: the run goes on to its end, and `/events` has the rest.
pub(crate) struct StreamSink {
    /// The events of that run's stream, one server-sent event of
    /// text each.
    events: mpsc::Sender<String>,
}

impl StreamSink {
    /// The sink of one stream, on the channel the stream reads from.
    pub(crate) fn new(events: mpsc::Sender<String>) -> Self {
        Self { events }
    }
}

impl EventSink for StreamSink {
    fn sink(&self, event: &Event) -> BoxFut<'static, Result<(), AdapterError>> {
        // The text is built before the future, and the sender goes
        // along by its clone: the future is 'static, and holds no
        // borrow of the sink or of the event.
        let text = sse_text(event).map_err(|error| AdapterError::new(error.to_string()));
        let events = self.events.clone();
        Box::pin(async move {
            let text = text?;
            // A receiver that is gone is nobody listening: `Ok`. A
            // send to a listener that is slow waits until it reads,
            // which holds the run to the pace of its reader.
            let _ = events.send(text).await;
            Ok(())
        })
    }
}

/// The body of one run's stream: what its sink hands over, with a
/// comment line every `quiet_interval` while the run is quiet. The
/// body ends when the run's task drops its sender, after
/// `run.completed`. A client that goes is never reached back: the
/// run goes on without its stream.
pub(crate) fn stream_body(
    events: mpsc::Receiver<String>,
    quiet_interval: Duration,
    state: Arc<Inner>,
    run: String,
    cancel: Cancel,
) -> Body {
    let (lines, lines_receiver) = mpsc::channel::<String>(32);
    tokio::spawn(pump(events, lines, quiet_interval, state, run, cancel));
    Body::from_stream(ReceiverStream::new(lines_receiver).map(Ok::<_, std::io::Error>))
}

/// Carries the events of one run to its stream, one comment line each
/// time the run is quiet for the interval, and ends when the run's
/// sender is gone, after `run.completed`. When the stream's client is
/// gone, the listener is marked so and a question the run waits on is
/// denied — no call is left waiting for a person who is not there —
/// and from then on the events are taken and dropped: the sink
/// answers them as taken, and the run never blocks on a listener
/// that is not there.
pub(crate) async fn pump(
    mut events: mpsc::Receiver<String>,
    lines: mpsc::Sender<String>,
    quiet_interval: Duration,
    state: Arc<Inner>,
    run: String,
    cancel: Cancel,
) {
    loop {
        match tokio::time::timeout(quiet_interval, events.recv()).await {
            Ok(Some(text)) => {
                if forward(text, &lines, &cancel, state.clone(), run.clone()).await {
                    // The listener counts as gone: its events are
                    // dropped from here on, and the sink is answered
                    // to the run's end.
                    while events.recv().await.is_some() {}
                    break;
                }
            }
            // The run is over: its last event, `run.completed`, went
            // out, and the stream ends after it.
            Ok(None) => break,
            Err(_quiet) => {
                let text = ": keep-alive\n\n".to_owned();
                if forward(text, &lines, &cancel, state.clone(), run.clone()).await {
                    while events.recv().await.is_some() {}
                    break;
                }
            }
        }
    }
}

/// How long one send may wait after the run's cancel: long enough
/// that a client reading at any pace takes the event, short enough
/// that a cancel is never delayed past it (question 74).
const SEND_BOUND: Duration = Duration::from_secs(1);

/// How often the send looks at the run's cancel flag while it waits.
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// Waits until the run's cancel flag is set. The core has no watch
/// to hand out, so the wait looks at the flag from time to time.
async fn when_cancelled(cancel: &Cancel) {
    loop {
        if cancel.is_cancelled() {
            return;
        }
        tokio::time::sleep(CANCEL_POLL).await;
    }
}

/// Carries one event (or one quiet line) to the stream, and answers
/// whether the pump is over. The send waits for its reader and, at
/// the same time, for the run's cancel; when the signal comes first,
/// the same send gets the bound of [`SEND_BOUND`] — the event is
/// neither lost nor doubled, the future that holds it is kept. When
/// the bound passes, the listener counts as gone: its events are
/// dropped from here on, and the run reaches its next step and ends
/// `stopped`, whatever its client does (question 74).
async fn forward(
    text: String,
    lines: &mpsc::Sender<String>,
    cancel: &Cancel,
    state: Arc<Inner>,
    run: String,
) -> bool {
    let mut send = Box::pin(lines.send(text));
    let sent = tokio::select! {
        sent = send.as_mut() => Some(sent),
        _ = when_cancelled(cancel) => None,
    };
    let sent = match sent {
        Some(sent) => sent,
        // The cancel came first: the send is bounded now.
        None => match tokio::time::timeout(SEND_BOUND, send.as_mut()).await {
            Ok(sent) => sent,
            Err(_bound) => {
                state.mark_listener_gone(&run);
                let _denied = state.deny_waiting_question(&run).await;
                return true;
            }
        },
    };
    if sent.is_err() {
        // The client is gone: the run goes on without its stream.
        state.mark_listener_gone(&run);
        let _denied = state.deny_waiting_question(&run).await;
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    use omatik_core::adapter::{BoxFut, Cancel};
    use omatik_core::event::{
        Answer, Event, Kind, MessageDelta, PermissionAnswered, RunCompleted, RunStarted, RunStatus,
        ToolCall,
    };
    use omatik_store::SessionStore;

    use super::sse_text;
    use crate::{ActiveRun, Inner, ServeControl};

    /// A builder that is never asked: no test of this module builds
    /// an agent.
    struct NoBuilder;

    impl crate::AgentBuilder for NoBuilder {
        fn build(
            &self,
            _run: &omatik_core::run::RunId,
            _cwd: &std::path::Path,
            _cancel: &omatik_core::adapter::Cancel,
        ) -> BoxFut<'static, Result<crate::BuiltAgent, String>> {
            Box::pin(std::future::ready(Err(
                "no test of this module builds an agent".to_owned(),
            )))
        }
    }

    /// The state of one pump test: the store in a directory of the
    /// test's own, and the run's entry in it, the way the tests of
    /// `lib.rs` make one.
    fn a_state_with_run(run: &str, cancel: Cancel) -> Arc<Inner> {
        let home = crate::testdir::TestDir::new();
        let state = Arc::new(Inner {
            store: SessionStore::open(home.path()).expect("the store opens"),
            builder: Box::new(NoBuilder),
            token: None,
            quiet_interval: Duration::from_millis(50),
            runs: Mutex::new(HashMap::new()),
            runs_open: Arc::new(AtomicUsize::new(1)),
            cancel_all: ServeControl::new().subscribe_cancel_all(),
        });
        let (answers, waiting) = tokio::sync::mpsc::channel(1);
        drop(answers);
        state.runs.lock().expect("the runs lock holds").insert(
            run.to_owned(),
            ActiveRun {
                cancel,
                questions: waiting,
                listener_gone: false,
                cancelled: false,
            },
        );
        state
    }

    /// The send of a cancelled run ends even though nobody reads: the
    /// channel holds its one line and nobody takes from it, the run's
    /// cancel is set before the call — this test's choice, so the
    /// send is already waiting on a full channel when the cancel
    /// branch is looked at — and `forward` answers true inside three
    /// send bounds, the entry marked `listener_gone` (question 74,
    /// fix round three).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_send_of_a_cancelled_run_ends_at_its_bound_and_marks_the_listener_gone() {
        let run = "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b";
        let cancel = Cancel::new();
        let state = a_state_with_run(run, cancel.clone());
        let (lines, _nobody_reads) = tokio::sync::mpsc::channel(1);
        lines
            .send("the one line the channel holds".to_owned())
            .await
            .expect("the channel takes its one line");
        cancel.cancel();

        let over = tokio::time::timeout(
            super::SEND_BOUND * 3,
            super::forward(
                "an event nobody will take".to_owned(),
                &lines,
                &cancel,
                Arc::clone(&state),
                run.to_owned(),
            ),
        )
        .await
        .expect("the send of a cancelled run ends inside three send bounds");
        assert!(over, "the pump is over: the listener counts as gone");
        let gone = state
            .runs
            .lock()
            .expect("the runs lock holds")
            .get(run)
            .map(|entry| entry.listener_gone)
            .unwrap_or(false);
        assert!(gone, "the entry is marked listener_gone");
    }

    /// Every kind a run writes, one event each: `id` is the `seq`, and
    /// `event` is the `kind` of the line in `data`, for every one of
    /// them. The two agree because both are taken from the same line.
    #[test]
    fn id_is_the_seq_and_event_is_the_kind_of_the_line_itself() {
        let run = "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b";
        let arguments = [("command".to_owned(), serde_json::Value::from("cargo test"))]
            .into_iter()
            .collect();
        let events = vec![
            Event::new(
                run,
                1,
                1_765_300_000_000,
                Kind::RunStarted(RunStarted {
                    cwd: "/home/me/app".to_owned(),
                    model: "qwen3:8b".to_owned(),
                    resumed: None,
                }),
            ),
            Event::new(
                run,
                2,
                1_765_300_000_001,
                Kind::MessageDelta(MessageDelta {
                    text: "All done.".to_owned(),
                }),
            ),
            Event::new(
                run,
                3,
                1_765_300_000_002,
                Kind::ToolCall(ToolCall {
                    call: "call_1".to_owned(),
                    tool: "shell".to_owned(),
                    arguments,
                }),
            ),
            Event::new(
                run,
                4,
                1_765_300_000_003,
                Kind::PermissionAnswered(PermissionAnswered {
                    call: "call_1".to_owned(),
                    answer: Answer::Allow,
                }),
            ),
            Event::new(
                run,
                5,
                1_765_300_000_004,
                Kind::RunCompleted(RunCompleted {
                    status: RunStatus::Completed,
                    reason: None,
                    turns: 1,
                    calls: 1,
                    denied: 0,
                    input: 10,
                    output: 5,
                    cost_micros: None,
                }),
            ),
        ];
        for event in &events {
            let text = sse_text(event).expect("the event is written");
            let id = text
                .lines()
                .find_map(|line| line.strip_prefix("id: "))
                .expect("the text holds an id");
            assert_eq!(id, event.seq().to_string(), "the id is the seq");
            let name = text
                .lines()
                .find_map(|line| line.strip_prefix("event: "))
                .expect("the text holds an event");
            let data = text
                .lines()
                .find_map(|line| line.strip_prefix("data: "))
                .expect("the text holds data");
            let line = event.to_line().expect("the line is written");
            assert_eq!(data, line, "data is the event line, unchanged");
            let kind = serde_json::from_str::<serde_json::Value>(data)
                .expect("the data is JSON")
                .get("kind")
                .and_then(serde_json::Value::as_str)
                .expect("the data names its kind")
                .to_owned();
            assert_eq!(name, kind, "the event field is the kind of the line");
        }
    }

    /// A kind this build does not know: the `event` field is the name
    /// as the line spells it, the same words `data` holds, whatever
    /// the kind.
    #[test]
    fn an_unknown_kind_names_itself_in_the_event_field() {
        let run = "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b";
        let line = format!(
            "{{\"v\":1,\"run\":\"{run}\",\"seq\":7,\"at\":9,\
             \"kind\":\"from.a.newer.omatik\",\"whatever\":1}}"
        );
        let event = Event::read(&line).expect("the line is read");
        let text = sse_text(&event).expect("the event is written");
        let name = text
            .lines()
            .find_map(|line| line.strip_prefix("event: "))
            .expect("the text holds an event");
        assert_eq!(name, "from.a.newer.omatik");
        let data = text
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .expect("the text holds data");
        assert_eq!(data, line, "the whole object, unchanged");
    }

    /// The state of a pump test: a server with an empty registry, so
    /// the pump's one look at a run that is not there is answered and
    /// never waited on.
    fn an_empty_state() -> std::sync::Arc<crate::Inner> {
        struct RefusingBuilder;
        impl crate::AgentBuilder for RefusingBuilder {
            fn build(
                &self,
                _run: &omatik_core::run::RunId,
                _cwd: &std::path::Path,
                _cancel: &omatik_core::adapter::Cancel,
            ) -> omatik_core::adapter::BoxFut<'static, Result<crate::BuiltAgent, String>>
            {
                Box::pin(std::future::ready(Err(
                    "no test of this module builds an agent".to_owned(),
                )))
            }
        }
        let home = crate::testdir::TestDir::new();
        std::sync::Arc::new(crate::Inner {
            store: omatik_store::SessionStore::open(home.path()).expect("the store opens"),
            builder: Box::new(RefusingBuilder),
            token: None,
            quiet_interval: Duration::from_millis(30),
            runs: std::sync::Mutex::new(std::collections::HashMap::new()),
            runs_open: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            cancel_all: crate::ServeControl::new().subscribe_cancel_all(),
        })
    }

    /// While a run is quiet, a comment line goes out; the events go
    /// through in order; and when the run's sender is gone, the body
    /// ends after `run.completed`. Every wait has a bound: a wrong
    /// design fails instead of hanging.
    #[tokio::test]
    async fn a_quiet_run_gets_comment_lines_and_the_body_ends_with_its_run() {
        let (events, event_receiver) = tokio::sync::mpsc::channel::<String>(8);
        let (lines, mut lines_receiver) = tokio::sync::mpsc::channel::<String>(8);
        let pump = tokio::spawn(super::pump(
            event_receiver,
            lines,
            Duration::from_millis(30),
            an_empty_state(),
            "no such run".to_owned(),
            omatik_core::adapter::Cancel::new(),
        ));
        // Nothing sent yet: the quiet line comes, inside the bound.
        let first = tokio::time::timeout(Duration::from_secs(2), lines_receiver.recv())
            .await
            .expect("a line comes in time")
            .expect("the channel holds");
        assert!(first.starts_with(':'), "a comment line: {first}");

        events
            .send("id: 1\nevent: run.started\ndata: {}\n\n".to_owned())
            .await
            .expect("the event goes in");
        let second = tokio::time::timeout(Duration::from_secs(2), lines_receiver.recv())
            .await
            .expect("a line comes in time")
            .expect("the channel holds");
        assert!(second.starts_with("id: 1"), "the event itself: {second}");

        // The run's sender is gone: the body ends, and the pump with
        // it.
        drop(events);
        let end = tokio::time::timeout(Duration::from_secs(2), lines_receiver.recv())
            .await
            .expect("the end comes in time");
        assert_eq!(end, None, "the stream is over");
        pump.await.expect("the pump ends");
    }
}
