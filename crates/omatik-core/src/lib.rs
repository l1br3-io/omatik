//! The run loop of one omatik run and the traits of its adapters.
//!
//! Nothing here starts a runtime, opens a file or talks to the network:
//! every effect goes through an adapter the host hands in.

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
