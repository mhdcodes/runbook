//! What is kept on disk: runbooks, settings, the window's size, and the search index over them.

pub mod runbooks;
pub mod search;
pub mod settings;
pub mod window_state;

/// An I/O error as a sentence for the user, without Rust's `(os error 13)`.
pub fn describe(error: &std::io::Error) -> String {
    let text = error.to_string();
    match text.find(" (os error") {
        Some(end) => text[..end].to_owned(),
        None => text,
    }
}
