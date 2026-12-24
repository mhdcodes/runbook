//! What the window knows, apart from how it is drawn.

pub mod edited;
pub mod edits;
pub mod highlight;
pub mod runs;
pub mod startup_excerpt;
pub mod status;
pub mod store;

/// `~/Runbooks` rather than `/home/someone/Runbooks`, for showing a folder.
pub fn with_tilde(path: &std::path::Path) -> String {
    match path.strip_prefix(crate::shell::manager::home_dir()) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}
