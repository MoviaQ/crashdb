//! Testy uruchamiają zbudowany program, tak jak zrobi to użytkownik.

use std::process::Command;

#[test]
fn prints_version_and_exits_successfully() {
    let output = Command::new(env!("CARGO_BIN_EXE_crashdb-cli"))
        .output()
        .unwrap();

    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("crashdb {}\n", env!("CARGO_PKG_VERSION"))
    );
}
