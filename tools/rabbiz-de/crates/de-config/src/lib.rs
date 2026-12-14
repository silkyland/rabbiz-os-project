//! Desktop policy and CLI, with the shared configuration API re-exported.
pub mod flags;
pub mod privileged;

pub use flags::{Cli, Command, Flags, RendererSelect};
pub use privileged::{Policy, Privileged};
pub use rabbiz_config::{device_profile, identity, ipc, keyboards, prefs, Prefs};
