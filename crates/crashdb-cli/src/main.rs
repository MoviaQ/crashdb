#![expect(
    clippy::print_stdout,
    reason = "wynik programu trafia na standardowe wyjście"
)]

fn version_line() -> String {
    format!("crashdb {}", crashdb::VERSION)
}

fn main() {
    println!("{}", version_line());
}

#[cfg(test)]
mod tests {
    use super::version_line;

    #[test]
    fn lists_program_name_and_version() {
        assert_eq!(
            version_line(),
            format!("crashdb {}", env!("CARGO_PKG_VERSION"))
        );
    }
}
