//! The question and its three answers. The session is the run's `Ask`
//! adapter: when a call needs an answer, it writes two lines and reads
//! one, until the answer is one of `y`, `n` and `a`, or the input is
//! gone, or a stop comes.
//!
//! A stop while a question is open denies the call and ends the run
//! `stopped`, and nothing of the tool runs. The core hands `Ask` no
//! cancel flag, so the session makes this happen itself: it owns both
//! this adapter and the place a stop arrives ([`Shared`], in `chat`),
//! and the two meet at the gate — the stop takes the question's
//! signal from the gate, and the question waits for that signal next
//! to the line it reads, so the read never keeps the stop waiting.
//! The wait holds the lines' receiver only for itself, and the
//! session loop never waits on it while a run is going, so the two
//! waits never meet.

use omatik_core::adapter::{AdapterError, Ask, AskQuestion, CallRequest, Cancel, Decision, Policy};
use omatik_core::event::{AllowedBy, Answer};
use omatik_core::prelude::BoxFut;
use omatik_core::secrets::Secrets;
use std::sync::{Arc, Mutex};

use super::{Out, Router, YELLOW};

/// One exact call: the same tool with the same arguments, as `a`
/// remembers it for the rest of the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CallKey {
    tool: String,
    arguments: serde_json::Map<String, serde_json::Value>,
}

impl CallKey {
    /// The key of one call request.
    pub(crate) fn of(request: &CallRequest) -> Self {
        Self {
            tool: request.tool.clone(),
            arguments: request.arguments.clone(),
        }
    }

    /// Whether this key is the call the request makes.
    fn covers(&self, request: &CallRequest) -> bool {
        self.tool == request.tool && self.arguments == request.arguments
    }
}

/// The policy the run is given: a small wrapper around the assembled
/// one, and there is always one, where the session's remembered calls
/// live. A call the session remembers is allowed with the origin
/// `ask`, and nothing else changes: no question is written, and every
/// call that is not remembered is decided as it would have been —
/// by the rules when there are any, and by the built-in default when
/// there are none, which is what none handed back means.
pub(crate) struct AskPolicy {
    inner: Option<Box<dyn Policy>>,
    remembered: Arc<Mutex<Vec<CallKey>>>,
}

impl AskPolicy {
    /// The wrapper, around the assembled policy when there is one,
    /// and the session's remembered calls.
    pub(crate) fn new(
        inner: Option<Box<dyn Policy>>,
        remembered: Arc<Mutex<Vec<CallKey>>>,
    ) -> Self {
        Self { inner, remembered }
    }
}

impl Policy for AskPolicy {
    fn decide(&self, request: &CallRequest, read_only: bool) -> BoxFut<'static, Option<Decision>> {
        {
            let remembered = self.remembered.lock().expect("the remembered lock holds");
            if remembered.iter().any(|key| key.covers(request)) {
                return Box::pin(std::future::ready(Some(Decision::Allow {
                    allowed_by: AllowedBy::Ask,
                })));
            }
        }
        match &self.inner {
            Some(policy) => policy.decide(request, read_only),
            None => Box::pin(std::future::ready(None)),
        }
    }
}

/// The session as the run's `Ask`. The pieces it needs are shared with
/// the session, so the future of one question can own its own clones
/// of them: the trait hands back a future of `'static`.
pub(crate) struct AskLines {
    inner: Arc<AskInner>,
}

/// What one question needs, shared between the session and its
/// questions.
struct AskInner {
    router: Arc<Mutex<Router>>,
    /// Where a read is armed: the lines' one thread.
    outbox: std::sync::mpsc::Sender<Out>,
    /// Where the armed read hands its line. The session loop waits on
    /// it at the prompt line, and a question waits on it here; the two
    /// waits never happen at once, because the loop waits only where
    /// no run is going.
    reads: Arc<tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<Option<String>>>>,
    /// The run's cancel flag: a stop that landed before the question
    /// was written is seen here.
    cancel: Cancel,
    /// The run's secrets: the question is masked like the events are,
    /// so a secret in an argument does not reach the line a person
    /// judges.
    secrets: Secrets,
    /// Where the stop tells the question it came. The gate holds the
    /// sending end, and fires it once per run.
    stop: tokio::sync::watch::Receiver<bool>,
    remembered: Arc<Mutex<Vec<CallKey>>>,
}

