use std::{
    env::consts::EXE_SUFFIX,
    fs::{copy, create_dir_all, write},
    process::Command,
};

use tempfile::tempdir;

#[test]
fn runner_prompts_for_untrusted_tool_that_is_not_installed() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("root");
    let project = temp.path().join("project");

    let bin_dir = root.join("bin");
    create_dir_all(&bin_dir).unwrap();
    create_dir_all(root.join("tool-storage")).unwrap();
    create_dir_all(&project).unwrap();

    // Copy the built Rokit binary to the alias that the runner
    // will be invoked as, mimicking a tool launcher in `bin/`.
    let alias_path = bin_dir.join(format!("lune{EXE_SUFFIX}"));
    copy(env!("CARGO_BIN_EXE_rokit"), &alias_path).unwrap();

    // A project manifest that pins a tool which is not installed,
    // unlike the same tool name under a different author that may
    // already be installed from a global manifest.
    write(
        project.join("rokit.toml"),
        "[tools]\nlune = \"filiptibell/lune@0.10.5\"\n",
    )
    .unwrap();

    // Stderr is piped here, so Rokit cannot prompt interactively and
    // should tell the user to trust and install the missing tool instead
    // of failing to run a nonexistent binary.
    let output = Command::new(&alias_path)
        .arg("--version")
        .current_dir(&project)
        .env("ROKIT_ROOT", &root)
        .output()
        .unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "stderr was: {stderr}");
    assert!(
        stderr.contains("has not been marked as trusted"),
        "stderr was: {stderr}"
    );
    assert!(stderr.contains("filiptibell/lune"), "stderr was: {stderr}");
    assert!(!stderr.contains("os error"), "stderr was: {stderr}");
}
