//! Runbook: Markdown notes with shell cells you can run, one bash session per runbook.

mod activation;
pub mod app;
pub mod clipboard;
pub mod drag;
pub mod format;
pub mod instance;
pub mod links;
pub mod shell;
pub mod state;
pub mod storage;
pub mod types;
pub mod ui;
pub mod updater;

#[cfg(test)]
mod testing;
