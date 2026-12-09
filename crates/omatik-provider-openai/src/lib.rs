//! Talks to any OpenAI-compatible endpoint, cloud or local, and turns what
//! it sends into the core's pieces: streamed text and tool calls.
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
