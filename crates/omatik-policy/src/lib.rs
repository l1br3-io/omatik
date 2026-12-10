//! Reads `omatik.toml` and answers one question for every tool call:
//! allow, ask or deny. Fills the core's `Policy` slot.
//!
//! Nothing here reads a file: `cli` hands the text of `omatik.toml`
//! over, and the answer goes to the core, which acts on it. This crate
//! enforces nothing; the rule of the module is that a call nobody wrote
//! a rule for is never silently allowed.
#![warn(missing_docs)]

pub mod decide;
pub mod file;
pub mod pattern;
pub mod simple;

#[cfg(test)]
mod testdir;

pub mod prelude {
    //! The items a user of `omatik-policy` almost always names.
    //!
    //! The answers a policy hands back are the core's `Decision`; a
    //! program that embeds both crates names them from `omatik-core`.

    pub use crate::file::{Policy, PolicyError};
}
