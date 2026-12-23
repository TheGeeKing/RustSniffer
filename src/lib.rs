//! Scan engine and treemap layout, independent of any UI.

#[cfg(not(windows))]
compile_error!("rustsniffer only supports Windows");
