//! The run loop of one omatik run and the traits of its adapters.
//!
//! Nothing here starts a runtime, opens a file or talks to the network:
//! every effect goes through an adapter the host hands in.
//!
//! # What is stable, and what is not
//!
//! **The whole Rust API of this crate is unstable.** The crate is version
//! 0.x, and anything here can change between minor versions until a second
//! program embeds the core. What is stable from the start are the
//! contracts the core keeps with the world outside Rust:
//!
//! - The event format, one flat JSON object per line: [`docs/events.md`],
//!   the `events` spec's page. Scripts and clients read these lines
//!   without ever seeing this crate.
//! - Later, the HTTP protocol of `omatik serve`: `docs/serve.md`, with the
//!   `serve` module. Nothing of it exists yet.
//!
//! A program that embeds the core accepts that its build can break on an
//! update; a program that reads the event lines does not. Write to the
//! lines, not to the traits, when you can.
//!
//! [`docs/events.md`]: https://github.com/l1br3-io/omatik/blob/main/docs/events.md
//! [`docs/serve.md`]: https://github.com/l1br3-io/omatik/blob/main/docs/serve.md
#![warn(missing_docs)]

pub mod adapter;
pub mod conversation;
pub mod event;
pub mod run;
pub mod secrets;

#[cfg(test)]
mod fakes;

pub mod prelude {
    //! The items a user of `omatik-core` almost always names.

    pub use crate::adapter::{
        AdapterError, Ask, AskQuestion, BoxFut, CallRequest, Cancel, Clock, Context, Decision,
        EventSink, HookOutcome, Hooks, Instructions, Moment, Policy, Provider, Store, ToolOutcome,
        ToolSpec, Tools, ToolsReady, Turn, TurnItem,
    };
    pub use crate::conversation::{Message, Part, PartError, Role};
    pub use crate::event::{
        AllowedBy, Answer, DeniedBy, ErrorEvent, Event, EventError, HookRan, Kind,
        MessageCompleted, MessageDelta, PermissionAnswered, PermissionAsked, Prompt, Rule,
        RunCompleted, RunStarted, RunStatus, ToolCall, ToolDenied, ToolResult, Usage,
    };
    pub use crate::run::{Adapters, RunId, RunInput, RunOutput, Totals};
    pub use crate::secrets::Secrets;
}
