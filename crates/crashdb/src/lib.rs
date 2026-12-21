//! Silnik bazy klucz–wartość crashdb.
//!
//! Gwarancje i format danych opisuje `docs/PROJEKT.md`. Interfejs wiersza
//! poleceń jest osobnym programem w pakiecie `crashdb-cli`.

pub mod checksum;
pub mod format;
pub mod tree;

/// Wersja silnika.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
