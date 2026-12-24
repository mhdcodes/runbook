//! The desktop's folder picker. GPUI has one, but it can't start in a given folder.

use std::path::PathBuf;

use ashpd::WindowIdentifier;
use ashpd::desktop::file_chooser::SelectedFiles;
use gpui::{App, Task, Window};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

/// Asks for a folder, starting at `from`. `None` if the user backs out.
pub fn pick(from: PathBuf, window: &Window, cx: &App) -> Task<Result<Option<PathBuf>, String>> {
    let handle = HasWindowHandle::window_handle(window)
        .ok()
        .map(|handle| handle.as_raw());
    let display = HasDisplayHandle::display_handle(window)
        .ok()
        .map(|handle| handle.as_raw());
    // On this thread: the raw handles belong to it, and the window outlives the picker.
    cx.foreground_executor().spawn(async move {
        let identifier = match &handle {
            Some(handle) => WindowIdentifier::from_raw_handle(handle, display.as_ref()).await,
            None => None,
        };
        let request = SelectedFiles::open_file()
            .identifier(identifier)
            .modal(true)
            .title("Runbooks folder")
            .directory(true)
            .current_folder(from)
            .map_err(|error| error.to_string())?
            .send()
            .await
            .map_err(|error| error.to_string())?;
        match request.response() {
            Ok(files) => Ok(files
                .uris()
                .first()
                .and_then(|uri| url::Url::parse(uri.as_str()).ok())
                .and_then(|uri| uri.to_file_path().ok())),
            Err(ashpd::Error::Response(_)) => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    })
}
