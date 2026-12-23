//! Silnik bazy klucz–wartość crashdb.
//!
//! Gwarancje i format danych opisuje `docs/PROJEKT.md`. Interfejs wiersza
//! poleceń jest osobnym programem w pakiecie `crashdb-cli`.

#![deny(clippy::print_stdout, clippy::print_stderr)]

mod cache;
pub mod checksum;
pub mod db;
pub mod disk;
pub mod format;
pub mod sim;
pub mod store;
pub mod tree;
pub mod wal;

/// Wersja silnika.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
