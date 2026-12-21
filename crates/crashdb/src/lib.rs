//! Silnik bazy klucz–wartość crashdb.
//!
//! Gwarancje i format danych opisuje `docs/PROJEKT.md`. Interfejs wiersza
//! poleceń jest osobnym programem w pakiecie `crashdb-cli`.

/// Wersja silnika.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::VERSION;

    #[test]
    fn version_has_three_numeric_parts() {
        let parts: Vec<_> = VERSION.split('.').collect();
        assert_eq!(parts.len(), 3, "wersja: {VERSION}");
        for part in parts {
            assert!(
                !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()),
                "wersja: {VERSION}"
            );
        }
    }
}
