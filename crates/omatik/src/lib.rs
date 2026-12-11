//! The code that puts an agent together, and the `omatik` binary:
//! `omatik run`, chat mode, and the wiring of the core's adapters.

pub mod assemble;
pub mod chat;
pub mod output;
pub mod run;
pub mod serve;
pub mod settings;

pub mod prelude {
    //! The items a user of this crate almost always names.

    pub use crate::assemble::{Agent, AssembleError, assemble};
    pub use crate::chat::{ChatError, ChatRequest, Lines, serve};
    pub use crate::output::{JsonSink, Mode, TextSink};
    pub use crate::run::{RunError, RunRequest};
    pub use crate::settings::{
        FileSettings, FileText, Flags, PolicyPath, Settings, SettingsError, cost_micros,
        read_policy_file,
    };
}
