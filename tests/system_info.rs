#![cfg(feature = "cli")]

use std::process::Command;

#[test]
fn system_info_checks_the_configured_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("custom-root");
    let output_for = |path: &std::path::Path| {
        let output = Command::new(env!("CARGO_BIN_EXE_rokit"))
            .arg("system-info")
            .env("ROKIT_ROOT", &root)
            .env("PATH", path)
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };

    assert!(output_for(&root.join("bin")).contains("Rokit in $PATH"));
    assert!(output_for(&temp.path().join(".rokit/bin")).contains("Rokit not in $PATH"));
}
