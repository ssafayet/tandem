//! Platform-neutral Tandem logic. Nothing in this crate may depend on an OS media API:
//! a new platform port reuses all of it unchanged (see `docs/PORTING.md`).

pub mod layout;
pub mod project;
pub mod prompter;
pub mod session;

pub use tandem_protocol as protocol;
