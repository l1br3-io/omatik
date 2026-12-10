//! Talks to any OpenAI-compatible endpoint, cloud or local, and turns what
//! it sends into the core's pieces: streamed text and tool calls.
//!
//! The settings are read first from the flag, then `OMATIK_*`, then
//! `OPENAI_*`, then `omatik.toml`, then the default; an empty value is no
//! value, and the next place is read. The key comes from the environment
//! alone — `OMATIK_API_KEY`, then `OPENAI_API_KEY` — and it is never
//! printed; put it there and never in the base url, on which a connect
//! error builds the address it prints. Two refusals stand before any
//! request: a base url whose authority carries a password in it —
//! plainly written, or behind an escaped colon — or whose user
//! information holds percent escapes that cannot be read, and a key
//! over plain `http` to another machine — `localhost`, an address in
//! `127.x.x.x` with each number written without a leading zero, and
//! `::1` are this machine. The proxy variables of the shell have no
//! effect: the client is built with no proxy.
//!
//! One turn is one streaming chat completion. It makes at most three
//! attempts, that is two retries, only for the status 429, a 5xx, or a
//! failure to connect, and only before the first byte came, with a wait
//! of 1 second before the second attempt and 2 seconds before the third.
//! Its limits: 30 seconds to connect, 120 seconds without any byte, and a
//! request whose sending stands still for as long as the read limit ends
//! the attempt — a limit on standing still, not on the whole body. One
//! turn holds at most 16 MiB of JSON. A cancel is answered at once
//! wherever the turn waits, and no further attempt is made; a thread that
//! sits in one read may stay until the read's own limit ends it.
//!
//! A turn watches the cancel flag while it waits, which needs tokio's
//! time driver; the crate turns on tokio's `time` feature for that.
#![warn(missing_docs)]

pub mod client;
pub mod decode;
pub mod settings;
pub mod sse;
pub mod wire;

#[cfg(feature = "testing")]
pub mod testing;

pub mod prelude {
    //! The items a user of this crate almost always names.

    pub use crate::ProviderError;
    pub use crate::settings::{SettingSources, Settings};
}

/// What talking to the model went and did wrong. Each failure is one
/// variant, so the `cli` can say what happened.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ProviderError {
    /// The settings are not usable: no model is set, or the base url is
    /// not `http` or `https`.
    #[error("{0}")]
    Config(String),
    /// The answer was not in the shape this crate reads: a line over its
    /// limit, bytes that are not UTF-8, or JSON that does not fit.
    #[error("{0}")]
    Decode(String),
    /// Nothing answers at the address.
    #[error(
        "nothing answers at {address}: point --base-url at where the server answers, \
         often http://localhost:11434/v1"
    )]
    Connect {
        /// The address the request went to.
        address: String,
    },
    /// A time limit was hit.
    #[error("{0}")]
    Timeout(String),
    /// The endpoint answered with an error status.
    #[error("the endpoint answered {status}: {message}{hint}")]
    Status {
        /// The status code.
        status: u16,
        /// The first line of what the endpoint said, at most 200
        /// characters.
        message: String,
        /// A word about the key or the address, where one applies.
        hint: &'static str,
    },
    /// The connection broke, and the system said what it was.
    #[error("{0}")]
    Io(String),
    /// The run was cancelled. Nothing else is said.
    #[error("")]
    Cancelled,
}
