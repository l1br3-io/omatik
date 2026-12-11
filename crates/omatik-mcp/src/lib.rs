//! Extra tools from MCP servers, which are separate programs: a few lines
//! in `omatik.toml` make a server's tools callable as if they were built in.
#![warn(missing_docs)]

mod config;

mod connect;
mod tools;

#[cfg(test)]
mod testdir;

#[cfg(feature = "testing")]
pub mod testing;

pub mod prelude {
    //! The items a user of `omatik-mcp` almost always names.

    pub use crate::config::{Server, ServerError, ServerList};
}

pub use crate::config::{Server, ServerError, ServerList};
