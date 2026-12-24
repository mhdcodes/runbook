//! The shells: one bash per runbook, on a pty of its own.

pub mod env;
pub mod manager;
pub mod markers;
pub mod process_tree;
pub mod pty;
pub mod session;
