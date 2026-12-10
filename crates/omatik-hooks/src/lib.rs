//! Runs the user's own scripts at fixed moments of a run; a script can
//! block an action. Added by a file: the binary does not change.
//!
//! This crate fills the core's `Hooks` slot
//! (`omatik_core::adapter::Hooks`), so a run asks it by handing one
//! [`Hooks`] in. Three things stay with the core: when hooks are asked,
//! what a block does, and that a hook is never asked about a call the
//! policy already denied. So a hook can stop something the policy
//! allowed, and can never allow what the policy denied.
#![warn(missing_docs)]

mod config;
mod run;

#[cfg(test)]
mod testdir;

pub mod prelude {
    //! The items a user of `omatik-hooks` almost always names.

    pub use crate::config::{Hook, HookList, HooksError};
}

pub use crate::config::{Hook, HookList, HooksError};
