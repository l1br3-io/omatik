//! The code that puts an agent together, and the `omatik` binary:
//! `omatik run`, chat mode, and the wiring of the core's adapters.

pub mod settings;

pub mod prelude {
    //! The items a user of this crate almost always names.

    pub use crate::settings::{
        FileSettings, FileText, Flags, PolicyPath, Settings, SettingsError, cost_micros,
        read_policy_file,
    };
}
