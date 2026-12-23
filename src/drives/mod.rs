//! Drive discovery.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    pub total: u64,
    pub free: u64,
}

#[derive(Clone, Debug)]
pub struct Drive {
    /// Root path such as `C:\` or `/`.
    pub root: String,
    pub label: String,
    pub space: Space,
}

pub struct Volume {
    pub label: String,
    /// Whether hard links to the same file can be told by its id.
    pub has_file_ids: bool,
    pub has_streams: bool,
    pub cluster: u64,
}