impl AskLines {
    /// The session's ask, over the pieces the session shares.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        router: Arc<Mutex<Router>>,
        outbox: std::sync::mpsc::Sender<Out>,
        reads: Arc<tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<Option<String>>>>,
        cancel: Cancel,
        secrets: Secrets,
        stop: tokio::sync::watch::Receiver<bool>,
        remembered: Arc<Mutex<Vec<CallKey>>>,
    ) -> Self {
        Self {
            inner: Arc::new(AskInner {
                router,
                outbox,
                reads,
                cancel,
                secrets,
                stop,
                remembered,
            }),
        }
    }
}

impl Ask for AskLines {
    fn ask(&self, question: &AskQuestion) -> BoxFut<'static, Result<Answer, AdapterError>> {
        let inner = Arc::clone(&self.inner);
        let question = question.clone();
        Box::pin(async move { inner.decide(question).await })
    }
}

/// What went wrong while a question waited: the stop came, and the
/// question is a deny. The core denies the call, nothing of the tool
/// runs, and the run ends at its next step, `stopped`.
#[derive(Debug, thiserror::Error)]
#[error("the session was stopped while the question waited")]
struct QuestionStopped;

impl AskInner {
    /// One question: the two lines, then answers until one of them is
    /// an answer, the input is gone, or the stop comes.
    async fn decide(&self, question: AskQuestion) -> Result<Answer, AdapterError> {
        // A call the session remembers is allowed before the policy is
        // asked, and no question is written.
        if self
            .remembered
            .lock()
            .expect("the remembered lock holds")
            .iter()
            .any(|key| key.covers(&question.request))
        {
            return Ok(Answer::Allow);
        }
        // A stop that landed before the question was written denies it
        // here, so the question is never shown for a run that is
        // already ending.
        if self.cancel.is_cancelled() {
            return Err(AdapterError::new(QuestionStopped.to_string()));
        }
        self.show(&question);
        loop {
            match self.wait().await {
                Err(_) => return Err(AdapterError::new(QuestionStopped.to_string())),
                // No line at all denies it.
                Ok(None) => return Ok(Answer::Deny),
                Ok(Some(text)) => match text.trim() {
                    "y" => return Ok(Answer::Allow),
                    "n" => return Ok(Answer::Deny),
                    "a" => {
                        self.remembered
                            .lock()
                            .expect("the remembered lock holds")
                            .push(CallKey::of(&question.request));
                        return Ok(Answer::Allow);
                    }
                    // Anything else asks again.
                    _ => self.show(&question),
                },
            }
        }
    }

    /// The question, as the person sees it. The command, or the
    /// arguments, is the same shape the activity lines spell, and it
    /// gets the same care: escaped first, then the color of the
    /// session's own around it.
    fn show(&self, question: &AskQuestion) {
        // The arguments are masked before the line is built: the core
        // hands the ask the call as the model wrote it, and the line a
        // person judges shows no more than the events show.
        let mut arguments = serde_json::Value::Object(question.request.arguments.clone());
        self.secrets.mask_json(&mut arguments);
        let arguments = arguments
            .as_object()
            .expect("the arguments of a call are an object");
        let mut router = self.router.lock().expect("the router lock holds");
        router.write_own(
            &format!(
                "? {}",
                crate::output::call_shape(&question.request.tool, arguments)
            ),
            Some(YELLOW),
        );
        router.write_own(
            "  y: allow once   n: deny   a: allow this same call for the rest of the session",
            None,
        );
    }

    /// Waits for the next line, or for the stop. The read of the
    /// answer never keeps the stop waiting: the two are one select.
    /// The read is armed after the question is in the queue, so the
    /// lines' thread meets them in this order.
    async fn wait(&self) -> Result<Option<String>, QuestionStopped> {
        let mut reads = self.reads.lock().await;
        let _ = self.outbox.send(Out::Arm);
        let mut stop = self.stop.clone();
        tokio::select! {
            line = reads.recv() => Ok(line.flatten()),
            landed = stop.wait_for(|stopped| *stopped) => {
                // The watch only ever goes to true; a closed channel is
                // the session ending, which ends the question the same
                // way.
                let _ = landed;
                Err(QuestionStopped)
            }
        }
    }
}
