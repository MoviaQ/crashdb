#![deny(clippy::print_stdout, clippy::print_stderr)]

mod cache;
pub mod checksum;
pub mod db;
pub mod disk;
pub mod format;
pub mod history;
pub mod mark;
pub mod sim;
pub mod store;
pub mod tree;
pub mod wal;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
