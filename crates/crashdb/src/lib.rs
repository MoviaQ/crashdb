#![deny(clippy::print_stdout, clippy::print_stderr)]

#[cfg(feature = "test-breakage")]
pub mod breakage;
mod cache;
pub mod checksum;
pub mod db;
pub mod disk;
pub mod events;
pub mod format;
pub mod history;
pub mod mark;
pub mod shared;
pub mod sim;
pub mod store;
pub mod tree;
pub mod wal;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
