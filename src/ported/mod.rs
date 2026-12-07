//! OpenBot functions ported with rust-anything: each file is the `src/port.rs` of a crate
//! that passed `rust-anything gate` against OpenBot's own TypeScript (see docs/PORTED.md).
//! Copy a file back into its crate and run the gate again after changing it.
//!
//! Each file keeps every export of its unit, also the ones only OpenBot's interface calls.

#[allow(dead_code)]
pub mod hidden_agents;
#[allow(dead_code)]
pub mod notification_levels;
#[allow(dead_code)]
pub mod workflow_folders;
