//! Library surface exported for integration tests.
//!
//! Each module is exposed so that `tests/*.rs` can use `autopgbackrest::state::*`
//! etc without needing to re-implement helpers.

pub mod config;
pub mod notify;
pub mod pgbackrest;
pub mod postgres;
pub mod scheduler;
pub mod server;
pub mod state;
pub mod supervisor;
