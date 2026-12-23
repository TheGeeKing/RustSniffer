//! The menu of a file or folder, opened with a right click.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::Menu;
#[cfg(windows)]
pub use windows::Menu;

pub enum Choice {
    Nothing,
    Zoom,
    CopyPath,
    Failed(String),
}
