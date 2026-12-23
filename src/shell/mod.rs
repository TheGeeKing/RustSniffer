//! The menu of a file or folder, opened with a right click.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::{Menu, move_to_trash};
#[cfg(windows)]
pub use windows::Menu;

pub enum Choice {
    Nothing,
    Zoom,
    CopyPath,
    /// Confirmed by the user.
    #[cfg(unix)]
    Trash(String),
    Failed(String),
}
