//! Scan engine and treemap layout, independent of any UI.

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
compile_error!("rustsniffer only supports Windows, Linux and macOS");

pub mod config;
pub mod drives;
#[cfg(windows)]
pub mod elevated;
pub mod export;
#[cfg(windows)]
mod file_table;
pub mod filter;
pub mod format;
pub mod scan;
pub mod snapshot;
pub mod tree;
pub mod treemap;
#[cfg(unix)]
pub mod unix;
pub mod update;
pub mod watch;
#[cfg(windows)]
pub mod win;

#[cfg(unix)]
use unix as sys;
#[cfg(windows)]
use win as sys;
